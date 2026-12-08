use super::{devices::DeviceInput, *};

const LIFETIME: i64 = 600;
const MAX_PENDING: i64 = 8;

async fn issue(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(device): Json<DeviceInput>,
) -> Api<(StatusCode, Json<Value>)> {
    if !device.valid() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let session = Identity::header_hash(&headers)?;
    let (actor, _) = identity
        .session(&session)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    let id = Uuid::new_v4().to_string();
    let invitation = token();
    let mut tx = identity.db.begin().await?;
    let expires_at: Option<i64> = sqlx::query_scalar(
        "INSERT INTO identity_device_invitations(id,token_hash,issuer_session_hash,operator_id,device_name,expires_at)
         SELECT ?,?,s.token_hash,o.id,?,min(unixepoch()+?,s.expires_at)
         FROM sessions s JOIN operators o ON o.id=s.operator_id
         WHERE s.token_hash=? AND s.expires_at>unixepoch() AND o.disabled_at IS NULL
         AND (SELECT count(*) FROM identity_device_invitations WHERE operator_id=o.id AND expires_at>unixepoch())<?
         RETURNING expires_at",
    )
    .bind(&id)
    .bind(digest(&invitation))
    .bind(device.name.trim())
    .bind(LIFETIME)
    .bind(&session)
    .bind(MAX_PENDING)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(expires_at) = expires_at else {
        return Err(ApiError(StatusCode::CONFLICT));
    };
    audit(&mut tx, &actor, "device.invitation_created", &id).await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id":id,"invitation_token":invitation,"expires_at":expires_at
        })),
    ))
}

#[derive(Deserialize)]
struct Redemption {
    invitation_token: String,
}

async fn redeem(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<Redemption>,
) -> Api<Json<devices::DeviceSession>> {
    if headers.contains_key(header::ORIGIN) || cookie_token(&headers).is_some() {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    if !valid_token(&input.invitation_token) {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    let mut tx = identity.db.begin().await?;
    let (id, operator, name): (String, String, String) = sqlx::query_as(
        "DELETE FROM identity_device_invitations WHERE token_hash=? AND expires_at>unixepoch()
         AND EXISTS (SELECT 1 FROM operators o WHERE o.id=operator_id AND o.disabled_at IS NULL)
         AND EXISTS (SELECT 1 FROM sessions s WHERE s.token_hash=issuer_session_hash AND s.expires_at>unixepoch())
         RETURNING id,operator_id,device_name",
    )
    .bind(digest(&input.invitation_token))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::UNAUTHORIZED))?;
    let role: String = sqlx::query_scalar("SELECT role FROM operators WHERE id=?")
        .bind(&operator)
        .fetch_one(&mut *tx)
        .await?;
    audit(&mut tx, &operator, "device.invitation_redeemed", &id).await?;
    let session = devices::register(&mut tx, operator, role, DeviceInput { name }).await?;
    tx.commit().await?;
    Ok(Json(session))
}

async fn revoke(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<StatusCode> {
    let session = Identity::header_hash(&headers)?;
    let (actor, _) = identity
        .session(&session)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    let mut tx = identity.db.begin().await?;
    let deleted = sqlx::query(
        "DELETE FROM identity_device_invitations WHERE id=? AND operator_id=? AND expires_at>unixepoch()
         AND EXISTS (SELECT 1 FROM sessions WHERE token_hash=? AND operator_id=? AND expires_at>unixepoch())",
    )
    .bind(&id)
    .bind(&actor)
    .bind(&session)
    .bind(&actor)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(&mut tx, &actor, "device.invitation_revoked", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Identity> {
    Router::new()
        .route("/v1/device-invitations", post(issue))
        .route("/v1/device-invitations/redeem", post(redeem))
        .route("/v1/device-invitations/{id}", delete(revoke))
}
