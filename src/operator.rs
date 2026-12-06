use super::*;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::http::{HeaderValue, header};
use tokio::sync::Semaphore;

const COOKIE: &str = "__Host-jadro-session";
const LIFETIME: i64 = 8 * 60 * 60;
const COOKIE_FLAGS: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";

#[derive(Clone)]
pub(super) struct LoginState {
    pub origin: Option<String>,
    hashing: std::sync::Arc<Semaphore>,
    unknown_hash: String,
    attempts: std::sync::Arc<tokio::sync::Mutex<LoginAttempts>>,
}

struct LoginAttempts {
    window: std::time::Instant,
    used: u32,
}

impl LoginState {
    pub fn new(origin: Option<String>) -> Result<Self> {
        if let Some(value) = &origin {
            let uri: axum::http::Uri = value.parse()?;
            ensure!(
                uri.scheme_str() == Some("https")
                    && uri
                        .authority()
                        .is_some_and(|authority| !authority.as_str().contains('@'))
                    && uri.path_and_query().is_none_or(|path| path.as_str() == "/")
                    && !value.ends_with('/'),
                "JADRO_BROWSER_ORIGIN must be an HTTPS origin without a trailing slash"
            );
        }
        Ok(Self {
            origin,
            hashing: std::sync::Arc::new(Semaphore::new(2)),
            unknown_hash: hash_password(&token())
                .map_err(|_| anyhow::anyhow!("cannot initialize password hasher"))?,
            attempts: std::sync::Arc::new(tokio::sync::Mutex::new(LoginAttempts {
                window: std::time::Instant::now(),
                used: 0,
            })),
        })
    }

    async fn login_attempt(&self) -> Api<()> {
        let mut attempts = self.attempts.lock().await;
        if attempts.window.elapsed() >= Duration::from_secs(60) {
            attempts.window = std::time::Instant::now();
            attempts.used = 0;
        }
        if attempts.used >= 30 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS));
        }
        attempts.used += 1;
        Ok(())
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

pub(super) fn cookie_token(headers: &HeaderMap) -> Option<&str> {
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

pub(super) fn check_origin(state: &LoginState, headers: &HeaderMap) -> Api<()> {
    match (
        state.origin.as_deref(),
        headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok()),
    ) {
        (Some(expected), Some(actual)) if expected == actual => Ok(()),
        _ => Err(ApiError(StatusCode::FORBIDDEN)),
    }
}

pub(super) async fn protect_browser(
    State(core): State<Core>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let headers = request.headers();
    if cookie_token(headers).is_some()
        && !headers.contains_key(header::AUTHORIZATION)
        && (!matches!(
            *request.method(),
            axum::http::Method::GET | axum::http::Method::HEAD
        ) || request.uri().path().ends_with("/events"))
        && let Err(error) = check_origin(&core.login, headers)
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
pub(super) struct NewOperator {
    username: String,
    password: String,
    role: String,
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

pub(super) async fn create(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(input): Json<NewOperator>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = core.admin(&headers).await?;
    if !valid_username(&input.username)
        || !valid_password(&input.password)
        || !matches!(input.role.as_str(), "admin" | "member")
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let permit = core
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
    let mut tx = core.db.begin().await?;
    let inserted = sqlx::query("INSERT INTO operators(id,username,password_hash,role) VALUES(?,?,?,?) ON CONFLICT(username) DO NOTHING")
        .bind(&id).bind(&input.username).bind(password).bind(&input.role)
        .execute(&mut *tx).await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    audit(&mut tx, &actor, "operator.created", &id).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":id,"username":input.username,"role":input.role})),
    ))
}

#[derive(Deserialize)]
pub(super) struct Login {
    username: String,
    password: String,
    #[serde(default)]
    browser: bool,
}

pub(super) async fn login(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Api<Response> {
    if input.browser {
        check_origin(&core.login, &headers)?;
    }
    if !valid_username(&input.username) || !valid_password(&input.password) {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    let permit = core
        .login
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
    core.login.login_attempt().await?;
    let record = sqlx::query_as::<_, (String, String, String)>(
        "SELECT id,role,password_hash FROM operators WHERE username=? AND disabled_at IS NULL",
    )
    .bind(&input.username)
    .fetch_optional(&core.db)
    .await?;
    let hash = record
        .as_ref()
        .map(|row| row.2.clone())
        .unwrap_or_else(|| core.login.unknown_hash.clone());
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
    let (id, role, _) = record
        .filter(|_| verified)
        .ok_or(ApiError(StatusCode::UNAUTHORIZED))?;
    let key = token();
    let mut tx = core.db.begin().await?;
    let issued = sqlx::query(
        "INSERT INTO sessions(token_hash,operator_id,expires_at)
        SELECT ?,id,unixepoch()+? FROM operators WHERE id=? AND disabled_at IS NULL",
    )
    .bind(digest(&key))
    .bind(LIFETIME)
    .bind(&id)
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

pub(super) async fn logout(State(core): State<Core>, headers: HeaderMap) -> Api<Response> {
    let hash = Core::header_hash(&headers)?;
    let mut tx = core.db.begin().await?;
    if let Some(id) = sqlx::query_scalar::<_, String>(
        "DELETE FROM sessions WHERE token_hash=? RETURNING operator_id",
    )
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await?
    {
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

pub(super) async fn disable(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = core.admin(&headers).await?;
    let mut tx = core.db.begin().await?;
    let deleted = sqlx::query(
        "UPDATE operators SET disabled_at=unixepoch() WHERE id=? AND disabled_at IS NULL",
    )
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    sqlx::query("DELETE FROM sessions WHERE operator_id=?")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &actor, "operator.disabled", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct Scope {
    capability: String,
}

pub(super) async fn assign(
    State(core): State<Core>,
    Path((id, machine)): Path<(String, String)>,
    headers: HeaderMap,
    Json(scope): Json<Scope>,
) -> Api<StatusCode> {
    let actor = core.admin(&headers).await?;
    if !matches!(scope.capability.as_str(), "monitor" | "diagnostics") {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut tx = core.db.begin().await?;
    let assigned = sqlx::query(
        "INSERT INTO operator_machines(operator_id,machine_id,capability)
        SELECT o.id,m.id,? FROM operators o CROSS JOIN machines m
        WHERE o.id=? AND m.id=? AND o.disabled_at IS NULL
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

pub(super) async fn unassign(
    State(core): State<Core>,
    Path((id, machine)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = core.admin(&headers).await?;
    let mut tx = core.db.begin().await?;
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

pub(super) async fn credential(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let actor = core.admin(&headers).await?;
    let next = token();
    let mut tx = core.db.begin().await?;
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

pub(super) async fn revoke_agent(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = core.admin(&headers).await?;
    let mut tx = core.db.begin().await?;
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
