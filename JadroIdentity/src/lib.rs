//! Operator sessions, machine-scoped authorization, and identity endpoints.

use anyhow::{Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::http::{HeaderValue, header};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post, put},
};
use jadro_common::{
    bearer, digest,
    http::{Api, ApiError},
    token, valid_token,
};
use jadro_database::audit;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use uuid::Uuid;

mod accounts;
mod devices;
mod groups;
mod invitations;
mod notifications;
mod permissions;

/// Operator session and authorization service, shared by Core routes.
#[derive(Clone)]
pub struct Identity {
    db: SqlitePool,
    admin_hash: String,
    login: LoginState,
}
impl Identity {
    /// Initializes identity policy with the database, bootstrap digest and exact browser origins,
    /// separated by commas.
    pub fn new(db: SqlitePool, admin_hash: String, origin: Option<String>) -> Result<Self> {
        Ok(Self {
            db,
            admin_hash,
            login: LoginState::new(origin)?,
        })
    }

    /// Operator, session and machine credential HTTP endpoints.
    pub fn routes<S: Clone + Send + Sync + 'static>(self) -> Router<S> {
        Router::new()
            .route("/v1/operators", post(create))
            .route("/v1/operators/{id}", delete(disable))
            .route("/v1/operators/{id}/enable", post(enable))
            .route(
                "/v1/operators/{id}/machines/{machine}",
                put(assign).delete(unassign),
            )
            .route("/v1/session", post(login).delete(logout))
            .merge(devices::routes())
            .merge(accounts::routes())
            .merge(invitations::routes())
            .merge(notifications::routes())
            .merge(groups::routes())
            .merge(permissions::routes())
            .route(
                "/v1/machines/{machine}/credential",
                post(credential).delete(revoke_agent),
            )
            .with_state(self)
    }

    pub fn header_hash(headers: &HeaderMap) -> Api<String> {
        let credential = match headers.get("authorization") {
            Some(value) => bearer(value.to_str().ok()),
            None => cookie_token(headers),
        };
        credential
            .map(digest)
            .ok_or(ApiError(StatusCode::UNAUTHORIZED))
    }

    pub fn is_admin(&self, hash: &str) -> bool {
        bool::from(self.admin_hash.as_bytes().ct_eq(hash.as_bytes()))
    }

    pub async fn session(&self, hash: &str) -> Api<Option<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT o.id,o.role FROM sessions s JOIN operators o ON o.id=s.operator_id
            WHERE s.token_hash=? AND s.expires_at>unixepoch() AND o.disabled_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(&self.db)
        .await?)
    }

    /// Return the effective account template and machine access for frontend navigation.
    pub async fn account_access(&self, headers: &HeaderMap) -> Api<(String, String, bool)> {
        let hash = Self::header_hash(headers)?;
        if self.is_admin(&hash) {
            return Ok(("bootstrap-admin".into(), "owner".into(), true));
        }
        sqlx::query_as(
            "SELECT o.id,coalesce(o.account_template,CASE o.role WHEN 'admin' THEN 'administrator' ELSE 'operator' END),
             o.role='admin' OR (o.account_template IS NULL AND
                EXISTS (SELECT 1 FROM operator_machines WHERE operator_id=o.id))
             FROM sessions s JOIN operators o ON o.id=s.operator_id
             WHERE s.token_hash=? AND s.expires_at>unixepoch() AND o.disabled_at IS NULL",
        )
        .bind(&hash)
        .fetch_optional(&self.db)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))
    }

    pub async fn admin(&self, headers: &HeaderMap) -> Api<String> {
        let hash = Self::header_hash(headers)?;
        if self.is_admin(&hash) {
            return Ok("bootstrap-admin".into());
        }
        match self.session(&hash).await? {
            Some((id, role)) if role == "admin" => Ok(id),
            _ => Err(ApiError(StatusCode::FORBIDDEN)),
        }
    }

    pub async fn authorize(&self, headers: &HeaderMap, machine: &str, write: bool) -> Api<String> {
        let hash = Self::header_hash(headers)?;
        if self.is_admin(&hash) {
            return Ok("bootstrap-admin".into());
        }
        if let Some((id, role)) = self.session(&hash).await? {
            if role == "admin" {
                return Ok(id);
            }
            let capability = sqlx::query_scalar::<_, String>(
                "SELECT m.capability FROM operator_machines m JOIN operators o ON o.id=m.operator_id
                 WHERE m.operator_id=? AND m.machine_id=? AND o.account_template IS NULL AND o.disabled_at IS NULL",
            )
            .bind(&id)
            .bind(machine)
            .fetch_optional(&self.db)
            .await?;
            return match capability.as_deref() {
                Some("diagnostics") => Ok(id),
                Some("monitor") if !write => Ok(id),
                _ => Err(ApiError(StatusCode::FORBIDDEN)),
            };
        }
        let grant = sqlx::query_scalar::<_, String>(
            "SELECT capability FROM grants WHERE token_hash=? AND machine_id=? AND expires_at>unixepoch()"
        ).bind(&hash).bind(machine).fetch_optional(&self.db).await?;
        match grant.as_deref() {
            Some("diagnostics") => Ok(format!("grant:{}", &hash[..16])),
            Some("monitor") if !write => Ok(format!("grant:{}", &hash[..16])),
            _ => Err(ApiError(StatusCode::FORBIDDEN)),
        }
    }
}

