use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use serde_json::{Value, json};

use crate::{
    DriveAuth, DriveState, MAX_LIST_ENTRIES,
    error::{Api, ApiError, fs_error},
    paths::read_json,
    storage::{Upload, Workspace, data_name},
};

pub(crate) async fn usage<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    let quota = drive.quota;
    drive
        .work(actor, false, move |workspace| {
            let usage = storage_usage(&workspace)?;
            Ok(Json(
                json!({"files_bytes":usage.files,"uploads_bytes":usage.staged,
            "trash_bytes":usage.trash,"reserved_upload_bytes":usage.remaining,"quota_bytes":quota}),
            ))
        })
        .await
}

struct Usage {
    files: u64,
    staged: u64,
    trash: u64,
    remaining: u64,
}

impl Usage {
    fn total(&self) -> u64 {
        self.files
            .saturating_add(self.staged)
            .saturating_add(self.trash)
            .saturating_add(self.remaining)
    }
}

fn storage_usage(workspace: &Workspace) -> Api<Usage> {
    let mut budget = MAX_LIST_ENTRIES;
    let uploads = workspace.uploads()?;
    let mut remaining = 0_u64;
    for entry in uploads.entries().map_err(fs_error)? {
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let declared: Upload = read_json(&uploads, &name)?;
        let actual = uploads
            .symlink_metadata(data_name(id))
            .ok()
            .map_or(declared.size, |meta| meta.len());
        remaining = remaining.saturating_add(declared.size.saturating_sub(actual));
    }
    Ok(Usage {
        files: tree_bytes(&workspace.files()?, &mut budget, 0)?,
        staged: tree_bytes(&uploads, &mut budget, 0)?,
        trash: tree_bytes(&workspace.trash()?, &mut budget, 0)?,
        remaining,
    })
}

pub(crate) fn quota_usage(workspace: &Workspace) -> Api<(u64, u64)> {
    let usage = storage_usage(workspace)?;
    Ok((
        usage.total().saturating_sub(usage.remaining),
        usage.remaining,
    ))
}

pub(crate) fn ensure_quota(workspace: &Workspace, quota: u64, additional: u64) -> Api<()> {
    if storage_usage(workspace)?.total().saturating_add(additional) > quota {
        return Err(ApiError(StatusCode::INSUFFICIENT_STORAGE));
    }
    Ok(())
}

pub(crate) fn tree_bytes(root: &Dir, remaining: &mut usize, depth: u32) -> Api<u64> {
    if depth > 64 {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut bytes = 0_u64;
    for entry in root.entries().map_err(fs_error)? {
        *remaining = remaining
            .checked_sub(1)
            .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
        let entry = entry.map_err(fs_error)?;
        let kind = entry.file_type().map_err(fs_error)?;
        if kind.is_file() {
            bytes = bytes.saturating_add(entry.metadata().map_err(fs_error)?.len());
        } else if kind.is_dir() {
            let dir = root
                .open_dir_nofollow(entry.file_name())
                .map_err(fs_error)?;
            bytes = bytes.saturating_add(tree_bytes(&dir, remaining, depth + 1)?);
        }
    }
    Ok(bytes)
}
