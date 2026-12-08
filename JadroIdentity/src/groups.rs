use super::*;
use axum::{extract::Query, routing::get};
use serde::Serialize;
use sqlx::SqliteConnection;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct GroupInput {
    name: String,
    #[serde(default)]
    members: BTreeSet<Uuid>,
}

#[derive(Deserialize)]
struct GroupPatch {
    name: Option<String>,
    members: Option<BTreeSet<Uuid>>,
}

#[derive(Deserialize)]
struct Page {
    after: Option<Uuid>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct Group {
    id: String,
    name: String,
    members: Vec<String>,
}

fn name(value: &str) -> Api<&str> {
    let name = value.trim();
    if name.is_empty() || name.len() > 96 || name.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    Ok(name)
}

fn mutation_error(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation())
    {
        return ApiError(StatusCode::CONFLICT);
    }
    error.into()
}

async fn replace_members(
    db: &mut SqliteConnection,
    group: &str,
    members: BTreeSet<Uuid>,
) -> Api<()> {
    if members.len() > 256 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    sqlx::query("DELETE FROM identity_group_members WHERE group_id=?")
        .bind(group)
        .execute(&mut *db)
        .await?;
    for member in members {
        let rows = sqlx::query(
            "INSERT INTO identity_group_members(group_id,operator_id)
             SELECT ?,id FROM operators WHERE id=? AND disabled_at IS NULL",
        )
        .bind(group)
        .bind(member.to_string())
        .execute(&mut *db)
        .await?;
        if rows.rows_affected() == 0 {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
    }
    Ok(())
}

async fn read_group(db: &mut SqliteConnection, id: String, name: String) -> Api<Group> {
    let members = sqlx::query_scalar(
        "SELECT m.operator_id FROM identity_group_members m JOIN operators o ON o.id=m.operator_id
         WHERE m.group_id=? AND o.disabled_at IS NULL ORDER BY m.operator_id",
    )
    .bind(&id)
    .fetch_all(db)
    .await?;
    Ok(Group { id, name, members })
}

async fn list(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    identity.admin(&headers).await?;
    let limit = page.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut tx = identity.db.begin().await?;
    let mut rows: Vec<(String, String)> =
        sqlx::query_as("SELECT id,name FROM identity_groups WHERE id>? ORDER BY id LIMIT ?")
            .bind(page.after.map(|id| id.to_string()).unwrap_or_default())
            .bind(limit + 1)
            .fetch_all(&mut *tx)
            .await?;
    let next_after = if rows.len() > limit as usize {
        rows.pop();
        rows.last().map(|(id, _)| id.clone())
    } else {
        None
    };
    let mut items = Vec::with_capacity(rows.len());
    for (id, name) in rows {
        items.push(read_group(&mut tx, id, name).await?);
    }
    tx.commit().await?;
    Ok(Json(json!({"items":items,"next_after":next_after})))
}

async fn create(
    State(identity): State<Identity>,
    headers: HeaderMap,
    Json(input): Json<GroupInput>,
) -> Api<(StatusCode, Json<Group>)> {
    let actor = identity.admin(&headers).await?;
    let name = name(&input.name)?.to_owned();
    let id = Uuid::new_v4().to_string();
    let mut tx = identity.db.begin().await?;
    sqlx::query("INSERT INTO identity_groups(id,name) VALUES(?,?)")
        .bind(&id)
        .bind(&name)
        .execute(&mut *tx)
        .await
        .map_err(mutation_error)?;
    replace_members(&mut tx, &id, input.members).await?;
    audit(&mut tx, &actor, "group.created", &id).await?;
    let result = read_group(&mut tx, id, name).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(result)))
}

async fn update(
    State(identity): State<Identity>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<GroupPatch>,
) -> Api<Json<Group>> {
    let actor = identity.admin(&headers).await?;
    if input.name.is_none() && input.members.is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let renamed = input.name.as_deref().map(name).transpose()?;
    let id = id.to_string();
    let mut tx = identity.db.begin().await?;
    let name = sqlx::query_scalar(
        "UPDATE identity_groups SET name=coalesce(?,name) WHERE id=? RETURNING name",
    )
    .bind(renamed)
    .bind(&id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(mutation_error)?
    .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    if let Some(members) = input.members {
        replace_members(&mut tx, &id, members).await?;
    }
    audit(&mut tx, &actor, "group.updated", &id).await?;
    let result = read_group(&mut tx, id, name).await?;
    tx.commit().await?;
    Ok(Json(result))
}

async fn remove(
    State(identity): State<Identity>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let id = id.to_string();
    let mut tx = identity.db.begin().await?;
    let rows = sqlx::query("DELETE FROM identity_groups WHERE id=?")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    if rows.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(&mut tx, &actor, "group.deleted", &id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> Router<Identity> {
    Router::new()
        .route("/v1/groups", get(list).post(create))
        .route(
            "/v1/groups/{id}",
            axum::routing::patch(update).delete(remove),
        )
}
