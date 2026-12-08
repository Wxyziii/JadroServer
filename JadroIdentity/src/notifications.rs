use super::*;

#[derive(Deserialize)]
struct Preferences {
    infrastructure_enabled: bool,
}

impl Identity {
    /// Whether an authorized machine request may receive infrastructure notifications.
    ///
    /// Legacy grants and bootstrap administration have no stored preferences.
    pub async fn infrastructure_notifications(&self, actor: &str) -> Api<bool> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT infrastructure_enabled FROM identity_notification_preferences WHERE operator_id=?",
        )
        .bind(actor)
        .fetch_optional(&self.db)
        .await?
        .unwrap_or(true))
    }
}

async fn read(State(identity): State<Identity>, headers: HeaderMap) -> Api<Json<Value>> {
    let hash = Identity::header_hash(&headers)?;
    let (actor, _) = identity
        .session(&hash)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    let enabled = identity.infrastructure_notifications(&actor).await?;
    Ok(Json(json!({"infrastructure_enabled":enabled})))
}

async fn change(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(preferences): Json<Preferences>,
) -> Api<StatusCode> {
    let hash = Identity::header_hash(&headers)?;
    let mut tx = identity.db.begin().await?;
    let actor: String = sqlx::query_scalar(
        "INSERT INTO identity_notification_preferences(operator_id,infrastructure_enabled)
         SELECT o.id,? FROM sessions s JOIN operators o ON o.id=s.operator_id
         WHERE s.token_hash=? AND s.expires_at>unixepoch() AND o.disabled_at IS NULL
         ON CONFLICT(operator_id) DO UPDATE SET infrastructure_enabled=excluded.infrastructure_enabled
         RETURNING operator_id",
    )
    .bind(preferences.infrastructure_enabled)
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    audit(
        &mut tx,
        &actor,
        "operator.notification_preferences_changed",
        &actor,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Identity> {
    Router::new().route(
        "/v1/identity/notification-preferences",
        axum::routing::get(read).put(change),
    )
}
