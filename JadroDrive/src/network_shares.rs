//! Administrative definitions only. Never accept a host path or credentials.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    error::{Api, ApiError},
    managed::{Admin, db_error},
    paths::identifier,
};

pub(crate) fn routes() -> Router<Admin> {
    Router::new()
        .route("/v1/shares", get(list).post(create))
        .route("/v1/shares/{id}", get(read).patch(change).delete(remove))
        .route("/v1/shares/{id}/access-preview", get(preview))
        .layer(DefaultBodyLimit::max(4096))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    workspace: String,
    name: String,
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    revision: i64,
    name: Option<String>,
    read_only: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    revision: i64,
}

#[derive(FromRow, Serialize)]
struct Definition {
    id: String,
    workspace: String,
    name: String,
    volume: String,
    owner: String,
    quota_bytes: i64,
    read_only: bool,
    revision: i64,
    state: String,
}

const SELECT: &str = "SELECT s.*, w.volume, w.owner, w.quota_bytes,
    CASE WHEN w.archived_at IS NULL THEN 'disabled' ELSE 'archived' END AS state
    FROM drive_network_shares s JOIN drive_managed_workspaces w ON w.id=s.workspace";

async fn authorize(state: &Admin, headers: &HeaderMap) -> Api<String> {
    let actor = state
        .identity
        .admin(headers)
        .await
        .map_err(|e| ApiError(e.0))?;
    state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Ok(actor)
}

fn validate(name: &str) -> Api<()> {
    if !(1..=48).contains(&name.len())
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "global" | "homes" | "printers" | "ipc" | "admin" | "print" | "netlogon" | "sysvol"
        )
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    Ok(())
}

fn write_error(e: sqlx::Error) -> ApiError {
    if e.as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        ApiError(StatusCode::CONFLICT)
    } else {
        db_error(e)
    }
}

async fn list(State(s): State<Admin>, headers: HeaderMap) -> Api<Json<Value>> {
    authorize(&s, &headers).await?;
    let shares: Vec<Definition> = sqlx::query_as(&format!("{SELECT} ORDER BY s.name"))
        .fetch_all(&s.db)
        .await
        .map_err(db_error)?;
    Ok(Json(
        json!({"shares":shares,"capabilities":{"definitions":true,"apply":false,
        "credentials":false,"sessions":false,"write":false}}),
    ))
}

async fn fetch(db: &mut sqlx::SqliteConnection, id: &str) -> Api<Definition> {
    sqlx::query_as(&format!("{SELECT} WHERE s.id=?"))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_error)?
        .ok_or(ApiError(StatusCode::NOT_FOUND))
}

