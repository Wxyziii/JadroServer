//! Opt-in invalidation for the currently displayed directory, including non-API writers.
use std::{path::PathBuf, time::UNIX_EPOCH};

use axum::http::StatusCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::{
    Drive, MAX_LIST_ENTRIES,
    error::{Api, ApiError, fs_error},
    paths::{checked_path, open_directory},
};

static WATCHES: Semaphore = Semaphore::const_new(64);
static SCANS: Semaphore = Semaphore::const_new(2);

#[derive(Deserialize)]
pub(crate) struct Options {
    watch: Option<String>,
}

pub(crate) struct Watch {
    _permit: SemaphorePermit<'static>,
    path: PathBuf,
    stamp: [u8; 32],
}

async fn snapshot(drive: &Drive, actor: &str, path: PathBuf) -> Api<[u8; 32]> {
    let permit = SCANS
        .acquire()
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    drive
        .clone()
        .read_existing(actor.to_owned(), move |workspace| {
            let _permit = permit;
            let dir = open_directory(&workspace.files()?, &path)?;
            let mut entries = Vec::<[u8; 32]>::new();
            for (i, entry) in dir.entries().map_err(fs_error)?.enumerate() {
                if i >= MAX_LIST_ENTRIES {
                    return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
                }
                let entry = entry.map_err(fs_error)?;
                let name = entry.file_name();
                let meta = dir.symlink_metadata(&name).map_err(fs_error)?;
                if !meta.is_dir() && !meta.is_file() {
                    continue;
                }
                let mut hash = Sha256::new();
                hash.update([u8::from(meta.is_dir())]);
                hash.update(meta.len().to_le_bytes());
                let modified = meta
                    .modified()
                    .map_err(fs_error)?
                    .into_std()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                hash.update(modified.as_nanos().to_le_bytes());
                hash.update(name.as_encoded_bytes());
                entries.push(hash.finalize().into());
            }
            entries.sort_unstable();
            Ok(Sha256::digest(entries.as_flattened()).into())
        })
        .await
}

impl Options {
    pub(crate) async fn start(self, drive: &Drive, key: &str) -> Api<Option<Watch>> {
        let Some(raw) = self.watch else {
            return Ok(None);
        };
        let path = checked_path(&raw, true)?;
        let permit = WATCHES
            .try_acquire()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
        let stamp = snapshot(drive, key, path.clone()).await?;
        Ok(Some(Watch {
            _permit: permit,
            path,
            stamp,
        }))
    }
}

pub(crate) async fn changed(watch: &mut Option<Watch>, drive: &Drive, key: &str) -> Api<bool> {
    let Some(watch) = watch else { return Ok(false) };
    let next = snapshot(drive, key, watch.path.clone()).await?;
    Ok(std::mem::replace(&mut watch.stamp, next) != next)
}
