use std::{
    ffi::OsStr,
    io::{Read, Seek, SeekFrom, Write},
    time::UNIX_EPOCH,
};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    migration::stream_digest,
    paths::{Location, checked_path, create_json, identifier, open_file, parent, publish},
    quota::ensure_quota,
    storage::{Upload, data_name, meta_name},
};

pub(crate) const CHUNK: usize = 4 * 1024 * 1024;
const MAX_UPLOAD: u64 = 10 * 1024 * 1024 * 1024;

const FILE_SHA256: &str = "jadro-file-sha256";

#[derive(Deserialize)]
pub(crate) struct Download {
    path: String,
    #[serde(default)]
    sha256: bool,
    /// To look at in a page instead of saving it, for the kinds in [`shown_as`].
    #[serde(default)]
    inline: bool,
}

/// What a browser may show by itself. Never anything that can hold a script, such as HTML or SVG:
/// it would run with the rights of whoever opens it.
fn shown_as(path: &std::path::Path) -> Option<&'static str> {
    let ending = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ending.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "heic" | "heif" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

pub(crate) async fn download<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Download>,
) -> Api<Response> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, false)?;
    let range = headers
        .get(header::RANGE)
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?;
    let shown = if query.inline {
        Some(shown_as(&path).ok_or(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?)
    } else {
        None
    };
    let (file, size, start, length, checksum) = drive
        .work(actor, false, move |workspace| {
            let (directory, name) = parent(&workspace.files()?, &path)?;
            let mut file = open_file(&directory, name)?;
            let size = file.metadata().map_err(fs_error)?.len();
            let (start, length) = range
                .as_deref()
                .map(|range| range_bounds(range, size))
                .transpose()
                .map_err(|_| ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?
                .unwrap_or((0, size));
            let checksum = if query.sha256 {
                if size > crate::operations::MAX_COPY {
                    return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
                }
                Some(stream_digest(&mut file, std::io::sink(), size, |_| Ok(()))?)
            } else {
                None
            };
            file.seek(SeekFrom::Start(start)).map_err(fs_error)?;
            Ok((file.into_std(), size, start, length, checksum))
        })
        .await?;
    use tokio::io::AsyncReadExt;
    let stream = ReaderStream::new(tokio::fs::File::from_std(file).take(length));
    let partial = headers.contains_key(header::RANGE);
    let mut response = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(
            header::CONTENT_TYPE,
            shown.unwrap_or("application/octet-stream"),
        )
        .header(
            header::CONTENT_DISPOSITION,
            if shown.is_some() {
                "inline"
            } else {
                "attachment"
            },
        )
        // The kind above counts, whatever the file really holds.
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header("cross-origin-resource-policy", "same-origin")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length);
    if partial {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", start + length - 1),
        );
    }
    if let Some(checksum) = checksum {
        response = response.header(FILE_SHA256, checksum);
    }
    response
        .body(Body::from_stream(stream))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

fn range_bounds(value: &str, size: u64) -> Result<(u64, u64), ()> {
    let (left, right) = value
        .strip_prefix("bytes=")
        .and_then(|value| value.split_once('-'))
        .ok_or(())?;
    if size == 0 {
        return Err(());
    }
    if left.is_empty() {
        let length = right.parse::<u64>().map_err(|_| ())?.min(size);
        return if length == 0 {
            Err(())
        } else {
            Ok((size - length, length))
        };
    }
    let start = left.parse::<u64>().map_err(|_| ())?;
    let end = if right.is_empty() {
        size - 1
    } else {
        right.parse::<u64>().map_err(|_| ())?.min(size - 1)
    };
    if start > end {
        return Err(());
    }
    Ok((start, end - start + 1))
}

pub(crate) async fn preview<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Json<Value>> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, false)?;
    drive
        .work(actor, false, move |workspace| {
            let mut data = Vec::new();
            let (directory, name) = parent(&workspace.files()?, &path)?;
            open_file(&directory, name)?
                .take(64 * 1024 + 1)
                .read_to_end(&mut data)
                .map_err(fs_error)?;
            let truncated = data.len() > 64 * 1024;
            data.truncate(64 * 1024);
            let text = String::from_utf8(data)
                .map_err(|_| ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
            Ok(Json(json!({"text":text,"truncated":truncated})))
        })
        .await
}

