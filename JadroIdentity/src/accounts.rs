use super::*;
use axum::extract::Query;
use serde::Serialize;
use sqlx::FromRow;

#[derive(Deserialize)]
struct Listing {
    after: Option<String>,
    limit: Option<i64>,
}

#[derive(FromRow, Serialize)]
struct Operator {
    id: String,
    username: String,
    role: String,
    disabled_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_template: Option<String>,
}

async fn list(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Query(page): Query<Listing>,
) -> Api<Json<Value>> {
    identity.admin(&headers).await?;
    let limit = page.limit.unwrap_or(50);
    if !(1..=200).contains(&limit)
        || page
            .after
            .as_deref()
            .is_some_and(|after| !valid_username(after))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut items = sqlx::query_as::<_, Operator>(
        "SELECT id,username,role,disabled_at,account_template FROM operators WHERE username>?
         ORDER BY username LIMIT ?",
    )
    .bind(page.after.unwrap_or_default())
    .bind(limit + 1)
    .fetch_all(&identity.db)
    .await?;
    let next_after = if items.len() > limit as usize {
        items.pop();
        items.last().map(|item| item.username.clone())
    } else {
        None
    };
    Ok(Json(json!({"items":items,"next_after":next_after})))
}

#[derive(FromRow, Serialize)]
struct Assignment {
    machine_id: String,
    capability: String,
}

async fn assignments(
    State(identity): State<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    identity.admin(&headers).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM operators WHERE id=?)")
        .bind(&id)
        .fetch_one(&identity.db)
        .await?;
    if !exists {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    let items = sqlx::query_as::<_, Assignment>(
        "SELECT machine_id,capability FROM operator_machines WHERE operator_id=? ORDER BY machine_id",
    )
    .bind(&id)
    .fetch_all(&identity.db)
    .await?;
    Ok(Json(json!({"items":items})))
}

#[derive(Deserialize)]
struct PasswordChange {
    current_password: String,
    new_password: String,
}

async fn password(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<PasswordChange>,
) -> Api<StatusCode> {
    let session = Identity::header_hash(&headers)?;
    let (operator, _) = identity
        .session(&session)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    if !valid_password(&input.new_password) || input.current_password == input.new_password {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if !valid_password(&input.current_password) {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    let current_hash: String = sqlx::query_scalar("SELECT password_hash FROM operators WHERE id=?")
        .bind(&operator)
        .fetch_one(&identity.db)
        .await?;
    // Wrong current passwords count against this account only, as at sign-in.
    let limit_key = format!("account:{operator}");
    identity.login.login_allowed(&limit_key).await?;
    let permit = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        identity.login.hashing.clone().acquire_owned(),
    )
    .await
    .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let verified_hash = current_hash.clone();
    let new_hash = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let verified = PasswordHash::new(&verified_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(input.current_password.as_bytes(), &hash)
                .is_ok()
        });
        verified.then(|| hash_password(&input.new_password))
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    identity
        .login
        .login_result(&limit_key, new_hash.is_some())
        .await;
    let new_hash = new_hash.ok_or(ApiError(StatusCode::UNAUTHORIZED))??;

    let mut tx = identity.db.begin().await?;
    let changed = sqlx::query(
        "UPDATE operators SET password_hash=? WHERE id=? AND password_hash=? AND disabled_at IS NULL
         AND EXISTS (SELECT 1 FROM sessions WHERE token_hash=? AND operator_id=? AND expires_at>unixepoch())",
    )
    .bind(new_hash)
    .bind(&operator)
    .bind(&current_hash)
    .bind(session)
    .bind(&operator)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() == 0 {
        return Err(ApiError(StatusCode::UNAUTHORIZED));
    }
    revoke_operator_sessions(&mut tx, &operator).await?;
    audit(&mut tx, &operator, "operator.password_changed", &operator).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

impl Identity {
    /// Whether this is the password of the account that is signed in. For what a device that was
    /// left signed in must not be enough for. Wrong ones count as at sign-in. The administrator
    /// token has no password, so it can confirm nothing.
    pub async fn confirm(&self, headers: &HeaderMap, password: String) -> Api<bool> {
        let session = Self::header_hash(headers)?;
        let (operator, _) = self
            .session(&session)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        if !valid_password(&password) {
            return Ok(false);
        }
        let hash: String = sqlx::query_scalar("SELECT password_hash FROM operators WHERE id=?")
            .bind(&operator)
            .fetch_one(&self.db)
            .await?;
        let limit_key = format!("account:{operator}");
        self.login.login_allowed(&limit_key).await?;
        let permit = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.login.hashing.clone().acquire_owned(),
        )
        .await
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
        let right = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            PasswordHash::new(&hash).is_ok_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
        })
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
        self.login.login_result(&limit_key, right).await;
        Ok(right)
    }
}

pub(super) fn routes() -> Router<Identity> {
    use axum::routing::get;

    Router::new()
        .route("/v1/operators", get(list))
        .route("/v1/operators/{id}/machines", get(assignments))
        .route("/v1/operators/me/password", put(password))
}
