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
use tokio::sync::{Semaphore, mpsc};

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    paths::{Location, checked_path, open_directory, open_file},
};

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;
const CHUNK: usize = 256 * 1024;
static ARCHIVES: Semaphore = Semaphore::const_new(2);

/// Hands the archive to the response in chunks, so a folder of any size streams with bounded memory.
struct Stream {
    sender: mpsc::Sender<io::Result<Bytes>>,
    buffer: Vec<u8>,
}

impl Stream {
    fn send(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(
            &mut self.buffer,
            Vec::with_capacity(CHUNK),
        ));
        // The download was cancelled when the response dropped its receiver.
        self.sender
            .blocking_send(Ok(chunk))
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= CHUNK {
            self.send()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()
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
    // Answer a missing folder with a status code before the response starts.
    let checked = path.clone();
    drive
        .clone()
        .read_existing(actor.clone(), move |workspace| {
            open_directory(&workspace.files()?, &checked).map(drop)
        })
        .await?;
    let (sender, receiver) = mpsc::channel::<io::Result<Bytes>>(8);
    let failure = sender.clone();
    tokio::spawn(async move {
        let result = drive
            .read_existing(actor, move |workspace| {
                // Holds one of two archive slots and a volume read slot until the last byte.
                let _permit = permit;
                let folder = open_directory(&workspace.files()?, &path)?;
                let mut archive = Builder::new(Stream {
                    sender,
                    buffer: Vec::with_capacity(CHUNK),
                });
                let mut remaining = MAX_ENTRIES;
                append(&mut archive, &folder, "", 0, &mut remaining)?;
                archive
                    .into_inner()
                    .and_then(|mut stream| stream.flush())
                    .map_err(archive_error)
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(status = %error.0, "Drive folder archive ended early");
            // An error chunk aborts the transfer, so the client never mistakes it for a whole archive.
            let _ = failure
                .send(Err(io::Error::other("archive incomplete")))
                .await;
        }
    });
    let body = tokio_stream::wrappers::ReceiverStream::new(receiver);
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
        Body::from_stream(body),
    )
        .into_response())
}

fn append(
    archive: &mut Builder<impl Write>,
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
