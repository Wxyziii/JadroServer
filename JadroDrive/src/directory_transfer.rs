use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use axum::http::StatusCode;
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, OpenOptions};
use sha2::{Digest, Sha256};

use crate::{
    Drives,
    error::{Api, ApiError, fs_error},
    migration::{Checkpoint, Control, Migration, Operation, Outcome, stream_digest},
    operations::recycle_file,
    paths::{checked_path, open_directory, open_file, parent, publish},
    quota::ensure_quota,
};

const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 48;
type Manifest = BTreeMap<PathBuf, Option<u64>>;

fn manifest(root: &Dir, control: &mut Control) -> Api<(Manifest, u64)> {
    fn visit(
        dir: &Dir,
        prefix: &Path,
        listed: &mut Manifest,
        bytes: &mut u64,
        depth: usize,
        control: &mut Control,
    ) -> Api<()> {
        for entry in dir.entries().map_err(fs_error)? {
            (control.check)(Checkpoint::Verifying)?;
            if depth >= MAX_DEPTH || listed.len() >= MAX_ENTRIES {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            let entry = entry.map_err(fs_error)?;
            let name = entry.file_name();
            let relative = prefix.join(&name);
            let relative = checked_path(
                relative.to_str().ok_or(ApiError(StatusCode::BAD_REQUEST))?,
                false,
            )?;
            let metadata = dir.symlink_metadata(&name).map_err(fs_error)?;
            if metadata.is_dir() {
                listed.insert(relative.clone(), None);
                let child = dir.open_dir_nofollow(&name).map_err(fs_error)?;
                visit(&child, &relative, listed, bytes, depth + 1, control)?;
            } else if metadata.is_file() {
                let file = open_file(dir, &name)?;
                let len = file.metadata().map_err(fs_error)?.len();
                *bytes = bytes
                    .checked_add(len)
                    .filter(|total| *total <= control.limit)
                    .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
                listed.insert(relative, Some(len));
            } else {
                return Err(ApiError(StatusCode::FORBIDDEN));
            }
        }
        Ok(())
    }

    let mut listed = BTreeMap::new();
    let mut bytes = 0;
    visit(root, Path::new(""), &mut listed, &mut bytes, 0, control)?;
    Ok((listed, bytes))
}

fn sync_tree(root: &Dir, entries: &Manifest) -> Api<()> {
    for (path, size) in entries.iter().rev() {
        if size.is_none() {
            sync_directory(&open_directory(root, path)?)?;
        }
    }
    sync_directory(root)
}

fn sync_directory(dir: &Dir) -> Api<()> {
    dir.open(".")
        .and_then(|file| file.sync_all())
        .map_err(fs_error)
}

fn verify(
    root: &Dir,
    entries: &Manifest,
    checksums: &BTreeMap<&Path, String>,
    control: &mut Control,
) -> Api<()> {
    if &manifest(root, control)?.0 != entries {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    for (path, checksum) in checksums {
        let (dir, filename) = parent(root, path)?;
        let file = open_file(&dir, &filename)?;
        if &stream_digest(file, io::sink(), entries[*path].unwrap_or_default(), |_| {
            (control.check)(Checkpoint::Verifying)
        })? != checksum
        {
            return Err(ApiError(StatusCode::CONFLICT));
        }
    }
    Ok(())
}

fn stage_tree(
    source: &Dir,
    staged: &Dir,
    entries: &Manifest,
    total: u64,
    control: &mut Control,
) -> Api<String> {
    let mut checksums = BTreeMap::new();
    let mut tree = Sha256::new();
    let mut copied = 0;
    (control.check)(Checkpoint::Copying { bytes: 0, total })?;
    for (path, size) in entries {
        let (destination_dir, name) = parent(staged, path)?;
        let path_text = path.to_str().ok_or(ApiError(StatusCode::BAD_REQUEST))?;
        tree.update((path_text.len() as u64).to_be_bytes());
        tree.update(path_text.as_bytes());
        if let Some(size) = *size {
            let (source_dir, source_name) = parent(source, path)?;
            let readable = open_file(&source_dir, source_name)?;
            let mut output = destination_dir
                .open_with(
                    &name,
                    OpenOptions::new().read(true).write(true).create_new(true),
                )
                .map_err(fs_error)?;
            let checksum = stream_digest(readable, &mut output, size, |bytes| {
                (control.check)(Checkpoint::Copying {
                    bytes: copied + bytes,
                    total,
                })
            })?;
            output.sync_all().map_err(fs_error)?;
            tree.update([1]);
            tree.update(size.to_be_bytes());
            tree.update(checksum.as_bytes());
            checksums.insert(path.as_path(), checksum);
            copied += size;
        } else {
            destination_dir.create_dir(&name).map_err(fs_error)?;
            tree.update([0]);
            (control.check)(Checkpoint::Verifying)?;
        }
    }
    verify(staged, entries, &checksums, control)?;
    verify(source, entries, &checksums, control)?;
    sync_tree(staged, entries)?;
    Ok(format!("{:x}", tree.finalize()))
}

pub(crate) async fn execute(
    volumes: &Drives,
    actor: String,
    request: Migration,
    mut control: Control,
) -> Api<Outcome> {
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    let (origin, target, actor) = crate::migration::transfer_workspace(
        volumes,
        actor,
        &request,
        control.workspace.as_deref(),
    )
    .await?;
    let source_path = checked_path(&request.source.path, false)?;
    let destination_path = checked_path(&request.destination.path, false)?;
    let job_id = control
        .job
        .clone()
        .ok_or(ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let from = origin.clone();
    let destination_actor = actor.clone();
    origin
        .work(actor, true, move |source| {
            let destination = target.workspace(&destination_actor)?;
            let (source_dir, source_name) = parent(&source.files()?, &source_path)?;
            let (target_dir, target_name) = parent(&destination.files()?, &destination_path)?;
            let staging = destination.uploads()?;
            let temporary = format!("tree-{job_id}");
            clean_staging(&staging, &temporary)?;
            match target_dir.symlink_metadata(&target_name) {
                Ok(_) => return Err(ApiError(StatusCode::CONFLICT)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(fs_error(error)),
            }
            let root = source_dir
                .open_dir_nofollow(&source_name)
                .map_err(fs_error)?;
            let (entries, size) = manifest(&root, &mut control)?;
            ensure_quota(&destination, target.quota, size)?;
            staging.create_dir(&temporary).map_err(fs_error)?;
            let result = (|| {
                let staged = staging.open_dir_nofollow(&temporary).map_err(fs_error)?;
                let sha256 = stage_tree(&root, &staged, &entries, size, &mut control)?;
                from.root
                    .users()
                    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
                target
                    .root
                    .users()
                    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
                let source_recycle_id = match request.operation {
                    Operation::Copy => None,
                    Operation::Move => Some(job_id),
                };
                (control.check)(Checkpoint::Publishing {
                    bytes: size,
                    sha256: sha256.clone(),
                    source_recycle_id: source_recycle_id.clone(),
                })?;
                publish(&staging, OsStr::new(&temporary), &target_dir, &target_name)?;
                sync_directory(&target_dir)?;
                if let Some(id) = &source_recycle_id {
                    recycle_file(
                        &source,
                        &source_dir,
                        &source_name,
                        request.source.path,
                        Some(id.clone()),
                    )?;
                }
                Ok(Outcome {
                    bytes: size,
                    sha256,
                    source_recycle_id,
                })
            })();
            if result.is_err()
                && let Err(error) = clean_staging(&staging, &temporary)
            {
                tracing::warn!(status = %error.0, "Could not clean directory transfer staging");
            }
            result
        })
        .await
}

fn clean_staging(staging: &Dir, name: &str) -> Api<()> {
    match staging.remove_dir_all(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(fs_error(error)),
    }
}
