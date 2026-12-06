use std::{
    collections::BTreeMap,
    io,
    time::{Duration, SystemTime},
};

use axum::http::StatusCode;
use cap_std::fs::Dir;
use uuid::Uuid;

use crate::{
    error::{Api, ApiError, fs_error},
    storage::{data_name, meta_name},
};

const SCAN_LIMIT: usize = 4096;

/// Called under Drive's write permit before allocating a new upload.
pub(crate) fn remove_expired(uploads: &Dir, max_age: Duration) -> Api<()> {
    let cutoff = SystemTime::now()
        .checked_sub(max_age)
        .ok_or(ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    let mut expired = BTreeMap::<String, bool>::new();
    for (index, entry) in uploads.entries().map_err(fs_error)?.enumerate() {
        if index >= SCAN_LIMIT {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
        }
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name
            .strip_suffix(".json")
            .or_else(|| name.strip_suffix(".data"))
        else {
            continue;
        };
        if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
            continue;
        }
        let metadata = uploads.symlink_metadata(&name).map_err(fs_error)?;
        let is_stale_file = metadata.is_file()
            && metadata
                .modified()
                .is_ok_and(|modified| modified.into_std() <= cutoff);
        expired
            .entry(id.to_owned())
            .and_modify(|stale| *stale &= is_stale_file)
            .or_insert(is_stale_file);
    }
    for (id, stale) in expired {
        if stale {
            remove_if_present(uploads, &data_name(&id))?;
            remove_if_present(uploads, &meta_name(&id))?;
        }
    }
    Ok(())
}

fn remove_if_present(dir: &Dir, name: &str) -> Api<()> {
    match dir.remove_file(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(fs_error(error)),
    }
}
