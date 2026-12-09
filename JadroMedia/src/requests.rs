use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use jadro_common::http::{Api, ApiError};
use jadro_database::audit;
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

#[derive(Clone)]
struct Requests {
    identity: Identity,
    db: SqlitePool,
}

#[derive(Serialize, FromRow)]
struct MediaRequest {
    id: String,
    operator_id: String,
    kind: String,
    title: String,
    year: Option<u16>,
    status: String,
    reason: Option<String>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Movie,
    Series,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    title: String,
    kind: Kind,
    year: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    limit: Option<u32>,
    offset: Option<u32>,
    #[serde(default)]
    all: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Approve,
    Decline,
    Available,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionInput {
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproverInput {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationQuery {
    after: Option<i64>,
    limit: Option<u32>,
}

#[derive(Serialize, FromRow)]
struct Notification {
    id: i64,
    request_id: String,
    title: String,
    recorded_at: i64,
}

impl Requests {
    async fn actor(&self, headers: &HeaderMap) -> Api<(String, String)> {
        self.identity
            .session(&Identity::header_hash(headers)?)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))
    }

    async fn can_approve(&self, headers: &HeaderMap) -> Api<String> {
        let (actor, role) = self.actor(headers).await?;
        if role == "admin" || is_approver(&self.db, &actor).await? {
            return Ok(actor);
        }
        Err(ApiError(StatusCode::FORBIDDEN))
    }
}

async fn create(
    State(state): State<Requests>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Api<(StatusCode, Json<MediaRequest>)> {
    let (actor, _) = state.actor(&headers).await?;
    let title = input.title.trim();
    if title.is_empty()
        || title.chars().count() > 160
        || title.chars().any(char::is_control)
        || input
            .year
            .is_some_and(|year| !(1888..=2200).contains(&year))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let kind = match input.kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    };
    let id = Uuid::new_v4().to_string();
    let mut tx = state.db.begin().await?;
    let created = sqlx::query_as::<_, MediaRequest>(
        "INSERT INTO media_requests(id, operator_id, kind, title, year, status)
         VALUES(?, ?, ?, ?, ?, 'pending') ON CONFLICT DO NOTHING RETURNING *",
    )
    .bind(&id)
    .bind(&actor)
    .bind(kind)
    .bind(title)
    .bind(input.year)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(created) = created {
        audit(&mut tx, &actor, "media.request_created", &id).await?;
        tx.commit().await?;
        return Ok((StatusCode::CREATED, Json(created)));
    }
    let existing = sqlx::query_as::<_, MediaRequest>(
        "SELECT * FROM media_requests WHERE operator_id=? AND kind=? AND title=? COLLATE NOCASE
         AND year IS ? AND status IN ('pending', 'approved')",
    )
    .bind(&actor)
    .bind(kind)
    .bind(title)
    .bind(input.year)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::CONFLICT))?;
    tx.commit().await?;
    Ok((StatusCode::OK, Json(existing)))
}

async fn list(
    State(state): State<Requests>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    let (actor, _) = state.actor(&headers).await?;
    if page.all {
        state.can_approve(&headers).await?;
    }
    let limit = page.limit.unwrap_or(30);
    let offset = page.offset.unwrap_or_default();
    if !(1..=100).contains(&limit) || offset > 1_000_000 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut rows = sqlx::query_as::<_, MediaRequest>(
        "SELECT * FROM media_requests WHERE (? OR operator_id=?)
         ORDER BY created_at DESC, id LIMIT ? OFFSET ?",
    )
    .bind(page.all)
    .bind(actor)
    .bind(limit + 1)
    .bind(offset)
    .fetch_all(&state.db)
    .await?;
    let next = (rows.len() > limit as usize).then_some(offset + limit);
    rows.truncate(limit as usize);
    Ok(Json(json!({"items": rows, "next_offset": next})))
}

