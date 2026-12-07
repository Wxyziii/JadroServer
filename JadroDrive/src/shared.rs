use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use cap_std::fs::OpenOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{ffi::OsStr, io::Write};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    Drive, DriveAuth, DriveState, Drives,
    error::{Api, ApiError, fs_error},
    listing::{Listing, list_directory},
    paths::{Location, checked_path, identifier, open_directory, open_file, parent, publish},
    quota::ensure_quota,
};

pub(crate) const PREFIX: &str = "shared-";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Access {
    Read,
    Write,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Share {
    pub(crate) name: String,
    pub(crate) volume: String,
    pub(crate) owner: String,
    pub(crate) quota_bytes: u64,
    #[serde(default)]
    pub(crate) users: BTreeMap<String, Access>,
    #[serde(default)]
    pub(crate) groups: BTreeMap<String, Access>,
}

pub(crate) type Groups = BTreeMap<String, BTreeSet<String>>;

impl Share {
    fn access(&self, actor: &str, groups: &Groups) -> Option<Access> {
        if self.owner == actor {
            return Some(Access::Write);
        }
        self.users
            .get(actor)
            .copied()
            .into_iter()
            .chain(self.groups.iter().filter_map(|(id, access)| {
                groups
                    .get(id)
                    .filter(|members| members.contains(actor))
                    .map(|_| *access)
            }))
            .max()
    }
}

fn select(drives: &Drives, actor: &str, id: &str, needed: Access) -> Api<(Drive, Share, String)> {
    let id = identifier(id)?;
    let policy = drives.shared_policy()?;
    let share = policy
        .workspaces
        .get(&id)
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let access = share
        .access(actor, &policy.groups)
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    if access < needed {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    Ok((
        drives.select(actor, Some(&share.volume))?,
        share.clone(),
        format!("{PREFIX}{id}"),
    ))
}

async fn authorize<A: DriveAuth>(
    state: &DriveState<A>,
    headers: &HeaderMap,
    id: &str,
    needed: Access,
) -> Api<(Drive, Share, String, String)> {
    let actor = state.operator(headers).await?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let (drive, share, key) = select(drives, &actor, id, needed)?;
    Ok((drive, share, key, actor))
}

pub(crate) async fn discover<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let actor = state.operator(&headers).await?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let policy = drives.shared_policy()?;
    let items: Vec<_> = policy
        .workspaces
        .iter()
        .filter_map(|(id, share)| {
            let access = share.access(&actor, &policy.groups)?;
            drives.select(&actor, Some(&share.volume)).ok()?;
            Some(json!({"id":id,"name":share.name,"volume":share.volume,
                    "access":access,"owned":actor==share.owner,"quota_bytes":share.quota_bytes}))
        })
        .collect();
    Ok(Json(json!({"items":items})))
}

pub(crate) async fn entries<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let (drive, _, key, _) = authorize(&state, &headers, &id, Access::Read).await?;
    let path = checked_path(&query.path, true)?;
    drive
        .work(key, false, move |workspace| {
            list_directory(&open_directory(&workspace.files()?, &path)?, &query).map(Json)
        })
        .await
}

pub(crate) async fn download<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(location): Query<Location>,
) -> Api<Response> {
    let (drive, _, key, _) = authorize(&state, &headers, &id, Access::Read).await?;
    let path = checked_path(&location.path, false)?;
    let (file, size) = drive
        .work(key, false, move |workspace| {
            let (dir, name) = parent(&workspace.files()?, &path)?;
            let file = open_file(&dir, name)?;
            let size = file.metadata().map_err(fs_error)?.len();
            Ok((file.into_std(), size))
        })
        .await?;
    use tokio::io::AsyncReadExt;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .header(header::CONTENT_LENGTH, size)
        .body(Body::from_stream(ReaderStream::new(
            tokio::fs::File::from_std(file).take(size),
        )))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

pub(crate) async fn mkdir<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(location): Json<Location>,
) -> Api<StatusCode> {
    let (drive, _, key, actor) = authorize(&state, &headers, &id, Access::Write).await?;
    let path = checked_path(&location.path, false)?;
    drive
        .work(key, true, move |workspace| {
            let (dir, name) = parent(&workspace.files()?, &path)?;
            dir.create_dir(name).map_err(fs_error)?;
            tracing::info!(%actor, share=%id, "Created shared Drive directory");
            Ok(StatusCode::CREATED)
        })
        .await
}

pub(crate) async fn upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(location): Query<Location>,
    data: Bytes,
) -> Api<StatusCode> {
    let (drive, share, key, actor) = authorize(&state, &headers, &id, Access::Write).await?;
    let path = checked_path(&location.path, false)?;
    drive
        .work(key, true, move |workspace| {
            let (dir, name) = parent(&workspace.files()?, &path)?;
            ensure_quota(&workspace, share.quota_bytes, data.len() as u64)?;
            let uploads = workspace.uploads()?;
            let temporary = Uuid::new_v4().to_string();
            let result = (|| {
                let mut file = uploads
                    .open_with(&temporary, OpenOptions::new().write(true).create_new(true))
                    .map_err(fs_error)?;
                file.write_all(&data)
                    .and_then(|()| file.sync_all())
                    .map_err(fs_error)?;
                drop(file);
                publish(&uploads, OsStr::new(&temporary), &dir, &name)
            })();
            if result.is_err() {
                let _ = uploads.remove_file(temporary);
            }
            result?;
            tracing::info!(%actor, share=%id, "Published shared Drive file");
            Ok(StatusCode::CREATED)
        })
        .await
}