const COOKIE: &str = "__Host-jadro-session";
const LIFETIME: i64 = 180 * 24 * 60 * 60;
const COOKIE_FLAGS: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";

#[derive(Clone)]
struct LoginState {
    origins: Vec<String>,
    hashing: std::sync::Arc<Semaphore>,
    unknown_hash: String,
    attempts: std::sync::Arc<tokio::sync::Mutex<LoginAttempts>>,
}

/// Failed sign-ins per username. A flood of guesses slows down only the account it targets,
/// never everybody's sign-in.
#[derive(Default)]
struct LoginAttempts {
    failures: std::collections::HashMap<String, (std::time::Instant, u32)>,
}

const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
const FAILURES_PER_ACCOUNT: u32 = 10;
const TRACKED_ACCOUNTS: usize = 4096;

impl LoginState {
    pub fn new(origins: Option<String>) -> Result<Self> {
        let origins: Vec<String> = origins
            .iter()
            .flat_map(|list| list.split(','))
            .map(|value| value.trim().to_owned())
            .collect();
        for value in &origins {
            let uri: axum::http::Uri = value.parse()?;
            ensure!(
                uri.scheme_str() == Some("https")
                    && uri
                        .authority()
                        .is_some_and(|authority| !authority.as_str().contains('@'))
                    && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
                    && !value.ends_with('/'),
                "JADRO_BROWSER_ORIGIN must be HTTPS origins without a trailing slash, separated by commas"
            );
        }
        Ok(Self {
            origins,
            hashing: std::sync::Arc::new(Semaphore::new(2)),
            unknown_hash: hash_password(&token())
                .map_err(|_| anyhow::anyhow!("cannot initialize password hasher"))?,
            attempts: std::sync::Arc::default(),
        })
    }

    async fn login_allowed(&self, username: &str) -> Api<()> {
        let attempts = self.attempts.lock().await;
        match attempts.failures.get(username) {
            Some((since, count))
                if since.elapsed() < FAILURE_WINDOW && *count >= FAILURES_PER_ACCOUNT =>
            {
                Err(ApiError(StatusCode::TOO_MANY_REQUESTS))
            }
            _ => Ok(()),
        }
    }

    async fn login_result(&self, username: &str, verified: bool) {
        let mut attempts = self.attempts.lock().await;
        if verified {
            attempts.failures.remove(username);
            return;
        }
        if attempts.failures.len() >= TRACKED_ACCOUNTS {
            attempts
                .failures
                .retain(|_, (since, _)| since.elapsed() < FAILURE_WINDOW);
        }
        if attempts.failures.len() >= TRACKED_ACCOUNTS && !attempts.failures.contains_key(username)
        {
            return;
        }
        let entry = attempts
            .failures
            .entry(username.to_owned())
            .or_insert((std::time::Instant::now(), 0));
        if entry.0.elapsed() >= FAILURE_WINDOW {
            *entry = (std::time::Instant::now(), 0);
        }
        entry.1 += 1;
    }
}

