use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use serde_json::{Value, json};

use crate::{
    DriveAuth, DriveState,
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

/// Entries counted for one usage total. Counting reads only directory metadata, so two million
/// entries take a few seconds on an SSD; a household library stays well below that.
const MAX_COUNTED_ENTRIES: usize = 2_000_000;
const MAX_COUNTED_DEPTH: u32 = 256;

fn storage_usage(workspace: &Workspace) -> Api<Usage> {
    let mut budget = MAX_COUNTED_ENTRIES;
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
        let actual = match uploads.symlink_metadata(data_name(id)) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Err(ApiError(StatusCode::FORBIDDEN)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(fs_error(error)),
        };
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
    if depth > MAX_COUNTED_DEPTH {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Drive, storage::WorkspaceWrites};
    use std::{path::Path, sync::Arc};

    fn fixture(path: &Path) -> Workspace {
        let root = serde_json::from_value(json!({"path":path})).unwrap();
        let drive = Drive::new(root, Arc::new(WorkspaceWrites::default()), Some(1024)).unwrap();
        drive.workspace("fixture").unwrap()
    }

    fn check_logical(workspace: &Workspace) {
        let uploads = workspace.uploads().unwrap();
        let files = workspace.files().unwrap();
        uploads
            .write("sample.json", br#"{"path":"a","size":500}"#)
            .unwrap();
        assert_eq!(storage_usage(workspace).unwrap().remaining, 500);
        uploads.write("sample.data", [0; 100]).unwrap();
        let usage = storage_usage(workspace).unwrap();
        assert_eq!(usage.remaining, 400);
        ensure_quota(workspace, 1024, 1024 - usage.total()).unwrap();
        assert_eq!(
            ensure_quota(workspace, 1024, 1025 - usage.total())
                .unwrap_err()
                .0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        files.create("sparse").unwrap().set_len(4096).unwrap();
        assert_eq!(
            ensure_quota(workspace, 1024, 0).unwrap_err().0,
            StatusCode::INSUFFICIENT_STORAGE
        );
        files.remove_file("sparse").unwrap();
    }

    #[test]
    fn upload_reservations_survive_missing_staged_data() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&path).unwrap();
        check_logical(&fixture(&path));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires the isolated ext4 project quota runner"]
    fn project_quota_and_reservations() {
        use std::io::Write;
        let path = std::env::var_os("JADRO_QUOTA_FIXTURE").unwrap();
        let workspace = fixture(Path::new(&path));
        check_logical(&workspace);
        // With enough logical room, the second limit must still reject the allocation.
        ensure_quota(&workspace, 16 * 1024 * 1024, 10 * 1024 * 1024).unwrap();
        let mut file = workspace.files().unwrap().create("allocated").unwrap();
        let err = file
            .write_all(&vec![1; 10 * 1024 * 1024])
            .and_then(|_| file.sync_all())
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::QuotaExceeded);
        assert_eq!(fs_error(err).0, StatusCode::INSUFFICIENT_STORAGE);
    }
}
