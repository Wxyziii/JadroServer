use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use cap_std::{ambient_authority, fs::Dir};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Drive, DriveAuth, DriveState,
    error::{Api, ApiError},
};

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Root {
    path: PathBuf,
    #[serde(default)]
    uuid: Option<String>,
}

impl Root {
    pub(crate) fn open(&self) -> Result<Dir> {
        let root = Dir::open_ambient_dir(&self.path, ambient_authority())?;
        if let Some(uuid) = &self.uuid {
            verify_mount(&root, &self.path, uuid)?;
        }
        Ok(root)
    }

    pub(crate) fn users(&self) -> Result<Dir> {
        use cap_fs_ext::DirExt;
        let root = self.open()?;
        if self.uuid.is_none() {
            root.create_dir_all("users")?;
        }
        let users = root.open_dir_nofollow("users")?;
        #[cfg(target_os = "linux")]
        if self.uuid.is_some() {
            ensure!(
                rustix::fs::fstat(&root)?.st_dev == rustix::fs::fstat(&users)?.st_dev,
                "Drive workspace is mounted on the wrong filesystem"
            );
        }
        Ok(users)
    }
}

#[cfg(target_os = "linux")]
fn verify_mount(root: &Dir, path: &std::path::Path, uuid: &str) -> Result<()> {
    use std::{os::fd::AsRawFd, process::Command};

    #[derive(Deserialize)]
    struct Mounts {
        filesystems: Vec<Mount>,
    }

    #[derive(Deserialize)]
    struct Mount {
        id: u64,
        uuid: Option<String>,
        #[serde(rename = "maj:min")]
        device: String,
        #[serde(rename = "fs-options")]
        filesystem_options: String,
        #[serde(rename = "vfs-options")]
        mount_options: String,
    }

    let mounts_at = |host: bool| -> Result<Vec<Mount>> {
        let mut command = Command::new("/usr/bin/findmnt");
        if host {
            command.args(["--task", "1"]);
        }
        let result = command
            .args(["--json", "--mountpoint"])
            .arg(path)
            .args(["--output", "ID,UUID,MAJ:MIN,FS-OPTIONS,VFS-OPTIONS"])
            .output()?;
        ensure!(result.status.success(), "Drive mount missing");
        let mounts: Mounts = serde_json::from_slice(&result.stdout)?;
        Ok(mounts.filesystems)
    };

    // systemd can retain the service's bind mount after the host unmounts the disk.
    let [host]: [Mount; 1] = mounts_at(true)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("ambiguous Drive host mount"))?;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", root.as_raw_fd()))?;
    let id = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|value| value.trim().parse().ok());
    // Reattachment can leave a covered mount in the namespace. Only the open
    // directory's mount ID identifies the visible filesystem.
    let local = mounts_at(false)?
        .into_iter()
        .find(|mount| Some(mount.id) == id)
        .context("Drive directory is not on the verified mount")?;
    ensure!(
        host.uuid.as_deref() == Some(uuid)
            && host.mount_options.split(',').any(|option| option == "rw")
            && local.device == host.device
            && local.uuid.as_deref() == Some(uuid)
            && local
                .filesystem_options
                .split(',')
                .any(|option| option == "rw"),
        "Drive mount changed or is read-only"
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_mount(_: &Dir, _: &std::path::Path, _: &str) -> Result<()> {
    anyhow::bail!("verified Drive mounts require Linux")
}

#[cfg(target_os = "linux")]
fn capacity(root: &Dir) -> Option<(u64, u64)> {
    let stats = rustix::fs::fstatvfs(root).ok()?;
    Some((
        stats.f_blocks.checked_mul(stats.f_frsize)?,
        stats.f_bavail.checked_mul(stats.f_frsize)?,
    ))
}

#[cfg(not(target_os = "linux"))]
fn capacity(_: &Dir) -> Option<(u64, u64)> {
    None
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    #[serde(default)]
    shares_backup_device: bool,
    root: Root,
    operators: Option<std::collections::BTreeSet<String>>,
    quota_bytes: Option<u64>,
    trash_retention_days: Option<u16>,
}

impl Entry {
    fn allows(&self, actor: &str) -> bool {
        self.operators
            .as_ref()
            .is_none_or(|actors| actors.contains(actor))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    default: String,
    volumes: BTreeMap<String, Entry>,
    #[serde(default)]
    operator_defaults: BTreeMap<String, String>,
    #[serde(default)]
    shared_workspaces: BTreeMap<String, crate::shared::Share>,
    #[serde(default)]
    shared_groups: crate::shared::Groups,
}

/// Configured Drive volumes, each with an independent workspace and transfer stream.
#[derive(Clone)]
pub struct Drives {
    default: String,
    volumes: BTreeMap<String, (Entry, Drive)>,
    operator_defaults: BTreeMap<String, String>,
    shared: Arc<RwLock<Arc<SharedPolicy>>>,
    registry: Option<PathBuf>,
    pub(crate) managed: Option<sqlx::SqlitePool>,
    reload: Arc<tokio::sync::Mutex<()>>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct SharedPolicy {
    pub(crate) workspaces: BTreeMap<String, crate::shared::Share>,
    pub(crate) groups: crate::shared::Groups,
}

impl Drives {
    /// Load the on-disk volume configuration or the existing single-root configuration.
    pub fn configure(http: SocketAddr, grpc: SocketAddr) -> Result<Option<Self>> {
        let production = std::env::var_os("JADRO_DRIVE_MOUNT");
        let development = std::env::var_os("JADRO_DRIVE_DEV_ROOT");
        let registry = std::env::var_os("JADRO_DRIVE_VOLUMES_FILE");
        let registry_path = registry.clone().map(PathBuf::from);
        let configuration = match (production, development, registry) {
            (None, None, None) => return Ok(None),
            (Some(path), None, None) => Configuration::single(Root {
                path: path.into(),
                uuid: Some(std::env::var("JADRO_DRIVE_UUID").context("missing JADRO_DRIVE_UUID")?),
            }),
            (None, Some(path), None) => {
                ensure!(
                    http.ip().is_loopback() && grpc.ip().is_loopback(),
                    "development Drive requires loopback listeners"
                );
                Configuration::single(Root {
                    path: std::fs::canonicalize(path)?,
                    uuid: None,
                })
            }
            (None, None, Some(path)) => {
                let file = std::fs::read(path)?;
                ensure!(
                    file.len() <= 65536,
                    "Drive volume configuration is too large"
                );
                let configuration: Configuration = serde_json::from_slice(&file)?;
                ensure!(
                    configuration
                        .volumes
                        .values()
                        .all(|entry| entry.root.uuid.is_some()),
                    "configured Drive volumes require filesystem UUIDs"
                );
                configuration
            }
            _ => anyhow::bail!("configure one Drive storage mode"),
        };
        let mut drives = Self::from_configuration(configuration)?;
        drives.registry = registry_path;
        Ok(Some(drives))
    }

    fn from_configuration(configuration: Configuration) -> Result<Self> {
        let Configuration {
            default,
            volumes,
            operator_defaults,
            shared_workspaces,
            shared_groups,
        } = configuration;
        ensure!(
            volumes
                .get(&default)
                .is_some_and(|entry| entry.operators.is_none())
                && volumes.len() <= 32,
            "invalid Drive volume registry"
        );
        for (actor, volume) in &operator_defaults {
            ensure!(
                valid_actor(actor) && volumes.get(volume).is_some_and(|entry| entry.allows(actor)),
                "invalid Drive operator placement"
            );
        }
        ensure!(
            shared_workspaces.len() <= 128 && shared_groups.len() <= 128,
            "too many Drive shares or groups"
        );
        let valid_id =
            |id: &str| crate::paths::identifier(id).is_ok_and(|canonical| canonical == id);
        for (id, members) in &shared_groups {
            ensure!(
                valid_id(id) && members.iter().all(|member| valid_id(member)),
                "invalid Drive share group"
            );
        }
        for (id, share) in &shared_workspaces {
            ensure!(
                valid_id(id)
                    && valid_id(&share.owner)
                    && !share.name.trim().is_empty()
                    && share.name.len() <= 100
                    && share.quota_bytes > 0
                    && volumes
                        .get(&share.volume)
                        .is_some_and(|entry| entry.allows(&share.owner))
                    && share.users.keys().all(|user| valid_id(user))
                    && share
                        .groups
                        .keys()
                        .all(|group| shared_groups.contains_key(group)),
                "invalid shared Drive workspace"
            );
        }
        let mut paths = std::collections::BTreeSet::new();
        let mut uuids = std::collections::BTreeSet::new();
        let mut configured = BTreeMap::new();
        let writes = Arc::new(crate::storage::WorkspaceWrites::default());
        for (id, entry) in volumes {
            ensure!(
                !id.is_empty()
                    && id.len() <= 48
                    && id.bytes().all(|byte| byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'-')
                    && !entry.name.trim().is_empty()
                    && entry.name.len() <= 100
                    && entry.root.path.is_absolute()
                    && paths.insert(entry.root.path.clone()),
                "invalid or duplicate Drive volume"
            );
            if let Some(uuid) = &entry.root.uuid {
                ensure!(
                    cfg!(target_os = "linux")
                        && !uuid.trim().is_empty()
                        && uuids.insert(uuid.clone()),
                    "invalid or duplicate Drive filesystem UUID"
                );
            }
            ensure!(
                entry
                    .operators
                    .as_ref()
                    .is_none_or(|actors| actors.iter().all(|actor| valid_actor(actor))),
                "invalid Drive volume operator"
            );
            ensure!(
                entry
                    .trash_retention_days
                    .is_none_or(|days| cfg!(target_os = "linux") && (1..=3650).contains(&days)),
                "invalid Drive trash retention"
            );
            let drive = Drive::new(entry.root.clone(), writes.clone(), entry.quota_bytes)?;
            configured.insert(id, (entry, drive));
        }
        Ok(Self {
            default,
            volumes: configured,
            operator_defaults,
            shared: Arc::new(RwLock::new(Arc::new(SharedPolicy {
                workspaces: shared_workspaces,
                groups: shared_groups,
            }))),
            registry: None,
            managed: None,
            reload: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    /// Connect managed workspace access checks to the live identity database.
    pub fn with_managed_database(mut self, db: sqlx::SqlitePool) -> Self {
        self.managed = Some(db);
        self
    }

    pub(crate) async fn serialize_shared_policy(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.reload.clone().lock_owned().await
    }

    pub(crate) fn shared_policy(&self) -> Api<Arc<SharedPolicy>> {
        self.shared
            .read()
            .map(|policy| policy.clone())
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
    }

    /// Reload the existing shared ACLs from the trusted host registry and audit the request.
    pub async fn reload_shared_policy(
        &self,
        db: &sqlx::SqlitePool,
        actor: &str,
    ) -> Result<(), StatusCode> {
        self.reload_shared_policy_inner(db, actor)
            .await
            .map_err(|error| error.0)
    }

    #[cfg(target_os = "linux")]
    async fn reload_shared_policy_inner(&self, db: &sqlx::SqlitePool, actor: &str) -> Api<()> {
        use std::os::unix::fs::MetadataExt;
        use tokio::io::AsyncReadExt;
        let path = self
            .registry
            .as_ref()
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
        let _reload = self.reload.lock().await;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let metadata = file
            .metadata()
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        if !metadata.is_file() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
        let mut bytes = Vec::new();
        file.take(65537)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        if bytes.len() > 65536 {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
        }
        let config: Configuration = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY))?;
        if config.default != self.default
            || config.operator_defaults != self.operator_defaults
            || config.volumes.len() != self.volumes.len()
            || config
                .volumes
                .iter()
                .any(|(id, entry)| self.volumes.get(id).is_none_or(|(old, _)| old != entry))
        {
            return Err(ApiError(StatusCode::CONFLICT));
        }
        let old = self.shared_policy()?;
        for (id, share) in &config.shared_workspaces {
            let Some(previous) = old.workspaces.get(id) else {
                return Err(ApiError(StatusCode::CONFLICT));
            };
            if previous.volume != share.volume
                || previous.owner != share.owner
                || previous.quota_bytes != share.quota_bytes
                || previous.name != share.name
            {
                return Err(ApiError(StatusCode::CONFLICT));
            }
        }
        if old.workspaces.len() != config.shared_workspaces.len() {
            return Err(ApiError(StatusCode::CONFLICT));
        }
        let candidate = Self::from_configuration(config)
            .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY))?
            .shared_policy()?;
        if candidate == old {
            return Ok(());
        }
        let changed = candidate
            .workspaces
            .iter()
            .filter(|(id, next)| old.workspaces.get(*id) != Some(*next))
            .count();
        let mut conn = db
            .acquire()
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        jadro_database::audit(
            &mut conn,
            actor,
            "drive.shared.policy.updated",
            &format!(
                "workspaces_changed={changed};groups_changed={}",
                old.groups != candidate.groups
            ),
        )
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        *self
            .shared
            .write()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))? = candidate;
        Ok(())
    }

    /// Shared policy reload requires a Linux host-owned volume registry.
    #[cfg(not(target_os = "linux"))]
    async fn reload_shared_policy_inner(&self, _: &sqlx::SqlitePool, _: &str) -> Api<()> {
        let _ = &self.reload;
        Err(ApiError(StatusCode::NOT_IMPLEMENTED))
    }

    pub(crate) fn trash_policies(&self) -> impl Iterator<Item = (&str, u16)> {
        self.volumes.iter().filter_map(|(id, (entry, _))| {
            entry.trash_retention_days.map(|days| (id.as_str(), days))
        })
    }

    fn default_for(&self, actor: &str) -> &str {
        self.operator_defaults.get(actor).unwrap_or(&self.default)
    }

    pub(crate) fn select(&self, actor: &str, id: Option<&str>) -> Api<Drive> {
        let (entry, drive) = self
            .volumes
            .get(id.unwrap_or_else(|| self.default_for(actor)))
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
        if !entry.allows(actor) {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
        Ok(drive.clone())
    }
}

fn valid_actor(actor: &str) -> bool {
    !actor.contains('/') && crate::paths::checked_path(actor, false).is_ok()
}

impl Configuration {
    fn single(root: Root) -> Self {
        Self {
            default: "primary".into(),
            operator_defaults: BTreeMap::new(),
            shared_workspaces: BTreeMap::new(),
            shared_groups: BTreeMap::new(),
            volumes: BTreeMap::from([(
                "primary".into(),
                Entry {
                    name: "Primary storage".into(),
                    shares_backup_device: false,
                    operators: None,
                    quota_bytes: None,
                    trash_retention_days: None,
                    root,
                },
            )]),
        }
    }
}

pub(crate) async fn list<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let actor = state.operator(&headers).await?;
    let drives = state.drive.ok_or(ApiError(StatusCode::NOT_FOUND))?;
    tokio::task::spawn_blocking(move || {
        let mut available_bytes = 0u64;
        let items: Vec<_> = drives
            .volumes
            .iter()
            .filter(|(_, (entry, _))| entry.allows(&actor))
            .map(|(id, (entry, drive))| {
                let root = entry.root.users().ok();
                let space = root.as_ref().and_then(capacity);
                if let Some((_, available)) = space {
                    available_bytes = available_bytes.saturating_add(available);
                }
                json!({"id":id, "name":entry.name, "available":root.is_some(),
                   "capacity_bytes":space.map(|(total, _)| total),
                   "available_bytes":space.map(|(_, available)| available),
                   "quota_bytes":drive.quota,"trash_retention_days":entry.trash_retention_days,"shares_backup_device":entry.shares_backup_device})
            })
            .collect();
        Json(json!({"default":drives.default_for(&actor),"available_bytes":available_bytes,"items":items}))
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}
