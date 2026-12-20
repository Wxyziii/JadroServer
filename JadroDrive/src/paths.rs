use std::{
    ffi::OsStr,
    io::{Read, Write},
    path::{Path as FsPath, PathBuf},
};

use axum::http::StatusCode;
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, File, OpenOptions};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::error::{Api, ApiError, fs_error};

#[derive(Deserialize)]
pub(crate) struct Location {
    pub(crate) path: String,
}

pub(crate) fn checked_path(input: &str, allow_root: bool) -> Api<PathBuf> {
    if input.is_empty() && allow_root {
        return Ok(PathBuf::from("."));
    }
    if input.len() > 1024
        || input.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part.trim_start() != part
                || reserved_name(part)
                || part.chars().any(|ch| {
                    ch.is_control() || matches!(ch, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
                })
        })
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    Ok(input.split('/').collect())
}

fn reserved_name(part: &str) -> bool {
    let name = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
}

pub(crate) fn identifier(value: &str) -> Api<String> {
    Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST))
}

pub(crate) fn open_file(dir: &Dir, path: impl AsRef<FsPath>) -> Api<File> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(target_os = "linux")]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = dir.open_with(path, &options).map_err(fs_error)?;
    let metadata = file.metadata().map_err(fs_error)?;
    if !metadata.is_file() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
    }
    Ok(file)
}

pub(crate) fn open_directory(dir: &Dir, path: &FsPath) -> Api<Dir> {
    let mut current = dir.try_clone().map_err(fs_error)?;
    for part in path.components() {
        if let std::path::Component::Normal(name) = part {
            current = current.open_dir_nofollow(name).map_err(fs_error)?;
        }
    }
    Ok(current)
}

pub(crate) fn parent(dir: &Dir, path: &FsPath) -> Api<(Dir, std::ffi::OsString)> {
    let name = path.file_name().ok_or(ApiError(StatusCode::BAD_REQUEST))?;
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(FsPath::new("."));
    Ok((open_directory(dir, directory)?, name.to_os_string()))
}

pub(crate) fn read_json<T: DeserializeOwned>(dir: &Dir, path: &str) -> Api<T> {
    let file = open_file(dir, path)?;
    serde_json::from_reader(file.take(8192))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

pub(crate) fn create_json<T: Serialize>(dir: &Dir, path: &str, data: &T) -> Api<()> {
    let bytes =
        serde_json::to_vec(data).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut file = dir
        .open_with(path, OpenOptions::new().write(true).create_new(true))
        .map_err(fs_error)?;
    if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
        drop(file);
        // A partial JSON record would prevent later workspace accounting.
        if dir.remove_file(path).is_err() {
            tracing::warn!("Could not remove incomplete Drive metadata");
        }
        return Err(fs_error(error));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn publish(source: &Dir, old: &OsStr, destination: &Dir, new: &OsStr) -> Api<()> {
    rustix::fs::renameat_with(
        source,
        old,
        destination,
        new,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|error| fs_error(error.into()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn publish(source: &Dir, old: &OsStr, destination: &Dir, new: &OsStr) -> Api<()> {
    source.hard_link(old, destination, new).map_err(fs_error)?;
    source.remove_file(old).map_err(fs_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_that_change_namespace() {
        for value in [
            "../secret",
            "/secret",
            "a//b",
            "a\\..\\b",
            "C:secret",
            "a/.. ",
            "a/./b",
        ] {
            assert!(checked_path(value, false).is_err(), "{value}");
        }
        assert_eq!(
            checked_path("user data/report.txt", false).ok(),
            Some(PathBuf::from_iter(["user data", "report.txt"]))
        );
    }
}