fn hash_password(password: &str) -> Api<String> {
    let salt = SaltString::encode_b64(&rand::random::<[u8; 16]>())
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|cookie| {
            let (name, value) = cookie.trim().split_once('=')?;
            (name == COOKIE && valid_token(value)).then_some(value)
        })
}

fn check_origin(state: &LoginState, headers: &HeaderMap) -> Api<()> {
    let known = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|actual| state.origins.iter().any(|origin| origin == actual));
    known.then_some(()).ok_or(ApiError(StatusCode::FORBIDDEN))
}

/// A same-site page can open a WebSocket with the session cookie, and WebSockets skip CORS, so
/// every upgrade needs the same origin check as a change.
fn needs_origin(method: &axum::http::Method, path: &str, headers: &HeaderMap) -> bool {
    !matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
        || headers.contains_key(header::UPGRADE)
        || path.ends_with("/events")
}

pub async fn protect_browser(
    State(identity): State<Identity>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let headers = request.headers();
    if cookie_token(headers).is_some()
        && !headers.contains_key(header::AUTHORIZATION)
        && needs_origin(request.method(), request.uri().path(), headers)
        && let Err(error) = check_origin(&identity.login, headers)
    {
        return error.into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Deserialize)]
struct NewOperator {
    username: String,
    password: String,
    role: String,
    account_template: Option<String>,
}

fn valid_username(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn valid_password(value: &str) -> bool {
    (12..=256).contains(&value.len())
}

async fn create(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<NewOperator>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = identity.admin(&headers).await?;
    if !valid_username(&input.username)
        || !valid_password(&input.password)
        || !matches!(input.role.as_str(), "admin" | "member")
        || input
            .account_template
            .as_deref()
            .is_some_and(|template| template != "family" || input.role != "member")
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let permit = identity
        .login
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
    let password = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password(&input.password)
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))??;

    let id = Uuid::new_v4().to_string();
    let mut tx = identity.db.begin().await?;
    let inserted = sqlx::query("INSERT INTO operators(id,username,password_hash,role,account_template) VALUES(?,?,?,?,?) ON CONFLICT(username) DO NOTHING")
        .bind(&id).bind(&input.username).bind(password).bind(&input.role).bind(&input.account_template)
        .execute(&mut *tx).await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    audit(&mut tx, &actor, "operator.created", &id).await?;
    tx.commit().await?;
    let mut account = json!({"id":id,"username":input.username,"role":input.role});
    if let Some(template) = input.account_template {
        account["account_template"] = json!(template);
    }
    Ok((StatusCode::CREATED, Json(account)))
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
    #[serde(default)]
    browser: bool,
    device: Option<devices::DeviceInput>,
}

