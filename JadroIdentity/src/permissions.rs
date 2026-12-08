use super::*;

#[derive(Deserialize)]
struct DrivePermission {
    enabled: bool,
}

impl Identity {
    /// Resolve a live, Drive-enabled operator session.
    pub async fn drive_operator(&self, headers: &HeaderMap) -> Api<String> {
        let hash = Self::header_hash(headers)?;
        sqlx::query_scalar(
            "SELECT o.id FROM sessions s JOIN operators o ON o.id=s.operator_id
             WHERE s.token_hash=? AND s.expires_at>unixepoch()
             AND o.disabled_at IS NULL AND o.drive_enabled=1",
        )
        .bind(hash)
        .fetch_optional(&self.db)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))
    }

    /// Test whether a discovered operator can enter the Drive module.
    pub async fn drive_allowed(&self, operator: &str) -> Api<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM operators WHERE id=? AND disabled_at IS NULL AND drive_enabled=1)",
        )
        .bind(operator)
        .fetch_one(&self.db)
        .await?)
    }
}

async fn read_drive(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Api<Json<Value>> {
    identity.admin(&headers).await?;
    let enabled: bool = sqlx::query_scalar(
        "SELECT drive_enabled FROM operators WHERE id=? AND disabled_at IS NULL",
    )
    .bind(id.to_string())
    .fetch_optional(&identity.db)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Ok(Json(json!({"enabled":enabled})))
}

async fn change_drive(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<DrivePermission>,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let id = id.to_string();
    let mut tx = identity.db.begin().await?;
    let updated =
        sqlx::query("UPDATE operators SET drive_enabled=? WHERE id=? AND disabled_at IS NULL")
            .bind(input.enabled)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(
        &mut tx,
        &actor,
        if input.enabled {
            "operator.drive_enabled"
        } else {
            "operator.drive_disabled"
        },
        &id,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Identity> {
    Router::new().route(
        "/v1/operators/{id}/permissions/drive",
        axum::routing::get(read_drive).put(change_drive),
    )
}