pub(crate) async fn begin_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(mut upload): Json<Upload>,
) -> Api<(StatusCode, Json<Value>)> {
    let (drive, actor) = state.access(&headers).await?;
    upload.uploader = state.uploader();
    checked_path(&upload.path, false)?;
    if upload.size > MAX_UPLOAD {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let quota = drive.quota;
    let max_age = drive.upload_max_age;
    drive
        .work(actor, true, move |workspace| {
            let uploads = workspace.uploads()?;
            if let Some(max_age) = max_age {
                crate::upload_cleanup::remove_expired(&uploads, max_age)?;
            }
            ensure_quota(&workspace, quota, upload.size)?;
            if uploads.entries().map_err(fs_error)?.take(64).count() >= 64 {
                return Err(ApiError(StatusCode::TOO_MANY_REQUESTS));
            }
            let id = Uuid::new_v4().to_string();
            uploads
                .open_with(
                    data_name(&id),
                    OpenOptions::new().write(true).create_new(true),
                )
                .map_err(fs_error)?;
            if let Err(error) = create_json(&uploads, &meta_name(&id), &upload) {
                let _ = uploads.remove_file(data_name(&id));
                return Err(error);
            }
            Ok((
                StatusCode::CREATED,
                Json(json!({"id":id,"offset":0,"size":upload.size})),
            ))
        })
        .await
}

fn check_uploader(upload: &Upload, uploader: &Option<String>) -> Api<()> {
    if &upload.uploader == uploader {
        Ok(())
    } else {
        Err(ApiError(StatusCode::NOT_FOUND))
    }
}

pub(crate) async fn list_uploads<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let uploader = state.uploader();
    let (drive, actor) = state.access(&headers).await?;
    drive.work(actor, false, move |workspace| {
        let uploads = workspace.uploads()?;
        let mut items = Vec::new();
        for (index, entry) in uploads.entries().map_err(fs_error)?.enumerate() {
            if index >= 4096 {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            let entry = entry.map_err(fs_error)?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            let Some(id) = name.strip_suffix(".json") else { continue };
            if !identifier(id).is_ok_and(|canonical| canonical == id) {
                continue;
            }
            let upload = match workspace.upload(id) {
                Ok(upload) => upload,
                Err(error) if error.0 == StatusCode::NOT_FOUND => continue,
                Err(error) => return Err(error),
            };
            if upload.uploader != uploader { continue; }
            let file = match open_file(&uploads, data_name(id)) {
                Ok(file) => file,
                Err(error) if error.0 == StatusCode::NOT_FOUND => continue,
                Err(error) => return Err(error),
            };
            let metadata = file.metadata().map_err(fs_error)?;
            let updated_at = metadata.modified().ok()
                .and_then(|instant| instant.into_std().duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs());
            items.push((updated_at, id.to_owned(), upload, metadata.len()));
        }
        items.sort_unstable_by(|a,b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(Json(json!({"items":items.into_iter().map(|(updated_at,id,upload,offset)|
            json!({"updated_at":updated_at,"id":id,"path":upload.path,"size":upload.size,"offset":offset})
        ).collect::<Vec<_>>()})))
    }).await
}

pub(crate) async fn upload_status<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let uploader = state.uploader();
    let (drive, actor) = state.access(&headers).await?;
    let id = identifier(&id)?;
    drive
        .work(actor, false, move |workspace| {
            let upload = workspace.upload(&id)?;
            check_uploader(&upload, &uploader)?;
            let offset = open_file(&workspace.uploads()?, data_name(&id))?
                .metadata()
                .map_err(fs_error)?
                .len();
            Ok(Json(json!({"id":id,"offset":offset,"size":upload.size})))
        })
        .await
}

pub(crate) async fn cancel_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let uploader = state.uploader();
    let (drive, actor) = state.access(&headers).await?;
    let id = identifier(&id)?;
    drive
        .work(actor, true, move |workspace| {
            if uploader.is_some() {
                check_uploader(&workspace.upload(&id)?, &uploader)?;
            }
            let uploads = workspace.uploads()?;
            uploads.remove_file(data_name(&id)).map_err(fs_error)?;
            uploads.remove_file(meta_name(&id)).map_err(fs_error)?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

pub(crate) async fn write_chunk<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Api<Response> {
    let uploader = state.uploader();
    let (drive, actor) = state.access(&headers).await?;
    let id = identifier(&id)?;
    let offset: u64 = headers
        .get("upload-offset")
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or(ApiError(StatusCode::BAD_REQUEST))?;
    let transfers = drive.transfers.clone();
    let owner = actor.clone();
    drive
        .work(actor, true, move |workspace| {
            let upload = workspace.upload(&id)?;
            check_uploader(&upload, &uploader)?;
            let mut file = workspace
                .uploads()?
                .open_with(
                    data_name(&id),
                    OpenOptions::new().write(true).follow(FollowSymlinks::No),
                )
                .map_err(fs_error)?;
            let current = file.metadata().map_err(fs_error)?.len();
            let header =
                |value: u64| HeaderValue::from_str(&value.to_string()).expect("decimal offset");
            if current != offset {
                return Ok(
                    (StatusCode::CONFLICT, [("upload-offset", header(current))]).into_response()
                );
            }
            let next = offset
                .checked_add(body.len() as u64)
                .filter(|end| *end <= upload.size)
                .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
            file.seek(SeekFrom::Start(offset)).map_err(fs_error)?;
            if let Err(error) = file.write_all(&body).and_then(|_| file.sync_data()) {
                let _ = file.set_len(offset);
                return Err(fs_error(error));
            }
            let _ = transfers.send((
                owner,
                json!({"type":"drive.upload_progress",
                "data":{"id":id,"offset":next,"size":upload.size}}),
            ));
            Ok((StatusCode::NO_CONTENT, [("upload-offset", header(next))]).into_response())
        })
        .await
}

pub(crate) async fn finish_upload<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<(StatusCode, HeaderMap)> {
    let uploader = state.uploader();
    let (drive, actor) = state.access(&headers).await?;
    let id = identifier(&id)?;
    let expected = headers
        .get(FILE_SHA256)
        .map(|value| {
            let value = value
                .to_str()
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
            if value.len() != 64
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(ApiError(StatusCode::BAD_REQUEST));
            }
            Ok(value.to_owned())
        })
        .transpose()?;
    let transfers = drive.transfers.clone();
    let owner = actor.clone();
    drive
        .work(actor, true, move |workspace| {
            let metadata = workspace.upload(&id)?;
            check_uploader(&metadata, &uploader)?;
            let uploads = workspace.uploads()?;
            let path = checked_path(&metadata.path, false)?;
            let (directory, name) = parent(&workspace.files()?, &path)?;
            let mut file = open_file(&uploads, data_name(&id))?;
            let actual = file.metadata().map_err(fs_error)?.len();
            if actual != metadata.size {
                return Err(ApiError(StatusCode::CONFLICT));
            }
            let mut headers = HeaderMap::new();
            if let Some(expected) = expected {
                let actual_digest = stream_digest(&mut file, std::io::sink(), actual, |_| Ok(()))?;
                if actual_digest != expected {
                    return Err(ApiError(StatusCode::CONFLICT));
                }
                headers.insert(
                    FILE_SHA256,
                    HeaderValue::from_str(&actual_digest)
                        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
                );
            }
            drop(file);
            publish(&uploads, OsStr::new(&data_name(&id)), &directory, &name)?;
            uploads.remove_file(meta_name(&id)).map_err(fs_error)?;
            let _ = transfers.send((
                owner,
                json!({"type":"drive.upload_completed",
                "data":{"id":id,"offset":actual,"size":metadata.size}}),
            ));
            Ok((StatusCode::CREATED, headers))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kinds_without_scripts_are_shown() {
        let kind = |name: &str| shown_as(std::path::Path::new(name));
        assert_eq!(kind("a/Photo.JPG"), Some("image/jpeg"));
        assert_eq!(kind("a.b.pdf"), Some("application/pdf"));
        for name in [
            "a.html", "a.svg", "a.xml", "a.xhtml", "a.js", "a.txt", "pdf", ".pdf", "a",
        ] {
            assert_eq!(kind(name), None, "{name}");
        }
    }

    #[test]
    fn range_offsets_are_bounded() {
        assert_eq!(range_bounds("bytes=2-9", 5), Ok((2, 3)));
        assert_eq!(range_bounds("bytes=-20", 5), Ok((0, 5)));
        assert_eq!(range_bounds("bytes=5-", 5), Err(()));
        assert_eq!(range_bounds("bytes=0-1,3-4", 5), Err(()));
    }
}
