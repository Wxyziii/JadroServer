use super::*;
use axum::routing::get;
use serde::Serialize;
use sqlx::{FromRow, SqliteConnection};

pub(super) const ACCESS_SECONDS: i64 = 8 * 60 * 60;
const REFRESH_SECONDS: i64 = 180 * 24 * 60 * 60;
const DEVICE_LIMIT: i64 = 32;
/// A phone can lose the reply to a refresh and send the same token again. Within this window the
/// repeat rotates once more; after it, a spent token still means the device was copied.
const RETRY_SECONDS: i64 = 60;

#[derive(Deserialize)]
pub(super) struct DeviceInput {
    pub name: String,
}

impl DeviceInput {
    pub(super) fn valid(&self) -> bool {
        let name = self.name.trim();
        !name.is_empty() && name.len() <= 96 && !name.chars().any(char::is_control)
    }
}

#[derive(Serialize)]
pub(super) struct DeviceSession {
    operator_id: String,
    role: String,
    token: String,
    expires_in_seconds: i64,
    device_id: String,
    refresh_token: String,
    refresh_expires_in_seconds: i64,
}

async fn issue(
    db: &mut SqliteConnection,
    operator_id: String,
    role: String,
    device_id: String,
    refresh_token: String,
) -> Api<DeviceSession> {
    let access = token();
    sqlx::query(
        "INSERT INTO sessions(token_hash,operator_id,expires_at,device_id)
         VALUES(?,?,unixepoch()+?,?)",
    )
    .bind(digest(&access))
    .bind(&operator_id)
    .bind(ACCESS_SECONDS)
    .bind(&device_id)
    .execute(db)
    .await?;
    Ok(DeviceSession {
        operator_id,
        role,
        token: access,
        expires_in_seconds: ACCESS_SECONDS,
        device_id,
        refresh_token,
        refresh_expires_in_seconds: REFRESH_SECONDS,
    })
}

pub(super) async fn register(
    db: &mut SqliteConnection,
    operator_id: String,
    role: String,
    device: DeviceInput,
) -> Api<DeviceSession> {
    let id = Uuid::new_v4().to_string();
    let refresh = token();
    let created = sqlx::query(
        "INSERT INTO identity_devices(id,operator_id,name,refresh_hash,expires_at)
         SELECT ?,?,?,?,unixepoch()+?
         WHERE (SELECT count(*) FROM identity_devices WHERE operator_id=? AND expires_at>unixepoch())<?",
    )
    .bind(&id)
    .bind(&operator_id)
    .bind(device.name.trim())
    .bind(digest(&refresh))
    .bind(REFRESH_SECONDS)
    .bind(&operator_id)
    .bind(DEVICE_LIMIT)
    .execute(&mut *db)
    .await?;
    if created.rows_affected() == 0 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    audit(db, &operator_id, "device.created", &id).await?;
    issue(db, operator_id, role, id, refresh).await
}

#[derive(Deserialize)]
struct Refresh {
    refresh_token: String,
}

