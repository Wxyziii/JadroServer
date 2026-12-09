use std::io::{self, Read, Write};

use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use tar::{Builder, EntryType, Header};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    paths::{Location, checked_path, open_directory, open_file},
};

const MAX_OUTPUT: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;
const MAX_DEPTH: usize = 16;
static ARCHIVES: Semaphore = Semaphore::const_new(2);

#[derive(Default)]
struct ArchiveBuffer(Vec<u8>);

impl Write for ArchiveBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_OUTPUT - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Download {
    bytes: Vec<u8>,
    _permit: SemaphorePermit<'static>,
}

impl AsRef<[u8]> for Download {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub(crate) async fn download<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(location): Query<Location>,
) -> Api<Response> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&location.path, true)?;
    let permit = ARCHIVES
        .try_acquire()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
    // Hold the output slot until the bytes have been sent or dropped.
    let result = drive
        .read_existing(actor, move |workspace| {
            let folder = open_directory(&workspace.files()?, &path)?;
            let mut archive = Builder::new(ArchiveBuffer::default());
            let mut remaining = MAX_ENTRIES;
            append(&mut archive, &folder, "", 0, &mut remaining)?;
            Ok(Download {
                bytes: archive.into_inner().map_err(archive_error)?.0,
                _permit: permit,
            })
        })
        .await?;
    state.access(&headers).await?;
    let bytes = Bytes::from_owner(result);
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-tar"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"folder.tar\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from(bytes),
    )
        .into_response())
}

fn append(
    archive: &mut Builder<ArchiveBuffer>,
    folder: &Dir,
    prefix: &str,
    depth: usize,
    remaining: &mut usize,
) -> Api<()> {
    if depth > MAX_DEPTH {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut names = folder
        .entries()
        .map_err(fs_error)?
        .take(*remaining + 1)
        .map(|entry| entry.map(|entry| entry.file_name()).map_err(fs_error))
        .collect::<Api<Vec<_>>>()?;
    *remaining = remaining
        .checked_sub(names.len())
        .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
    names.sort_unstable();
    for name in names {
        let name = name.to_str().ok_or(ApiError(StatusCode::CONFLICT))?;
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let safe_path = checked_path(&path, false)?;
        let metadata = folder.symlink_metadata(name).map_err(fs_error)?;
        let mut header = Header::new_gnu();
        if metadata.is_dir() {
            let subfolder = folder.open_dir_nofollow(name).map_err(fs_error)?;
            header.set_entry_type(EntryType::Directory);
            header.set_mode(0o755);
            header.set_size(0);
            archive
                .append_data(&mut header, &safe_path, io::empty())
                .map_err(archive_error)?;
            append(archive, &subfolder, &path, depth + 1, remaining)?;
        } else if metadata.is_file() {
            let file = open_file(folder, name)?;
            let before = file.metadata().map_err(fs_error)?;
            let len = before.len();
            if len > MAX_OUTPUT as u64 {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            header.set_entry_type(EntryType::Regular);
            header.set_mode(0o644);
            header.set_size(len);
            let mut data = file.take(len);
            archive
                .append_data(&mut header, &safe_path, &mut data)
                .map_err(archive_error)?;
            let after = data.get_ref().metadata().map_err(fs_error)?;
            if data.limit() != 0
                || len != after.len()
                || before.modified().ok() != after.modified().ok()
            {
                return Err(ApiError(StatusCode::CONFLICT));
            }
        } else {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
    }
    Ok(())
}

fn archive_error(error: io::Error) -> ApiError {
    match error.kind() {
        io::ErrorKind::FileTooLarge => ApiError(StatusCode::PAYLOAD_TOO_LARGE),
        _ => fs_error(error),
    }
}
