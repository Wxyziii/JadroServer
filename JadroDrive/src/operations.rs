use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::{self, Read},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
};
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    listing::Listing,
    paths::{
        Location, checked_path, create_json, identifier, open_file, parent, publish, read_json,
    },
    quota::{ensure_quota, tree_bytes},
    storage::{Workspace, data_name, meta_name},
};

pub(crate) const MAX_COPY: u64 = 256 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct Transfer {
    source: String,
    destination: String,
}

pub(crate) async fn mkdir<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(query): Json<Location>,
) -> Api<StatusCode> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, false)?;
    drive
        .work(actor, true, move |workspace| {
            let (directory, name) = parent(&workspace.files()?, &path)?;
            directory.create_dir(name).map_err(fs_error)?;
            Ok(StatusCode::CREATED)
        })
        .await
}

pub(crate) async fn copy<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(transfer): Json<Transfer>,
) -> Api<StatusCode> {
    let (drive, actor) = state.access(&headers).await?;
    let source = checked_path(&transfer.source, false)?;
    let target = checked_path(&transfer.destination, false)?;
    let quota = drive.quota;
    let changed = crate::events::SharedChange::new(&drive, &actor);
    drive
        .work(actor, true, move |workspace| {
            let user_files = workspace.files()?;
            let (destination, name) = parent(&user_files, &target)?;
            let uploads = workspace.uploads()?;
            let staging = Uuid::new_v4().to_string();
            let (source_dir, source_name) = parent(&user_files, &source)?;
            let readable = open_file(&source_dir, source_name)?;
            let size = readable.metadata().map_err(fs_error)?.len();
            if size > MAX_COPY {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            ensure_quota(&workspace, quota, size)?;
            let mut readable = readable.take(size + 1);

            let mut file = uploads
                .open_with(&staging, OpenOptions::new().write(true).create_new(true))
                .map_err(fs_error)?;
            let result = (|| {
                if io::copy(&mut readable, &mut file).map_err(fs_error)? > size {
                    return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
                }
                file.sync_all().map_err(fs_error)?;
                drop(file);
                publish(&uploads, OsStr::new(&staging), &destination, &name)?;
                changed.publish();
                Ok(StatusCode::CREATED)
            })();
            if result.is_err() {
                let _ = uploads.remove_file(staging);
            }
            result
        })
        .await
}

pub(crate) async fn move_entry<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(transfer): Json<Transfer>,
) -> Api<StatusCode> {
    let (drive, actor) = state.access(&headers).await?;
    let source = checked_path(&transfer.source, false)?;
    let target = checked_path(&transfer.destination, false)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    let changed = crate::events::SharedChange::new(&drive, &actor);
    drive
        .work(actor, true, move |workspace| {
            let root = workspace.files()?;
            let (source, name) = parent(&root, &source)?;
            let (target, next) = parent(&root, &target)?;
            publish(&source, &name, &target, &next)?;
            changed.publish();
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Trash {
    pub(crate) id: String,
    path: String,
    #[serde(default)]
    pub(crate) deleted_at: Option<u64>,
}

pub(crate) async fn recycle<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(location): Json<Location>,
) -> Api<(StatusCode, Json<Trash>)> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&location.path, false)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    let changed = crate::events::SharedChange::new(&drive, &actor);
    drive
        .work(actor, true, move |workspace| {
            let (source, name) = parent(&workspace.files()?, &path)?;
            let item = recycle_file(&workspace, &source, &name, location.path, None)?;
            changed.publish();
            Ok((StatusCode::CREATED, Json(item)))
        })
        .await
}

pub(crate) fn recycle_file(
    workspace: &Workspace,
    source: &Dir,
    name: &OsStr,
    path: String,
    id: Option<String>,
) -> Api<Trash> {
    #[cfg(target_os = "linux")]
    let durable = id.is_some();
    let id = id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let trash = workspace.trash()?;
    let item = Trash {
        id: id.clone(),
        path,
        deleted_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|time| time.as_secs()),
    };
    create_json(&trash, &meta_name(&id), &item)?;
    if let Err(error) = publish(source, name, &trash, OsStr::new(&data_name(&id))) {
        let _ = trash.remove_file(meta_name(&id));
        return Err(error);
    }
    #[cfg(target_os = "linux")]
    if durable {
        trash
            .open(".")
            .and_then(|dir| dir.sync_all())
            .map_err(fs_error)?;
        source
            .open(".")
            .and_then(|dir| dir.sync_all())
            .map_err(fs_error)?;
    }
    Ok(item)
}

