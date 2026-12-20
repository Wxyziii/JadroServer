use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use cap_std::fs::OpenOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{ffi::OsStr, io::Write};
use uuid::Uuid;

use crate::{
    Drive, DriveAuth, DriveState, Drives, SharedScope,
    error::{Api, ApiError, fs_error},
    listing,
    listing::{Listing, list_directory},
    operations,
    paths::{Location, checked_path, identifier, open_directory, parent, publish},
    quota,
    quota::ensure_quota,
    storage::Upload,
    thumbnail as images, transfer,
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

async fn select(
    drives: &Drives,
    actor: &str,
    id: &str,
    needed: Access,
) -> Api<(Drive, Share, String)> {
    let id = identifier(id)?;
    let policy = drives.shared_policy()?;
    let (share, access) = if let Some(share) = policy.workspaces.get(&id) {
        let access = share
            .access(actor, &policy.groups)
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
        (share.clone(), access)
    } else {
        let db = drives
            .managed
            .as_ref()
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
        let (_, share, access) = crate::managed::visible(db, actor, Some(&id))
            .await?
            .into_iter()
            .next()
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
        (share, access)
    };
    if access < needed {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    Ok((
        drives.select(actor, Some(&share.volume))?,
        share,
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
    let (drive, share, key) = select(drives, &actor, id, needed).await?;
    Ok((drive, share, key, actor))
}

#[derive(Deserialize)]
pub(crate) struct Discovery {
    #[serde(default)]
    include_usage: bool,
    after: Option<String>,
    limit: Option<usize>,
}

pub(crate) async fn discover<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Discovery>,
) -> Api<Json<Value>> {
    let actor = state.operator(&headers).await?;
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let policy = drives.shared_policy()?;
    let after = query.after.as_deref().map(identifier).transpose()?;
    let paged = query.include_usage || query.limit.is_some() || after.is_some();
    let max_limit = if query.include_usage { 8 } else { 128 };
    let limit = query.limit.unwrap_or(max_limit);
    if !(1..=max_limit).contains(&limit) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut workspaces: BTreeMap<_, _> = if let Some(db) = &drives.managed {
        crate::managed::visible(db, &actor, None)
            .await?
            .into_iter()
            .map(|(id, share, access)| (id, (share, access)))
            .collect()
    } else {
        BTreeMap::new()
    };
    for (id, share) in &policy.workspaces {
        workspaces.remove(id);
        if let Some(access) = share.access(&actor, &policy.groups) {
            workspaces.insert(id.clone(), (share.clone(), access));
        }
    }
    let mut items = Vec::new();
    let mut next_after = None;
    for (id, (share, access)) in &workspaces {
        if after.as_ref().is_some_and(|after| id <= after) {
            continue;
        }
        let Ok(drive) = drives.select(&actor, Some(&share.volume)) else {
            continue;
        };
        if items.len() == limit {
            next_after = items
                .last()
                .and_then(|item: &Value| item["id"].as_str())
                .map(str::to_owned);
            break;
        }
        let mut item = json!({"id":id,"name":share.name,"volume":share.volume,
                    "access":access,"owned":actor==share.owner,"quota_bytes":share.quota_bytes});
        if query.include_usage {
            let usage = drive
                .read_existing(format!("{PREFIX}{id}"), |workspace| {
                    quota::quota_usage(&workspace)
                })
                .await
                .ok();
            if select(drives, &actor, id, Access::Read).await.is_err() {
                continue;
            }
            item["used_bytes"] = json!(usage.map(|(used, _)| used));
            item["reserved_upload_bytes"] = json!(usage.map(|(_, reserved)| reserved));
        }
        items.push(item);
    }
    let mut response = json!({"items":items});
    if paged {
        response["next_after"] = json!(next_after);
    }
    Ok(Json(response))
}

pub(crate) async fn stream<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(options): Query<crate::directory_watch::Options>,
    ws: axum::extract::WebSocketUpgrade,
) -> Api<Response> {
    use axum::extract::ws::Message;
    use std::time::Duration;
    use tokio::sync::broadcast::error::RecvError;

    let (drive, share, key, actor) = authorize(&state, &headers, &workspace, Access::Read).await?;
    let id = identifier(&workspace)?;
    let mut receiver = drive.transfers.subscribe();
    let mut watch = options.start(&drive, &key).await?;
    let message = crate::events::shared_message(&id).to_string();
    let volume = share.volume;
    Ok(ws.max_message_size(1024).max_frame_size(1024).on_upgrade(move |mut socket| async move {
        let mut timer = tokio::time::interval(Duration::from_secs(5));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let changed = tokio::select! {
                incoming = socket.recv() => {
                    match incoming {
                        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                        _ => continue,
                    }
                }
                _ = timer.tick() => {
                    if !matches!(authorize(&state, &headers, &id, Access::Read).await,
                        Ok((_, current, _, current_actor)) if current.volume == volume && current_actor == actor) {
                        break;
                    }
                    match crate::directory_watch::changed(&mut watch,&drive,&key).await {
                        Ok(true)=>true,Ok(false)=>continue,Err(_)=>break,
                    }
                },
                incoming = receiver.recv() => match incoming {
                    Ok((owner, event)) if owner == key && matches!(
                        event["type"].as_str(), Some("drive.shared_changed" | "drive.upload_completed")
                    ) => true,
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => break,
                }
            };
            if !matches!(authorize(&state, &headers, &id, Access::Read).await,
                        Ok((_, current, _, current_actor)) if current.volume == volume && current_actor == actor) {
                break;
            }
            if changed && !matches!(
                tokio::time::timeout(Duration::from_secs(5), socket.send(Message::Text(message.clone().into()))).await,
                Ok(Ok(()))
            ) {
                break;
            }
        }
    }))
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

pub(crate) async fn mkdir<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(location): Json<Location>,
) -> Api<StatusCode> {
    let (drive, _, key, actor) = authorize(&state, &headers, &id, Access::Write).await?;
    let path = checked_path(&location.path, false)?;
    let changed = crate::events::SharedChange::new(&drive, &key);
    drive
        .work(key, true, move |workspace| {
            let (dir, name) = parent(&workspace.files()?, &path)?;
            dir.create_dir(name).map_err(fs_error)?;
            tracing::info!(%actor, share=%id, "Created shared Drive directory");
            changed.publish();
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
    let changed = crate::events::SharedChange::new(&drive, &key);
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
            changed.publish();
            Ok(StatusCode::CREATED)
        })
        .await
}

async fn scoped<A: DriveAuth>(
    mut state: DriveState<A>,
    headers: &HeaderMap,
    id: &str,
    access: Access,
) -> Api<State<DriveState<A>>> {
    let (mut drive, share, key, actor) = authorize(&state, headers, id, access).await?;
    drive.quota = share.quota_bytes;
    state.scope = Some(SharedScope { drive, key, actor });
    Ok(State(state))
}

pub(crate) async fn download<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<transfer::Download>,
) -> Api<Response> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    transfer::download(state, headers, Query(query)).await
}