async fn refresh(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<Refresh>,
) -> Api<Json<DeviceSession>> {
    if headers.contains_key(header::ORIGIN) || cookie_token(&headers).is_some() {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    if !valid_token(&input.refresh_token) {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    let previous = digest(&input.refresh_token);
    let next = token();
    let mut tx = identity.db.begin().await?;
    // Acquire SQLite's write lock before inspecting credentials, so concurrent rotations
    // cannot both accept the same token.
    let device = sqlx::query_as::<_, (String, String)>(
        "UPDATE identity_devices SET refresh_hash=?,last_used_at=unixepoch(),expires_at=unixepoch()+?
         WHERE refresh_hash=? AND expires_at>unixepoch()
         AND EXISTS (SELECT 1 FROM operators WHERE id=operator_id AND disabled_at IS NULL)
         RETURNING id,operator_id",
    )
    .bind(digest(&next))
    .bind(REFRESH_SECONDS)
    .bind(&previous)
    .fetch_optional(&mut *tx)
    .await?;
    let device = match device {
        Some(device) => Some(device),
        // Rotate a recently spent token's device to a fresh token. The token handed out by the
        // first rotation becomes spent in turn, so a copied token still ends the device later.
        None => {
            let retried: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT d.id,d.refresh_hash,r.spent_at FROM identity_spent_refresh r
                 JOIN identity_devices d ON d.id=r.device_id
                 JOIN operators o ON o.id=d.operator_id
                 WHERE r.token_hash=? AND r.spent_at>unixepoch()-? AND d.expires_at>unixepoch()
                 AND o.disabled_at IS NULL",
            )
            .bind(&previous)
            .bind(RETRY_SECONDS)
            .fetch_optional(&mut *tx)
            .await?;
            match retried {
                Some((id, current, spent_at)) => {
                    // The token the lost reply carried is spent too, so a copy of it is caught
                    // later. It keeps the first rotation's time, so the window closes on schedule
                    // even if two holders keep retrying.
                    sqlx::query(
                        "INSERT INTO identity_spent_refresh(token_hash,device_id,spent_at)
                         VALUES(?,?,?) ON CONFLICT(token_hash) DO NOTHING",
                    )
                    .bind(&current)
                    .bind(&id)
                    .bind(spent_at)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query_as::<_, (String, String)>(
                        "UPDATE identity_devices SET refresh_hash=?,last_used_at=unixepoch(),expires_at=unixepoch()+?
                         WHERE id=? AND refresh_hash=? RETURNING id,operator_id",
                    )
                    .bind(digest(&next))
                    .bind(REFRESH_SECONDS)
                    .bind(&id)
                    .bind(&current)
                    .fetch_optional(&mut *tx)
                    .await?
                }
                None => None,
            }
        }
    };
    let Some((id, operator_id)) = device else {
        if let Some((id, operator_id)) = sqlx::query_as::<_, (String, String)>(
            "DELETE FROM identity_devices WHERE expires_at>unixepoch()
             AND id=(SELECT device_id FROM identity_spent_refresh WHERE token_hash=?)
             RETURNING id,operator_id",
        )
        .bind(&previous)
        .fetch_optional(&mut *tx)
        .await?
        {
            audit(&mut tx, &operator_id, "device.refresh_reused", &id).await?;
        }
        tx.commit().await?;
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    };
    // An ordinary rotation opens the retry window for the token it replaces.
    sqlx::query(
        "INSERT INTO identity_spent_refresh(token_hash,device_id,spent_at)
         VALUES(?,?,unixepoch()) ON CONFLICT(token_hash) DO NOTHING",
    )
    .bind(&previous)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM sessions WHERE device_id=?")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    let role: String = sqlx::query_scalar("SELECT role FROM operators WHERE id=?")
        .bind(&operator_id)
        .fetch_one(&mut *tx)
        .await?;
    audit(&mut tx, &operator_id, "device.refreshed", &id).await?;
    let response = issue(&mut tx, operator_id, role, id, next).await?;
    tx.commit().await?;
    Ok(Json(response))
}

async fn manager(identity: &Identity, headers: &HeaderMap) -> Api<(String, bool)> {
    let hash = Identity::header_hash(headers)?;
    if identity.is_admin(&hash) {
        return Ok(("bootstrap-admin".into(), true));
    }
    identity
        .session(&hash)
        .await?
        .map(|(id, role)| (id, role == "admin"))
        .ok_or(ApiError(StatusCode::FORBIDDEN))
}

#[derive(FromRow, Serialize)]
struct Device {
    id: String,
    operator_id: String,
    name: String,
    created_at: i64,
    last_used_at: i64,
    expires_at: i64,
}

async fn list(State(identity): State<Identity>, headers: HeaderMap) -> Api<Json<Value>> {
    let (actor, admin) = manager(&identity, &headers).await?;
    let items = sqlx::query_as::<_, Device>(
        "SELECT id,operator_id,name,created_at,last_used_at,expires_at FROM identity_devices
         WHERE expires_at>unixepoch() AND (? OR operator_id=?) ORDER BY created_at DESC,id",
    )
    .bind(admin)
    .bind(&actor)
    .fetch_all(&identity.db)
    .await?;
    Ok(Json(json!({"items":items})))
}

async fn revoke(
    State(identity): State<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let (actor, admin) = manager(&identity, &headers).await?;
    let mut tx = identity.db.begin().await?;
    let removed = sqlx::query("DELETE FROM identity_devices WHERE id=? AND (? OR operator_id=?)")
        .bind(&id)
        .bind(admin)
        .bind(&actor)
        .execute(&mut *tx)
        .await?;
    if removed.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(&mut tx, &actor, "device.revoked", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Identity> {
    Router::new()
        .route("/v1/session/refresh", post(refresh))
        .route("/v1/devices", get(list))
        .route("/v1/devices/{id}", delete(revoke))
}