async fn login(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Api<Response> {
    if let Some(device) = &input.device
        && (input.browser || headers.contains_key(header::ORIGIN) || !device.valid())
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if input.browser {
        check_origin(&identity.login, &headers)?;
    }
    if !valid_username(&input.username) || !valid_password(&input.password) {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    identity.login.login_allowed(&input.username).await?;
    // Two password hashes at a time bound the processor. Callers queue briefly instead of failing.
    let permit = tokio::time::timeout(
        Duration::from_secs(10),
        identity.login.hashing.clone().acquire_owned(),
    )
    .await
    .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let record = sqlx::query_as::<_, (String, String, String)>(
        "SELECT id,role,password_hash FROM operators WHERE username=? AND disabled_at IS NULL",
    )
    .bind(&input.username)
    .fetch_optional(&identity.db)
    .await?;
    let hash = record
        .as_ref()
        .map(|row| row.2.clone())
        .unwrap_or_else(|| identity.login.unknown_hash.clone());
    let verified = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(input.password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    identity
        .login
        .login_result(&input.username, verified && record.is_some())
        .await;
    let (id, role, password_hash) = record
        .filter(|_| verified)
        .ok_or(ApiError(StatusCode::UNAUTHORIZED))?;
    let key = token();
    let mut tx = identity.db.begin().await?;
    if let Some(device) = input.device {
        // Begin with a write to serialize against account changes without changing account data.
        sqlx::query("DELETE FROM identity_devices WHERE operator_id=? AND expires_at<=unixepoch()")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        let unchanged: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM operators WHERE id=? AND password_hash=? AND disabled_at IS NULL)",
        )
        .bind(&id)
        .bind(&password_hash)
        .fetch_one(&mut *tx)
        .await?;
        if !unchanged {
            return Err(ApiError(StatusCode::UNAUTHORIZED));
        }
        let session = devices::register(&mut tx, id, role, device).await?;
        tx.commit().await?;
        return Ok(Json(session).into_response());
    }
    let issued = sqlx::query(
        "INSERT INTO sessions(token_hash,operator_id,expires_at)
        SELECT ?,id,unixepoch()+? FROM operators WHERE id=? AND password_hash=? AND disabled_at IS NULL",
    )
    .bind(digest(&key))
    .bind(LIFETIME)
    .bind(&id)
    .bind(&password_hash)
    .execute(&mut *tx)
    .await?;
    if issued.rows_affected() == 0 {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    if input.browser
        && let Some(previous) = cookie_token(&headers)
    {
        sqlx::query("DELETE FROM sessions WHERE token_hash=?")
            .bind(digest(previous))
            .execute(&mut *tx)
            .await?;
    }
    audit(&mut tx, &id, "session.created", &id).await?;
    tx.commit().await?;
    let mut response = if input.browser {
        Json(json!({"operator_id":id,"role":role,"expires_in_seconds":LIFETIME})).into_response()
    } else {
        Json(json!({"operator_id":id,"role":role,"token":key,"expires_in_seconds":LIFETIME}))
            .into_response()
    };
    if input.browser {
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!(
                "{COOKIE}={key}; {COOKIE_FLAGS}; Max-Age={LIFETIME}"
            ))
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
        );
    }
    Ok(response)
}

async fn logout(State(identity): State<Identity>, headers: HeaderMap) -> Api<Response> {
    let hash = Identity::header_hash(&headers)?;
    let mut tx = identity.db.begin().await?;
    if let Some((id, device)) = sqlx::query_as::<_, (String, Option<String>)>(
        "DELETE FROM sessions WHERE token_hash=? RETURNING operator_id,device_id",
    )
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await?
    {
        if let Some(device) = device {
            sqlx::query("DELETE FROM identity_devices WHERE id=?")
                .bind(&device)
                .execute(&mut *tx)
                .await?;
            audit(&mut tx, &id, "device.revoked", &device).await?;
        }
        audit(&mut tx, &id, "session.revoked", &id).await?;
    }
    tx.commit().await?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    if !headers.contains_key(header::AUTHORIZATION) {
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!("{COOKIE}=; {COOKIE_FLAGS}; Max-Age=0"))
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
        );
    }
    Ok(response)
}

async fn revoke_operator_sessions(db: &mut sqlx::SqliteConnection, operator: &str) -> Api<()> {
    sqlx::query("DELETE FROM sessions WHERE operator_id=?")
        .bind(operator)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM identity_devices WHERE operator_id=?")
        .bind(operator)
        .execute(db)
        .await?;
    Ok(())
}

