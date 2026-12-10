//! Copy a regular file across volumes and optionally retire the source into its recycle bin.

use std::io::{self, Read, Seek, SeekFrom, Write};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use cap_std::fs::{Metadata, OpenOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    operations::{MAX_COPY, recycle_file},
    paths::{checked_path, open_file, parent, publish},
    quota::ensure_quota,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileLocation {
    pub(crate) volume: String,
    pub(crate) path: String,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    #[default]
    Copy,
    Move,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Migration {
    pub(crate) source: FileLocation,
    pub(crate) destination: FileLocation,
    pub(crate) operation: Operation,
}

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
    pub(crate) source_recycle_id: Option<String>,
}

fn compare_source(before: &Metadata, after: &Metadata) -> Api<()> {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if before.dev() != after.dev() || before.ino() != after.ino() || after.nlink() != 1 {
            return Err(ApiError(StatusCode::CONFLICT));
        }
    }
    if !after.is_file()
        || after.len() != before.len()
        || after.modified().map_err(fs_error)? != before.modified().map_err(fs_error)?
    {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    Ok(())
}

pub(crate) enum Checkpoint {
    Copying {
        bytes: u64,
        total: u64,
    },
    Verifying,
    Publishing {
        bytes: u64,
        sha256: String,
        source_recycle_id: Option<String>,
    },
}

pub(crate) struct Control {
    pub limit: u64,
    pub job: Option<String>,
    pub workspace: Option<String>,
    pub check: Box<dyn FnMut(Checkpoint) -> Api<()> + Send>,
}

pub(crate) fn stream_digest(
    source: impl Read,
    mut target: impl Write,
    size: u64,
    mut progress: impl FnMut(u64) -> Api<()>,
) -> Api<String> {
    let mut reader = source.take(size + 1);
    let mut buffer = [0; 64 * 1024];
    let mut digest = Sha256::new();
    let mut total = 0;
    loop {
        let count = reader.read(&mut buffer).map_err(fs_error)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > size {
            return Err(ApiError(StatusCode::CONFLICT));
        }
        target.write_all(&buffer[..count]).map_err(fs_error)?;
        digest.update(&buffer[..count]);
        progress(total)?;
    }
    if total != size {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) async fn transfer<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Json(request): Json<Migration>,
) -> Api<(StatusCode, Json<Outcome>)> {
    let volumes = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let actor = state.operator(&headers).await?;
    if request.source.volume == request.destination.volume {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let result = execute(
        volumes,
        actor,
        request,
        Control {
            limit: MAX_COPY,
            job: None,
            workspace: None,
            check: Box::new(|_| Ok(())),
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(result)))
}

pub(crate) async fn transfer_workspace(
    volumes: &crate::Drives,
    actor: String,
    request: &Migration,
    workspace: Option<&str>,
) -> Api<(crate::Drive, crate::Drive, String)> {
    if let Some(workspace) = workspace {
        if request.source.volume != request.destination.volume
            || matches!(request.operation, Operation::Move)
        {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        let (drive, key) =
            crate::shared::job_workspace(volumes, &actor, workspace, &request.source.volume)
                .await?;
        return Ok((drive.clone(), drive, key));
    }
    Ok((
        volumes.select(&actor, Some(&request.source.volume))?,
        volumes.select(&actor, Some(&request.destination.volume))?,
        actor,
    ))
}

pub(crate) async fn execute(
    volumes: &crate::Drives,
    actor: String,
    request: Migration,
    mut control: Control,
) -> Api<Outcome> {
    let (origin, target, actor) =
        transfer_workspace(volumes, actor, &request, control.workspace.as_deref()).await?;
    let source_path = checked_path(&request.source.path, false)?;
    let destination_path = checked_path(&request.destination.path, false)?;
    if matches!(request.operation, Operation::Move) && !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }

    let from = origin.clone();
    let destination_actor = actor.clone();
    origin
        .work(actor, true, move |source| {
            let destination = target.workspace(&destination_actor)?;
            let (source_dir, source_name) = parent(&source.files()?, &source_path)?;
            let (destination_dir, destination_name) =
                parent(&destination.files()?, &destination_path)?;
            let mut readable = open_file(&source_dir, &source_name)?;
            let initial = readable.metadata().map_err(fs_error)?;
            let size = initial.len();
            if size > control.limit {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            let staging = destination.uploads()?;
            let temporary = if let Some(job) = control.job.as_deref() {
                let temporary = format!("copy-{job}");
                if let Err(error) = staging.remove_file(&temporary)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(fs_error(error));
                }
                match destination_dir.symlink_metadata(&destination_name) {
                    Ok(_) => return Err(ApiError(StatusCode::CONFLICT)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(fs_error(error)),
                }
                temporary
            } else {
                Uuid::new_v4().to_string()
            };
            (control.check)(Checkpoint::Copying {
                bytes: 0,
                total: size,
            })?;
            ensure_quota(&destination, target.quota, size)?;
            let mut file = staging
                .open_with(
                    &temporary,
                    OpenOptions::new().read(true).write(true).create_new(true),
                )
                .map_err(fs_error)?;
            let result = (|| {
                let expected = stream_digest(&mut readable, &mut file, size, |bytes| {
                    (control.check)(Checkpoint::Copying { bytes, total: size })
                })?;
                file.sync_all().map_err(fs_error)?;
                file.seek(SeekFrom::Start(0)).map_err(fs_error)?;
                if stream_digest(&mut file, io::sink(), size, |_| {
                    (control.check)(Checkpoint::Verifying)
                })? != expected
                {
                    return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR));
                }
                readable.seek(SeekFrom::Start(0)).map_err(fs_error)?;
                if stream_digest(&mut readable, io::sink(), size, |_| {
                    (control.check)(Checkpoint::Verifying)
                })? != expected
                {
                    return Err(ApiError(StatusCode::CONFLICT));
                }
                compare_source(
                    &initial,
                    &source_dir
                        .symlink_metadata(&source_name)
                        .map_err(fs_error)?,
                )?;
                // Verify the active mount identities again after the bounded streaming work.
                from.root
                    .users()
                    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
                target
                    .root
                    .users()
                    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
                let source_recycle_id = match request.operation {
                    Operation::Copy => None,
                    Operation::Move => control.job.clone(),
                };
                (control.check)(Checkpoint::Publishing {
                    bytes: size,
                    sha256: expected.clone(),
                    source_recycle_id: source_recycle_id.clone(),
                })?;
                drop(file);
                publish(
                    &staging,
                    temporary.as_ref(),
                    &destination_dir,
                    &destination_name,
                )?;
                #[cfg(target_os = "linux")]
                destination_dir
                    .open(".")
                    .and_then(|dir| dir.sync_all())
                    .map_err(fs_error)?;
                let source_recycle_id = match request.operation {
                    Operation::Copy => None,
                    Operation::Move => {
                        compare_source(
                            &initial,
                            &source_dir
                                .symlink_metadata(&source_name)
                                .map_err(fs_error)?,
                        )?;
                        Some(
                            recycle_file(
                                &source,
                                &source_dir,
                                &source_name,
                                request.source.path,
                                source_recycle_id,
                            )?
                            .id,
                        )
                    }
                };
                Ok(Outcome {
                    bytes: size,
                    sha256: expected,
                    source_recycle_id,
                })
            })();
            if result.is_err() {
                let _ = staging.remove_file(temporary);
            }
            result
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_requires_the_exact_source_length() {
        let mut destination = Vec::new();
        let hash = stream_digest(b"data".as_slice(), &mut destination, 4, |_| Ok(())).unwrap();
        assert_eq!(hash.len(), 64);
        assert_eq!(destination, b"data");
        assert!(stream_digest(b"data".as_slice(), io::sink(), 3, |_| Ok(())).is_err());
        assert!(stream_digest(b"data".as_slice(), io::sink(), 5, |_| Ok(())).is_err());
    }
}