pub(crate) async fn recycle_list<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    drive
        .work(actor, false, move |workspace| {
            let trash = workspace.trash()?;
            let mut items = BTreeMap::new();
            let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
            for entry in trash.entries().map_err(fs_error)? {
                let entry = entry.map_err(fs_error)?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Some(id) = name.strip_suffix(".json") else {
                    continue;
                };
                if query.after.as_deref().is_some_and(|after| id <= after)
                    || !trash.exists(data_name(id))
                {
                    continue;
                }
                items.insert(id.to_owned(), name);
                if items.len() > limit {
                    items.pop_last();
                }
            }
            let next_after = items.last_key_value().map(|(id, _)| id.clone());
            let mut remaining = crate::MAX_LIST_ENTRIES;
            let mut details = Vec::with_capacity(items.len());
            for (id, name) in items {
                let record = match read_json::<Trash>(&trash, &name) {
                    Ok(record) => record,
                    Err(error) if error.0 == StatusCode::NOT_FOUND => continue,
                    Err(error) => return Err(error),
                };
                let data = data_name(&id);
                let metadata = match trash.symlink_metadata(&data) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(fs_error(error)),
                };
                let size_bytes = if metadata.is_dir() {
                    let dir = trash.open_dir_nofollow(&data).map_err(fs_error)?;
                    match tree_bytes(&dir, &mut remaining, 0) {
                        Ok(size) => Some(size),
                        Err(error) if error.0 == StatusCode::PAYLOAD_TOO_LARGE => None,
                        Err(error) => return Err(error),
                    }
                } else {
                    metadata.is_file().then(|| metadata.len())
                };
                let deleted_at = record.deleted_at.or_else(|| {
                    trash.symlink_metadata(&name).ok()?.modified().ok()?.into_std()
                        .duration_since(UNIX_EPOCH).ok().map(|time| time.as_secs())
                });
                details.push(json!({"id":record.id,"path":record.path,"size_bytes":size_bytes,"deleted_at":deleted_at}));
            }
            Ok(Json(json!({"next_after":next_after,"items":details})))
        })
        .await
}

pub(crate) async fn restore<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let (drive, actor) = state.access(&headers).await?;
    let id = identifier(&id)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    let changed = crate::events::SharedChange::new(&drive, &actor);
    drive
        .work(actor, true, move |workspace| {
            let trash = workspace.trash()?;
            let info: Trash = read_json(&trash, &meta_name(&id))?;
            let (directory, name) = parent(&workspace.files()?, &checked_path(&info.path, false)?)?;
            publish(&trash, OsStr::new(&data_name(&id)), &directory, &name)?;
            trash.remove_file(meta_name(&id)).map_err(fs_error)?;
            changed.publish();
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PurgeInput {
    ids: Vec<String>,
    confirm: bool,
}

impl PurgeInput {
    pub(crate) fn selection(self) -> Api<BTreeSet<String>> {
        if !self.confirm || self.ids.is_empty() || self.ids.len() > 100 {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        if !cfg!(target_os = "linux") {
            return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
        }
        let ids = self
            .ids
            .iter()
            .map(|id| identifier(id))
            .collect::<Api<BTreeSet<_>>>()?;
        if ids.len() != self.ids.len() {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        Ok(ids)
    }
}

pub(crate) async fn purge<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(input): Json<PurgeInput>,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    let ids = input.selection()?;
    drive
        .work(actor, true, move |workspace| {
            Ok(purge_selected(&workspace.trash()?, ids))
        })
        .await
}

pub(crate) fn purge_selected(trash: &Dir, ids: BTreeSet<String>) -> Json<Value> {
    let items = ids
        .into_iter()
        .map(|id| {
            let status =
                purge_entry(trash, &id).map_or_else(|error| error.0, |_| StatusCode::NO_CONTENT);
            json!({"id":id,"status":status.as_u16()})
        })
        .collect::<Vec<_>>();
    Json(json!({"items":items}))
}

fn sync_trash(trash: &Dir) -> Api<()> {
    trash
        .open(".")
        .and_then(|dir| dir.sync_all())
        .map_err(fs_error)
}

pub(crate) fn purge_entry(trash: &Dir, id: &str) -> Api<()> {
    let metadata = meta_name(id);
    let record = read_json::<Trash>(trash, &metadata)?;
    if record.id != id {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    let data = data_name(id);
    let pending = format!("{id}.purging");
    match trash.symlink_metadata(&data) {
        Ok(_) => publish(trash, OsStr::new(&data), trash, OsStr::new(&pending))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(fs_error(error)),
    }
    // Persist the removal from the restorable namespace before deleting any descendants.
    sync_trash(trash)?;
    match trash.symlink_metadata(&pending) {
        Ok(entry) if entry.is_dir() => trash.remove_dir_all(&pending).map_err(fs_error)?,
        Ok(_) => trash.remove_file(&pending).map_err(fs_error)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(fs_error(error)),
    }
    trash.remove_file(&metadata).map_err(fs_error)?;
    sync_trash(trash)
}