async fn disable(
    State(identity): State<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let mut tx = identity.db.begin().await?;
    let deleted = sqlx::query(
        "UPDATE operators SET disabled_at=unixepoch() WHERE id=? AND disabled_at IS NULL",
    )
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    revoke_operator_sessions(&mut tx, &id).await?;
    audit(&mut tx, &actor, "operator.disabled", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Turn a disabled account back on. It keeps its files and settings and must sign in again.
async fn enable(
    State(identity): State<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let mut tx = identity.db.begin().await?;
    let enabled =
        sqlx::query("UPDATE operators SET disabled_at=NULL WHERE id=? AND disabled_at IS NOT NULL")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
    if enabled.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(&mut tx, &actor, "operator.enabled", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Scope {
    capability: String,
}

async fn assign(
    State(identity): State<Identity>,
    Path((id, machine)): Path<(String, String)>,
    headers: HeaderMap,
    Json(scope): Json<Scope>,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    if !matches!(scope.capability.as_str(), "monitor" | "diagnostics") {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut tx = identity.db.begin().await?;
    let assigned = sqlx::query(
        "INSERT INTO operator_machines(operator_id,machine_id,capability)
        SELECT o.id,m.id,? FROM operators o CROSS JOIN machines m
        WHERE o.id=? AND m.id=? AND o.disabled_at IS NULL AND o.account_template IS NULL
        ON CONFLICT(operator_id,machine_id) DO UPDATE SET capability=excluded.capability",
    )
    .bind(&scope.capability)
    .bind(&id)
    .bind(&machine)
    .execute(&mut *tx)
    .await?;
    if assigned.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(
        &mut tx,
        &actor,
        "operator.scope_assigned",
        &format!("{id}/{machine}"),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unassign(
    State(identity): State<Identity>,
    Path((id, machine)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let mut tx = identity.db.begin().await?;
    let deleted = sqlx::query("DELETE FROM operator_machines WHERE operator_id=? AND machine_id=?")
        .bind(&id)
        .bind(&machine)
        .execute(&mut *tx)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(
        &mut tx,
        &actor,
        "operator.scope_removed",
        &format!("{id}/{machine}"),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn credential(
    State(identity): State<Identity>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let actor = identity.admin(&headers).await?;
    let next = token();
    let mut tx = identity.db.begin().await?;
    let updated = sqlx::query("UPDATE machines SET credential_hash=?, revoked_at=NULL WHERE id=?")
        .bind(digest(&next))
        .bind(&machine)
        .execute(&mut *tx)
        .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    sqlx::query("DELETE FROM enrollment WHERE machine_id=?")
        .bind(&machine)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &actor, "agent.credential_rotated", &machine).await?;
    tx.commit().await?;
    Ok(Json(json!({"token":next,"machine_id":machine})))
}

async fn revoke_agent(
    State(identity): State<Identity>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let mut tx = identity.db.begin().await?;
    let updated =
        sqlx::query("UPDATE machines SET revoked_at=unixepoch() WHERE id=? AND revoked_at IS NULL")
            .bind(&machine)
            .execute(&mut *tx)
            .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    sqlx::query("DELETE FROM enrollment WHERE machine_id=?")
        .bind(&machine)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &actor, "agent.credential_revoked", &machine).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[test]
    fn upgrades_and_changes_need_the_browser_origin() {
        let plain = HeaderMap::new();
        let mut upgrade = HeaderMap::new();
        upgrade.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        let console = "/v1/machines/m/docker/containers/c/console";
        assert!(needs_origin(&Method::GET, console, &upgrade));
        assert!(needs_origin(&Method::GET, "/v1/drive/events", &plain));
        assert!(needs_origin(&Method::POST, "/v1/session", &plain));
        assert!(!needs_origin(&Method::GET, "/v1/account", &plain));
    }

    #[test]
    fn only_listed_origins_count() {
        let list = "https://192.0.2.1:8443, https://jadro.example:8443";
        let state = LoginState::new(Some(list.into())).unwrap();
        let from = |origin: Option<&'static str>| {
            let mut headers = HeaderMap::new();
            if let Some(origin) = origin {
                headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
            }
            headers
        };
        for good in ["https://192.0.2.1:8443", "https://jadro.example:8443"] {
            assert!(check_origin(&state, &from(Some(good))).is_ok(), "{good}");
        }
        for bad in [
            None,
            Some("null"),
            Some("https://192.0.2.1"),
            Some("http://jadro.example:8443"),
            Some("https://jadro.example:8443.evil.example"),
            Some(list),
        ] {
            assert!(check_origin(&state, &from(bad)).is_err(), "{bad:?}");
        }
        let nobody = LoginState::new(None).unwrap();
        assert!(check_origin(&nobody, &from(Some("https://192.0.2.1:8443"))).is_err());
        for wrong in [
            "",
            "https://a.example,",
            "http://a.example",
            "https://a.example/",
        ] {
            assert!(LoginState::new(Some(wrong.into())).is_err(), "{wrong}");
        }
    }
}