pub(crate) async fn archive<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<crate::paths::Location>,
) -> Api<Response> {
    let (mut drive, original, key, actor) =
        authorize(&state, &headers, &workspace, Access::Read).await?;
    drive.quota = original.quota_bytes;
    let mut scope = state.clone();
    scope.scope = Some(SharedScope { drive, key, actor });
    let response = crate::archive::download(State(scope), headers.clone(), Query(query)).await?;
    let (_, current, _, _) = authorize(&state, &headers, &workspace, Access::Read).await?;
    if original.volume != current.volume {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    Ok(response)
}

pub(crate) async fn search<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<listing::SearchQuery>,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    listing::search(state, headers, Query(query)).await
}

pub(crate) async fn usage<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    quota::usage(state, headers).await
}

pub(crate) async fn preview<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    transfer::preview(state, headers, Query(query)).await
}

pub(crate) async fn thumbnail<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Response> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    images::thumbnail(state, headers, Query(query)).await
}

pub(crate) async fn copy<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(body): Json<operations::Transfer>,
) -> Api<StatusCode> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    operations::copy(state, headers, Json(body)).await
}

pub(crate) async fn move_entry<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(body): Json<operations::Transfer>,
) -> Api<StatusCode> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    operations::move_entry(state, headers, Json(body)).await
}

pub(crate) async fn trash<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Read).await?;
    operations::recycle_list(state, headers, Query(query)).await
}

pub(crate) async fn recycle<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Location>,
) -> Api<(StatusCode, Json<operations::Trash>)> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    operations::recycle(state, headers, Json(body)).await
}

pub(crate) async fn purge<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    axum::Extension(db): axum::Extension<sqlx::SqlitePool>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(input): Json<operations::PurgeInput>,
) -> Api<Json<Value>> {
    let drives = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let policy = drives.serialize_shared_policy().await;
    let (drive, share, key, actor) = authorize(&state, &headers, &workspace, Access::Write).await?;
    if share.owner != actor {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    let ids = input.selection()?;
    let audit_error = |_| ApiError(StatusCode::INTERNAL_SERVER_ERROR);
    let mut tx = db.begin().await.map_err(audit_error)?;
    for id in &ids {
        jadro_database::audit(
            &mut tx,
            &actor,
            "drive.shared.purge_requested",
            &format!("{key}/{id}"),
        )
        .await
        .map_err(audit_error)?;
    }
    tx.commit().await.map_err(audit_error)?;
    state.operator(&headers).await?;
    let changed = crate::events::SharedChange::new(&drive, &key);
    drive
        .work_existing(key, move |workspace| {
            let _policy = policy;
            let result = operations::purge_selected(&workspace.trash()?, ids);
            changed.publish();
            Ok(result)
        })
        .await
}

pub(crate) async fn restore<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    operations::restore(state, Path(id), headers).await
}

pub(crate) async fn list_uploads<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::list_uploads(state, headers).await
}

pub(crate) async fn begin_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(workspace): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Upload>,
) -> Api<(StatusCode, Json<Value>)> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::begin_upload(state, headers, Json(body)).await
}

pub(crate) async fn upload_status<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::upload_status(state, Path(id), headers).await
}

pub(crate) async fn cancel_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::cancel_upload(state, Path(id), headers).await
}

pub(crate) async fn write_chunk<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Api<Response> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::write_chunk(state, Path(id), headers, body).await
}

pub(crate) async fn finish_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path((workspace, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<(StatusCode, HeaderMap)> {
    let state = scoped(state, &headers, &workspace, Access::Write).await?;
    transfer::finish_upload(state, Path(id), headers).await
}

pub(crate) async fn job_workspace(
    drives: &Drives,
    actor: &str,
    workspace: &str,
    volume: &str,
) -> Api<(Drive, String)> {
    let (mut drive, share, key) = select(drives, actor, workspace, Access::Write).await?;
    if share.volume != volume {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    drive.quota = share.quota_bytes;
    Ok((drive, key))
}
