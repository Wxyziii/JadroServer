use std::{path::PathBuf, process::Stdio, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct Settings {
    mount: PathBuf,
    uuid: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Unconfigured,
    Unavailable,
    WrongFilesystem,
    ReadOnly,
    Available,
}

#[derive(Serialize)]
struct Destination {
    state: Availability,
    capacity_bytes: Option<u64>,
    available_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct Mounts {
    filesystems: Vec<Mount>,
}

#[derive(Deserialize)]
struct Mount {
    uuid: Option<String>,
    #[serde(rename = "maj:min")]
    device: String,
    #[serde(rename = "vfs-options")]
    options: String,
    size: Option<u64>,
    avail: Option<u64>,
}

/// Expose live mount state independently of the last recorded backup run.
pub fn destination_routes<S: Clone + Send + Sync + 'static>(identity: Identity) -> Router<S> {
    let settings = std::env::var_os("JADRO_BACKUP_STATUS_MOUNT")
        .zip(std::env::var("JADRO_BACKUP_STATUS_UUID").ok())
        .map(|(mount, uuid)| Settings {
            mount: mount.into(),
            uuid,
        })
        .filter(|settings| {
            cfg!(target_os = "linux") && settings.mount.is_absolute() && !settings.uuid.is_empty()
        });
    Router::new()
        .route("/v1/backups/destination", get(destination))
        .with_state((identity, settings))
}

async fn query(settings: &Settings, host: bool) -> Api<Vec<Mount>> {
    let unavailable = || ApiError(StatusCode::SERVICE_UNAVAILABLE);
    let mut command = tokio::process::Command::new("/usr/bin/findmnt");
    if host {
        command.args(["--task", "1"]);
    }
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        command
            .args(["--bytes", "--json", "--mountpoint"])
            .arg(&settings.mount)
            .args(["--output", "UUID,MAJ:MIN,VFS-OPTIONS,SIZE,AVAIL"])
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    if !output.status.success() {
        return Err(unavailable());
    }
    let mounts: Mounts = serde_json::from_slice(&output.stdout).map_err(|_| unavailable())?;
    Ok(mounts.filesystems)
}

fn assess(uuid: &str, host: &[Mount], local: &[Mount]) -> Destination {
    let mut result = Destination {
        state: Availability::Unavailable,
        capacity_bytes: None,
        available_bytes: None,
    };
    let [host] = host else { return result };
    if host.uuid.as_deref() != Some(uuid) {
        result.state = Availability::WrongFilesystem;
        return result;
    }
    result.state = if host.options.split(',').any(|option| option == "rw") {
        Availability::Available
    } else {
        Availability::ReadOnly
    };
    if let [local] = local
        && local.device == host.device
        && local.uuid == host.uuid
        && let (Some(size), Some(avail)) = (local.size, local.avail)
        && size > 0
        && avail <= size
    {
        result.capacity_bytes = Some(size);
        result.available_bytes = Some(avail);
    }
    result
}

async fn destination(
    State((identity, settings)): State<(Identity, Option<Settings>)>,
    headers: HeaderMap,
) -> Api<Json<Destination>> {
    identity.admin(&headers).await?;
    let Some(settings) = settings else {
        return Ok(Json(Destination {
            state: Availability::Unconfigured,
            capacity_bytes: None,
            available_bytes: None,
        }));
    };
    let host = query(&settings, true).await?;
    let local = query(&settings, false).await?;
    Ok(Json(assess(&settings.uuid, &host, &local)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(uuid: &str, device: &str, options: &str) -> Mount {
        Mount {
            uuid: Some(uuid.into()),
            device: device.into(),
            options: options.into(),
            size: Some(1000),
            avail: Some(400),
        }
    }

    #[test]
    fn reports_only_capacity_from_the_verified_filesystem() {
        let local = [mount("backup", "8:1", "ro")];
        assert_eq!(
            assess("backup", &[], &local).state,
            Availability::Unavailable
        );
        assert_eq!(
            assess("backup", &[mount("other", "8:1", "rw")], &local).state,
            Availability::WrongFilesystem
        );
        let same = assess("backup", &[mount("backup", "8:1", "ro")], &local);
        assert_eq!(same.state, Availability::ReadOnly);
        assert_eq!(same.available_bytes, Some(400));
        let remounted = assess("backup", &[mount("backup", "8:2", "rw")], &local);
        assert_eq!(remounted.state, Availability::Available);
        assert_eq!(remounted.available_bytes, None);
    }
}