async fn decide(
    State(state): State<Requests>,
    headers: HeaderMap,
    Path((id, decision)): Path<(Uuid, Decision)>,
    Json(input): Json<DecisionInput>,
) -> Api<Json<MediaRequest>> {
    let actor = state.can_approve(&headers).await?;
    let id = id.to_string();
    let reason = input.reason.as_deref().map(str::trim);
    if reason.is_some_and(|value| {
        value.is_empty() || value.chars().count() > 500 || value.chars().any(char::is_control)
    }) || matches!(decision, Decision::Decline) && reason.is_none()
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let (previous, status, action) = match decision {
        Decision::Approve => ("pending", "approved", "media.request_approved"),
        Decision::Decline => ("pending", "declined", "media.request_declined"),
        Decision::Available => ("approved", "available", "media.request_available"),
    };
    let mut tx = state.db.begin().await?;
    let updated = sqlx::query_as::<_, MediaRequest>(
        "UPDATE media_requests SET status=?, reason=?, updated_at=unixepoch()
         WHERE id=? AND status=? AND EXISTS (
            SELECT 1 FROM operators WHERE id=? AND disabled_at IS NULL AND
            (role='admin' OR EXISTS (SELECT 1 FROM media_request_approvers WHERE operator_id=operators.id))
         ) RETURNING *",
    )
    .bind(status)
    .bind(reason)
    .bind(&id)
    .bind(previous)
    .bind(&actor)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(updated) = updated else {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM media_requests WHERE id=?)")
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        state.can_approve(&headers).await?;
        return Err(ApiError(if exists {
            StatusCode::CONFLICT
        } else {
            StatusCode::NOT_FOUND
        }));
    };
    if matches!(decision, Decision::Available) {
        sqlx::query("INSERT INTO media_request_notifications(operator_id,request_id) VALUES(?,?)")
            .bind(&updated.operator_id)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
    }
    audit(&mut tx, &actor, action, &id).await?;
    tx.commit().await?;
    Ok(Json(updated))
}

async fn approver(
    State(state): State<Requests>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<ApproverInput>,
) -> Api<StatusCode> {
    let (actor, role) = state.actor(&headers).await?;
    if role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    let target = id.to_string();
    let mut tx = state.db.begin().await?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM operators WHERE id=? AND disabled_at IS NULL)",
    )
    .bind(&target)
    .fetch_one(&mut *tx)
    .await?;
    if !active {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    let (sql, action) = if input.enabled {
        (
            "INSERT INTO media_request_approvers(operator_id) VALUES(?) ON CONFLICT DO NOTHING",
            "media.request_approval_granted",
        )
    } else {
        (
            "DELETE FROM media_request_approvers WHERE operator_id=?",
            "media.request_approval_revoked",
        )
    };
    if sqlx::query(sql)
        .bind(&target)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        != 0
    {
        audit(&mut tx, &actor, action, &target).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn notifications(
    State(state): State<Requests>,
    headers: HeaderMap,
    Query(query): Query<NotificationQuery>,
) -> Api<Json<Value>> {
    let (actor, _) = state.actor(&headers).await?;
    let limit = query.limit.unwrap_or(30);
    let after = query.after.unwrap_or_default();
    if !(1..=100).contains(&limit) || after < 0 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let items = sqlx::query_as::<_, Notification>(
        "SELECT n.id, n.request_id, r.title, n.recorded_at
         FROM media_request_notifications n JOIN media_requests r ON r.id=n.request_id
         WHERE n.operator_id=? AND n.id>? ORDER BY n.id LIMIT ?",
    )
    .bind(actor)
    .bind(after)
    .bind(limit)
    .fetch_all(&state.db)
    .await?;
    let cursor = items.last().map_or(after, |item| item.id);
    Ok(Json(json!({"items": items, "cursor": cursor})))
}

/// Check whether the operator has an explicit grant to review other accounts' requests.
pub async fn is_approver(db: &SqlitePool, operator: &str) -> Api<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_request_approvers WHERE operator_id=?)",
    )
    .bind(operator)
    .fetch_one(db)
    .await?)
}

