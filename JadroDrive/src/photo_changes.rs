use super::{
    photo_index,
    photos::{Photos, database_error},
};
use crate::{
    DriveAuth,
    error::{Api, ApiError},
};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::FromRow;

const RETAINED: i64 = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    after: Option<i64>,
    limit: Option<u32>,
}

#[derive(FromRow)]
struct Event {
    seq: i64,
    kind: String,
    target: String,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    Photo { id: String, photo: Option<Value> },
    Album { id: String },
}

#[derive(Serialize)]
pub(crate) struct Changes {
    next_cursor: i64,
    has_more: bool,
    reset_required: bool,
    changes: Vec<Change>,
}

pub(crate) async fn read<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Query(cursor): Query<Cursor>,
) -> Api<Json<Changes>> {
    let actor = photos.drive.operator(&headers).await?;
    let limit = cursor.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) || cursor.after.is_some_and(|after| after < 0) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut tx = photos.db.begin().await.map_err(database_error)?;
    let head: i64 = sqlx::query_scalar("SELECT head FROM photo_change_heads WHERE operator_id=?")
        .bind(&actor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database_error)?
        .unwrap_or(0);
    let after = cursor.after.unwrap_or(head);
    if after > head {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let reset: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM photo_change_events WHERE operator_id=? AND kind='reset' AND seq>?)",
    )
    .bind(&actor)
    .bind(after)
    .fetch_one(&mut *tx)
    .await
    .map_err(database_error)?;
    if cursor.after.is_none() || after < head - RETAINED || reset {
        tx.commit().await.map_err(database_error)?;
        photos.drive.operator(&headers).await?;
        return Ok(Json(Changes {
            next_cursor: head,
            has_more: false,
            reset_required: true,
            changes: Vec::new(),
        }));
    }
    let mut events: Vec<Event> = sqlx::query_as(
        "SELECT seq,kind,target FROM photo_change_events WHERE operator_id=? AND seq>? ORDER BY seq LIMIT ?",
    )
    .bind(&actor)
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;

    let has_more = events.len() > limit as usize;
    events.truncate(limit as usize);
    let next_cursor = events.last().map_or(after, |event| event.seq);
    let mut changes = Vec::with_capacity(events.len());
    for event in events {
        let id = event.target;
        let change = match event.kind.as_str() {
            "photo" => Change::Photo {
                photo: photo_index::current(&photos, &actor, &id)
                    .await?
                    .map(|item| item.json()),
                id,
            },
            "album" => Change::Album { id },
            _ => return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR)),
        };
        changes.push(change);
    }
    photos.drive.operator(&headers).await?;
    Ok(Json(Changes {
        next_cursor,
        has_more,
        reset_required: false,
        changes,
    }))
}