async fn read(
    State(s): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Definition>> {
    authorize(&s, &headers).await?;
    let mut conn = s.db.acquire().await.map_err(db_error)?;
    Ok(Json(fetch(&mut conn, &identifier(&id)?).await?))
}

#[derive(Serialize)]
struct Principal {
    operator: String,
    requested_access: crate::shared::Access,
}

#[derive(Serialize)]
struct AccessPreview {
    revision: i64,
    state: String,
    principals: Vec<Principal>,
}

async fn preview(
    State(state): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<AccessPreview>> {
    authorize(&state, &headers).await?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let mut tx = state.db.begin().await.map_err(db_error)?;
    let share = fetch(&mut tx, &identifier(&id)?).await?;
    let policy = drives.shared_policy()?;
    if policy.workspaces.contains_key(&share.workspace) {
        // A host-managed workspace shadows the same ID in the Drive API.
        return Err(ApiError(StatusCode::CONFLICT));
    }
    let mut principals = Vec::new();
    if share.state == "disabled" {
        // The candidate list is limited before any host-policy filtering. A
        // truncated list must never be mistaken for the complete policy.
        let candidates: Vec<(String, i64)> = sqlx::query_as(
            "WITH grants(operator, access) AS (
                SELECT owner, 2 FROM drive_managed_workspaces WHERE id=?1
                UNION ALL
                SELECT principal, access FROM drive_managed_workspace_acl
                    WHERE workspace=?1 AND kind='user'
                UNION ALL
                SELECT g.operator_id, a.access
                    FROM drive_managed_workspace_acl a
                    JOIN identity_group_members g ON g.group_id=a.principal
                    WHERE a.workspace=?1 AND a.kind='group'
            )
            SELECT o.id, max(grants.access) FROM grants JOIN operators o ON o.id=grants.operator
            WHERE o.disabled_at IS NULL AND o.drive_enabled=1 GROUP BY o.id ORDER BY o.id LIMIT 1025",
        )
        .bind(&share.workspace)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        if candidates.len() > 1024 {
            return Err(ApiError(StatusCode::CONFLICT));
        }
        for (operator, access) in candidates {
            match drives.select(&operator, Some(&share.volume)) {
                Ok(_) => principals.push(Principal {
                    requested_access: if access == 2 && !share.read_only {
                        crate::shared::Access::Write
                    } else {
                        crate::shared::Access::Read
                    },
                    operator,
                }),
                Err(ApiError(StatusCode::FORBIDDEN)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    tx.commit().await.map_err(db_error)?;
    Ok(Json(AccessPreview {
        revision: share.revision,
        state: share.state,
        principals,
    }))
}

async fn create(
    State(s): State<Admin>,
    headers: HeaderMap,
    Json(body): Json<Create>,
) -> Api<(StatusCode, Json<Definition>)> {
    let actor = authorize(&s, &headers).await?;
    validate(&body.name)?;
    let workspace = identifier(&body.workspace)?;
    let id = Uuid::new_v4().to_string();
    let mut tx = s.db.begin().await.map_err(db_error)?;
    let inserted = sqlx::query(
        "INSERT INTO drive_network_shares(id,name,workspace,read_only)
        SELECT ?,?,id,? FROM drive_managed_workspaces WHERE id=? AND archived_at IS NULL
        AND (SELECT count(*) FROM drive_network_shares)<1024",
    )
    .bind(&id)
    .bind(body.name)
    .bind(body.read_only)
    .bind(workspace)
    .execute(&mut *tx)
    .await
    .map_err(write_error)?;
    if inserted.rows_affected() != 1 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    jadro_database::audit(&mut tx, &actor, "drive.share.created", &id)
        .await
        .map_err(db_error)?;
    let share = fetch(&mut tx, &id).await?;
    tx.commit().await.map_err(db_error)?;
    Ok((StatusCode::CREATED, Json(share)))
}

async fn change(
    State(s): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Change>,
) -> Api<Json<Definition>> {
    let actor = authorize(&s, &headers).await?;
    let id = identifier(&id)?;
    if let Some(name) = &body.name {
        validate(name)?;
    } else if body.read_only.is_none() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut tx = s.db.begin().await.map_err(db_error)?;
    let changed=sqlx::query("UPDATE drive_network_shares SET name=COALESCE(?,name), read_only=COALESCE(?,read_only), revision=revision+1
        WHERE id=? AND revision=? AND workspace IN (SELECT id FROM drive_managed_workspaces WHERE archived_at IS NULL)")
        .bind(body.name).bind(body.read_only).bind(&id).bind(body.revision)
        .execute(&mut *tx).await.map_err(write_error)?;
    if changed.rows_affected() != 1 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    jadro_database::audit(&mut tx, &actor, "drive.share.updated", &id)
        .await
        .map_err(db_error)?;
    let share = fetch(&mut tx, &id).await?;
    tx.commit().await.map_err(db_error)?;
    Ok(Json(share))
}

async fn remove(
    State(s): State<Admin>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(body): Query<Revision>,
) -> Api<StatusCode> {
    let actor = authorize(&s, &headers).await?;
    let id = identifier(&id)?;
    let mut tx = s.db.begin().await.map_err(db_error)?;
    let removed = sqlx::query("DELETE FROM drive_network_shares WHERE id=? AND revision=?")
        .bind(&id)
        .bind(body.revision)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
    if removed.rows_affected() != 1 {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    jadro_database::audit(&mut tx, &actor, "drive.share.deleted", &id)
        .await
        .map_err(db_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[test]
fn rejects_unsafe_samba_sections() {
    for name in [
        "",
        "../dir",
        "a/b",
        "ADMIN$",
        "x]\npath=/",
        "%U",
        "homes",
        "Global",
        "[x]",
        "printers",
        "-flag",
    ] {
        assert!(validate(name).is_err());
    }
    assert!(validate("Family_Photos-1").is_ok());
}