/// Mount the household request and availability feed on Core.
pub fn routes<S: Clone + Send + Sync + 'static>(identity: Identity, db: SqlitePool) -> Router<S> {
    Router::new()
        .route("/v1/media/requests", get(list).post(create))
        .route("/v1/media/requests/notifications", get(notifications))
        .route("/v1/media/requests/{id}/{decision}", post(decide))
        .route("/v1/media/request-approvers/{id}", put(approver))
        .with_state(Requests { identity, db })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn operator(db: &SqlitePool, name: &str, role: &str) -> (Uuid, HeaderMap) {
        let id = Uuid::new_v4();
        let token = jadro_common::token();
        sqlx::query(
            "INSERT INTO operators(id,username,role,password_hash) VALUES(?,?,?,'fixture')",
        )
        .bind(id.to_string())
        .bind(name)
        .bind(role)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions(token_hash,operator_id,expires_at) VALUES(?,?,unixepoch()+600)",
        )
        .bind(jadro_common::digest(&token))
        .bind(id.to_string())
        .execute(db)
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        (id, headers)
    }

    #[tokio::test]
    async fn duplicate_requests_and_availability_are_private_and_permission_checked() {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        jadro_database::MIGRATOR.run(&db).await.unwrap();
        let identity = Identity::new(db.clone(), String::new(), None).unwrap();
        let state = State(Requests {
            identity,
            db: db.clone(),
        });
        let (_, owner) = operator(&db, "owner", "admin").await;
        let (reviewer_id, reviewer) = operator(&db, "reviewer", "member").await;
        let (_, requester) = operator(&db, "requester", "member").await;
        let submit = || {
            Json(Create {
                title: "Household title".into(),
                kind: Kind::Movie,
                year: None,
            })
        };
        let (status, Json(first)) = create(state.clone(), requester.clone(), submit())
            .await
            .unwrap();
        let id = Uuid::parse_str(&first.id).unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let (status, Json(replayed)) = create(state.clone(), requester.clone(), submit())
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first.id, replayed.id);
        let decision = |action| Path((id, action));
        let body = || Json(DecisionInput { reason: None });
        assert!(matches!(
            decide(
                state.clone(),
                reviewer.clone(),
                decision(Decision::Approve),
                body()
            )
            .await,
            Err(ApiError(StatusCode::FORBIDDEN))
        ));
        approver(
            state.clone(),
            owner.clone(),
            Path(reviewer_id),
            Json(ApproverInput { enabled: true }),
        )
        .await
        .unwrap();
        let Json(approved) = decide(
            state.clone(),
            reviewer.clone(),
            decision(Decision::Approve),
            body(),
        )
        .await
        .unwrap();
        assert_eq!(approved.status, "approved");
        approver(
            state.clone(),
            owner.clone(),
            Path(reviewer_id),
            Json(ApproverInput { enabled: false }),
        )
        .await
        .unwrap();
        assert!(matches!(
            decide(
                state.clone(),
                reviewer.clone(),
                decision(Decision::Available),
                body()
            )
            .await,
            Err(ApiError(StatusCode::FORBIDDEN))
        ));
        let Json(available) = decide(
            state.clone(),
            owner.clone(),
            decision(Decision::Available),
            body(),
        )
        .await
        .unwrap();
        assert_eq!(available.status, "available");
        assert!(matches!(
            decide(state.clone(), owner, decision(Decision::Available), body()).await,
            Err(ApiError(StatusCode::CONFLICT))
        ));
        let query = |after| {
            Query(NotificationQuery {
                after,
                limit: Some(1),
            })
        };
        let Json(private) = notifications(state.clone(), requester.clone(), query(None))
            .await
            .unwrap();
        assert_eq!(private["items"][0]["request_id"], id.to_string());
        let Json(empty) = notifications(state.clone(), reviewer, query(None))
            .await
            .unwrap();
        assert_eq!(empty["items"], json!([]));
        let Json(empty) = notifications(state, requester, query(private["cursor"].as_i64()))
            .await
            .unwrap();
        assert_eq!(empty["items"], json!([]));
    }
}
