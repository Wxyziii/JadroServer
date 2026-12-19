use std::collections::BTreeSet;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};
use uuid::Uuid;

use crate::{
    Drives,
    error::{Api, ApiError},
    paths::identifier,
    shared::{Access, Share},
};

const MAX_MANAGED: i64 = 1024;

#[derive(Clone)]
pub(crate) struct Admin {
    pub(crate) drive: Option<Drives>,
    pub(crate) identity: Identity,
    pub(crate) db: SqlitePool,
}

#[derive(FromRow, Serialize)]
struct Workspace {
    id: String,
    name: String,
    volume: String,
    owner: String,
    quota_bytes: i64,
    revision: i64,
    archived_at: Option<i64>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    User,
    Group,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Group => "group",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Membership {
    kind: Kind,
    principal: String,
    access: Access,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    volume: String,
    owner: String,
    quota_bytes: i64,
    #[serde(default)]
    membership: Vec<Membership>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    revision: i64,
    name: Option<String>,
    quota_bytes: Option<i64>,
    membership: Option<Vec<Membership>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    after: Option<String>,
}

pub(crate) fn db_error(error: sqlx::Error) -> ApiError {
    tracing::warn!(kind=?error.as_database_error().map(|error| error.kind()), "managed Drive workspace database request failed");
    ApiError(StatusCode::SERVICE_UNAVAILABLE)
}

fn name(raw: &str) -> Api<&str> {
    let value = raw.trim();
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    Ok(value)
}

fn quota(bytes: i64) -> Api<i64> {
    (bytes > 0)
        .then_some(bytes)
        .ok_or(ApiError(StatusCode::BAD_REQUEST))
}

async fn replace_members(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    membership: Vec<Membership>,
) -> Api<()> {
    if membership.len() > 128 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut seen = BTreeSet::new();
    sqlx::query("DELETE FROM drive_managed_workspace_acl WHERE workspace=?")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
    for member in membership {
        let principal = identifier(&member.principal)?;
        if !seen.insert((member.kind.as_str(), principal.clone())) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        let statement = match member.kind {
            Kind::User => {
                "SELECT EXISTS(SELECT 1 FROM operators WHERE id=? AND disabled_at IS NULL)"
            }
            Kind::Group => "SELECT EXISTS(SELECT 1 FROM identity_groups WHERE id=?)",
        };
        let exists: bool = sqlx::query_scalar(statement)
            .bind(&principal)
            .fetch_one(&mut **tx)
            .await
            .map_err(db_error)?;
        if !exists {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        sqlx::query("INSERT INTO drive_managed_workspace_acl(workspace,kind,principal,access) VALUES(?,?,?,?)")
            .bind(id).bind(member.kind.as_str()).bind(principal).bind(i64::from(member.access == Access::Write)+1)
            .execute(&mut **tx).await.map_err(db_error)?;
    }
    Ok(())
}

async fn details(db: &SqlitePool, id: &str) -> Api<Json<Value>> {
    let mut tx = db.begin().await.map_err(db_error)?;
    let workspace: Workspace = sqlx::query_as("SELECT * FROM drive_managed_workspaces WHERE id=?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT kind,principal,access FROM drive_managed_workspace_acl WHERE workspace=? ORDER BY kind,principal",
    ).bind(id).fetch_all(&mut *tx).await.map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    let membership: Vec<_> = rows.into_iter().map(|(kind,principal,access)|
        json!({"kind":kind,"principal":principal,"access":if access==2 {Access::Write} else {Access::Read}})).collect();
    Ok(Json(json!({"workspace":workspace,"membership":membership})))
}

async fn create(
    State(state): State<Admin>,
    headers: HeaderMap,
    Json(request): Json<Create>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = state
        .identity
        .admin(&headers)
        .await
        .map_err(|error| ApiError(error.0))?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let _policy = drives.serialize_shared_policy().await;
    let owner = identifier(&request.owner)?;
    drives.select(&owner, Some(&request.volume))?;
    let id = Uuid::new_v4().to_string();
    if drives.shared_policy()?.workspaces.contains_key(&id) {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    let mut tx = state.db.begin().await.map_err(db_error)?;
    let workspace: Workspace = sqlx::query_as(
        "INSERT INTO drive_managed_workspaces(id,name,volume,owner,quota_bytes)
         SELECT ?,?,?,?,?
         WHERE EXISTS(SELECT 1 FROM operators WHERE id=? AND disabled_at IS NULL AND drive_enabled=1)
         AND (SELECT count(*) FROM drive_managed_workspaces WHERE archived_at IS NULL) < ?
         RETURNING *",
    ).bind(id).bind(name(&request.name)?).bind(request.volume).bind(&owner).bind(quota(request.quota_bytes)?)
        .bind(&owner).bind(MAX_MANAGED).fetch_optional(&mut *tx).await.map_err(db_error)?
        .ok_or(ApiError(StatusCode::CONFLICT))?;
    replace_members(&mut tx, &workspace.id, request.membership).await?;
    jadro_database::audit(&mut tx, &actor, "drive.workspace.created", &workspace.id)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok((
        StatusCode::CREATED,
        details(&state.db, &workspace.id).await?,
    ))
}

async fn change(
    State(state): State<Admin>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<Patch>,
) -> Api<Json<Value>> {
    let actor = state
        .identity
        .admin(&headers)
        .await
        .map_err(|error| ApiError(error.0))?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let _policy = drives.serialize_shared_policy().await;
    let id = identifier(&id)?;
    let mut tx = state.db.begin().await.map_err(db_error)?;
    let workspace: Workspace=sqlx::query_as(
        "UPDATE drive_managed_workspaces SET name=coalesce(?,name),quota_bytes=coalesce(?,quota_bytes),revision=revision+1
         WHERE id=? AND revision=? AND archived_at IS NULL RETURNING *",
    ).bind(request.name.as_deref().map(name).transpose()?).bind(request.quota_bytes.map(quota).transpose()?)
        .bind(&id).bind(request.revision).fetch_optional(&mut *tx).await.map_err(db_error)?
        .ok_or(ApiError(StatusCode::CONFLICT))?;
    if let Some(members) = request.membership {
        replace_members(&mut tx, &id, members).await?;
    }
    jadro_database::audit(&mut tx, &actor, "drive.workspace.updated", &id)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    details(&state.db, &workspace.id).await
}

async fn archive(
    State(state): State<Admin>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(request): Query<Revision>,
) -> Api<StatusCode> {
    let actor = state
        .identity
        .admin(&headers)
        .await
        .map_err(|error| ApiError(error.0))?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let _policy = drives.serialize_shared_policy().await;
    let id = identifier(&id)?;
    let mut tx = state.db.begin().await.map_err(db_error)?;
    let archived = sqlx::query(
        "UPDATE drive_managed_workspaces SET archived_at=unixepoch(),revision=revision+1
                             WHERE id=? AND revision=? AND archived_at IS NULL",
    )
    .bind(&id)
    .bind(request.revision)
    .execute(&mut *tx)
    .await
    .map_err(db_error)?;
    if archived.rows_affected() == 0 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    jadro_database::audit(&mut tx, &actor, "drive.workspace.archived", &id)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list(
    State(state): State<Admin>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    state
        .identity
        .admin(&headers)
        .await
        .map_err(|error| ApiError(error.0))?;
    let after = page
        .after
        .as_deref()
        .map(identifier)
        .transpose()?
        .unwrap_or_default();
    let mut items: Vec<Workspace> =
        sqlx::query_as("SELECT * FROM drive_managed_workspaces WHERE id>? ORDER BY id LIMIT 101")
            .bind(after)
            .fetch_all(&state.db)
            .await
            .map_err(db_error)?;
    let more = items.len() > 100;
    items.truncate(100);
    let next_after = items.last().filter(|_| more).map(|entry| &entry.id);
    Ok(Json(json!({"items":items,"next_after":next_after})))
}

async fn read(
    State(state): State<Admin>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    state
        .identity
        .admin(&headers)
        .await
        .map_err(|error| ApiError(error.0))?;
    details(&state.db, &identifier(&id)?).await
}

/// Administrative workspace metadata and ACL routes.
pub fn routes<S: Clone + Send + Sync + 'static>(
    drive: Option<Drives>,
    identity: Identity,
    db: SqlitePool,
) -> Router<S> {
    Router::new()
        .merge(crate::network_shares::routes())
        .route("/v1/drive/shared", post(create))
        .route("/v1/drive/shared/admin", get(list))
        .route(
            "/v1/drive/shared/{id}",
            get(read).patch(change).delete(archive),
        )
        .with_state(Admin {
            drive,
            identity,
            db,
        })
}

pub(crate) async fn visible(
    db: &SqlitePool,
    actor: &str,
    id: Option<&str>,
) -> Api<Vec<(String, Share, Access)>> {
    let rows: Vec<(String,String,String,String,i64,i64)>=sqlx::query_as(
        "SELECT w.id,w.name,w.volume,w.owner,w.quota_bytes,
                CASE WHEN w.owner=?1 THEN 2 ELSE max(a.access) END
         FROM drive_managed_workspaces w
         LEFT JOIN drive_managed_workspace_acl a ON a.workspace=w.id AND (
             (a.kind='user' AND a.principal=?1) OR
             (a.kind='group' AND EXISTS(SELECT 1 FROM identity_group_members g
                      WHERE g.group_id=a.principal AND g.operator_id=?1)))
         WHERE w.archived_at IS NULL AND (?2 IS NULL OR w.id=?2)
            AND EXISTS(SELECT 1 FROM operators WHERE id=?1 AND drive_enabled=1 AND disabled_at IS NULL)
         GROUP BY w.id HAVING w.owner=?1 OR max(a.access) IS NOT NULL ORDER BY w.id",
    ).bind(actor).bind(id).fetch_all(db).await.map_err(db_error)?;
    Ok(rows
        .into_iter()
        .map(|(id, name, volume, owner, bytes, access)| {
            (
                id,
                Share {
                    name,
                    volume,
                    owner,
                    quota_bytes: bytes as u64,
                    users: Default::default(),
                    groups: Default::default(),
                },
                if access == 2 {
                    Access::Write
                } else {
                    Access::Read
                },
            )
        })
        .collect())
}
