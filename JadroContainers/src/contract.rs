use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Create,
    Start,
    Stop,
    Restart,
    Pause,
    Resume,
    Remove,
    Inspect,
    Logs,
    Stats,
}

impl Operation {
    pub const ALL: [&'static str; 8] = [
        "create", "start", "stop", "restart", "remove", "inspect", "logs", "stats",
    ];

    pub fn supported(pause_resume: bool) -> impl Iterator<Item = &'static str> {
        Self::ALL.into_iter().chain(
            pause_resume
                .then_some([Self::Pause.name(), Self::Resume.name()])
                .into_iter()
                .flatten(),
        )
    }

    pub fn requires_pause_resume(self) -> bool {
        matches!(self, Self::Pause | Self::Resume)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Restart => "restart",
            Self::Remove => "remove",
            Self::Inspect => "inspect",
            Self::Logs => "logs",
            Self::Stats => "stats",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "create" => Some(Self::Create),
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "pause" => Some(Self::Pause),
            "resume" => Some(Self::Resume),
            "restart" => Some(Self::Restart),
            "remove" => Some(Self::Remove),
            "inspect" => Some(Self::Inspect),
            "logs" => Some(Self::Logs),
            "stats" => Some(Self::Stats),
            _ => None,
        }
    }
}

pub fn valid_template(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub fn decode(action: &str) -> Option<(Operation, &str)> {
    let (operation, template) = action.strip_prefix("docker:")?.split_once(':')?;
    if !valid_template(template) {
        return None;
    }
    Some((Operation::parse(operation)?, template))
}

/// A live call to one Agent. Every operation is typed; Core never forwards a raw Docker request.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Call {
    Engine,
    Containers,
    Container {
        id: String,
    },
    Images,
    Volumes,
    Networks,
    Projects,
    ContainerAction {
        id: String,
        action: String,
    },
    ContainerCreate {
        draft: Draft,
    },
    ContainerLogs {
        id: String,
        tail: u32,
    },
    ContainerConsole {
        id: String,
        rows: u16,
        cols: u16,
    },
    Events,
    ImagePull {
        reference: String,
    },
    ImageRemove {
        id: String,
    },
    VolumeRemove {
        name: String,
    },
    NetworkRemove {
        id: String,
    },
    Prune {
        images: bool,
        build_cache: bool,
        dry_run: bool,
    },
    ProjectCheck {
        name: String,
        compose: String,
    },
    ProjectAction {
        name: String,
        action: String,
        compose: Option<String>,
    },
    GameImage {
        java: u16,
    },
    /// Makes the game's volumes and network.
    GamePrepare {
        id: String,
        image: String,
    },
    GameCreate {
        game: GameSpec,
    },
    GameDelete {
        id: String,
        data: bool,
    },
    GameAction {
        id: String,
        action: String,
    },
    Games,
    /// With `follow`, carries on when the server starts again.
    GameLogs {
        id: String,
        tail: u32,
        follow: bool,
    },
    GameCommand {
        id: String,
        text: String,
    },
    /// Runs an official installer jar inside the game's folder.
    GameInstall {
        id: String,
        image: String,
        jar: String,
    },
    GameFiles {
        id: String,
        image: String,
        file: FileCall,
    },
    /// Installs or updates the machine's one copy of a Steam game's dedicated server.
    SteamInstall {
        game: String,
        image: String,
        /// Only if it isn't there yet.
        missing: bool,
    },
    SteamCreate {
        server: SteamSpec,
    },
    /// Runs playit.gg's agent with this key for exactly these servers. No servers stops it; no key
    /// also removes what it kept.
    Playit {
        secret: Option<String>,
        games: Vec<String>,
    },
    /// The base image ARK maps and their installer run on, with its digest.
    ArkImage,
    /// Installs or updates the machine's one copy of ARK: Survival Evolved with SteamCMD.
    ArkInstall {
        image: String,
    },
    /// Downloads Workshop mods into the machine's copy of the game, replacing older ones.
    ArkMods {
        image: String,
        mods: Vec<u64>,
    },
    /// A map's two configuration files.
    ArkConfig {
        id: String,
        image: String,
        file: ArkConfigFile,
    },
    ArkCreate {
        map: ArkSpec,
    },
    ArkAction {
        id: String,
        action: String,
    },
    ArkDelete {
        id: String,
        data: bool,
    },
    Arks,
    /// Work in a cluster's shared folder on this machine, so Core can copy transfers between machines.
    ArkClusterFiles {
        cluster: String,
        image: String,
        file: ArkFile,
    },
    /// A map's log from its start on, followed until the session closes, also over a restart.
    ArkLogs {
        id: String,
        tail: u32,
    },
    /// Sends a map's world as a compressed archive, or takes one and puts it in its place.
    ArkWorld {
        id: String,
        image: String,
        /// The checksum of an archive that follows; without it the world is sent.
        restore: Option<String>,
    },
    /// Listens on the ports of maps that are off, until the session closes. Sends a JSON line for
    /// what happens: `{"open":[ids]}`, `{"knock":id}` when someone joins, `{"closed":id}`.
    ArkDoors {
        doors: Vec<ArkDoor>,
    },
    /// One RCON command to a running map, over its port on the machine's loopback address.
    ArkRcon {
        id: String,
        password: String,
        command: String,
    },
}

/// A cluster folder's files. Paths are relative to it and checked on both sides.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum ArkFile {
    /// Size, whole-second modification time and path of every file, tab-separated, one per line.
    List,
    Read {
        path: String,
    },
    /// Receives the bytes, checks them, replaces the file in one step and keeps `mtime`.
    Write {
        path: String,
        sha512: String,
        mtime: i64,
    },
    Remove {
        path: String,
    },
}

/// A map that is off, and its answers to Steam's server queries.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ArkDoor {
    pub id: String,
    /// The map's first port, for the game; two further is the one for queries.
    pub port: u16,
    pub network: String,
    pub info: Vec<u8>,
    pub rules: Vec<u8>,
}

pub const MOST_MODS: usize = 100;

/// The files a map reads its rules from.
pub const ARK_CONFIGS: [&str; 2] = ["GameUserSettings.ini", "Game.ini"];

/// Work on a map's configuration. The game rewrites its files while it runs and when it stops,
/// so a wanted version is kept beside each one and put in its place when the map starts.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum ArkConfigFile {
    /// One line per file: name, locked (0/1), waiting for a start (0/1) and its text in base64.
    Read,
    /// Receives the wanted version.
    Write { name: String, sha512: String },
    /// A locked file is read-only for the game and put back at every start.
    Lock { name: String, locked: bool },
}

/// One ARK map. It uses four ports from `port`: game, raw socket and query over UDP on the
/// chosen network, and RCON over TCP on loopback only.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ArkSpec {
    pub id: String,
    pub image: String,
    /// The map's name in the game, such as `TheIsland`.
    pub map: String,
    /// The name in the server list.
    pub session: String,
    pub port: u16,
    pub network: String,
    pub memory_mb: u64,
    /// Maps with the same cluster key and cluster volume pass characters, creatures and items.
    pub cluster: String,
    pub max_players: u32,
    pub rcon_password: String,
    /// Steam IDs allowed to join; nobody else can.
    pub allowed: Vec<String>,
    /// Steam IDs that are admins in the game, without the admin password.
    #[serde(default)]
    pub admins: Vec<String>,
    /// Workshop mods in the order the game loads them.
    #[serde(default)]
    pub mods: Vec<u64>,
}

/// Work in a game's own folder. Paths are relative to it and checked on both sides.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum FileCall {
    /// Type, size, time and path of everything below `path`, NUL-separated.
    List {
        path: String,
        depth: u8,
    },
    Read {
        path: String,
    },
    /// Receives the bytes, checks them and replaces the file in one step.
    Write {
        path: String,
        sha512: String,
    },
    /// Receives a tar archive, checks it and then puts its files into the folder.
    Unpack {
        sha512: String,
    },
    Move {
        from: String,
        to: String,
    },
    Remove {
        paths: Vec<String>,
    },
    /// Sends these files and folders as a tar archive; those that aren't there are left out.
    Pack {
        paths: Vec<String>,
    },
    Size {
        path: String,
    },
    Sha512 {
        path: String,
    },
    Backup {
        name: String,
    },
    Restore {
        name: String,
    },
    BackupRemove {
        name: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GameSpec {
    pub id: String,
    /// From GameImage, with its digest.
    pub image: String,
    pub memory_mb: u64,
    pub port: u16,
    pub networks: Vec<String>,
    /// Arguments after `java -Xmx…`.
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub ports: Vec<DraftPort>,
    #[serde(default)]
    pub mounts: Vec<DraftMount>,
    #[serde(default)]
    pub env: Vec<DraftVariable>,
    #[serde(default)]
    pub networks: Vec<String>,
    #[serde(default = "unless_stopped")]
    pub restart_policy: String,
    pub memory_limit_bytes: Option<u64>,
    pub cpu_limit: Option<f64>,
    #[serde(default)]
    pub start: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DraftPort {
    pub host: Option<u16>,
    pub container: u16,
    pub protocol: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DraftMount {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub target: String,
    #[serde(default)]
    pub read_only: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DraftVariable {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}
fn unless_stopped() -> String {
    "unless-stopped".into()
}

/// A Docker object name.
pub fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}
pub fn valid_image_id(id: &str) -> bool {
    valid_name(id.strip_prefix("sha256:").unwrap_or(id))
}
/// `registry/name:tag@digest`, without anything a command line could mistake for an option.
pub fn valid_reference(reference: &str) -> bool {
    (1..=256).contains(&reference.len())
        && reference.as_bytes()[0].is_ascii_alphanumeric()
        && reference.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/' | b':' | b'@')
        })
}
/// A relative path that stays inside its folder. Empty means the folder itself.
pub fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && (path.is_empty()
            || path
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != ".." && part.len() <= 255))
}
/// The maps of ARK: Survival Evolved that come with the game.
pub const ARK_MAPS: [&str; 12] = [
    "TheIsland",
    "TheCenter",
    "ScorchedEarth_P",
    "Ragnarok",
    "Aberration_P",
    "Extinction",
    "Valguero_P",
    "Genesis",
    "CrystalIsles",
    "Gen2",
    "LostIsland",
    "Fjordur",
];

/// A 17-digit SteamID64.
pub fn valid_steam_id(id: &str) -> bool {
    id.len() == 17 && id.starts_with("7656119") && id.bytes().all(|b| b.is_ascii_digit())
}

/// A server of a game that comes from Steam. How it is played is in its folder, line by line in
/// `.jadro/arguments`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SteamSpec {
    pub id: String,
    /// Such as `valheim`; the Agent knows what belongs to it.
    pub game: String,
    /// From ArkImage, with its digest.
    pub image: String,
    pub memory_mb: u64,
    pub port: u16,
    pub network: String,
}

impl ArkSpec {
    /// The first thing that can't be accepted, as a sentence.
    pub fn problem(&self) -> Option<&'static str> {
        let plain = |text: &str, most: usize| {
            !text.is_empty()
                && text.len() <= most
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " _-".contains(c))
        };
        if !valid_game(&self.id) {
            return Some("The map's id is invalid");
        }
        if !ARK_MAPS.contains(&self.map.as_str()) {
            return Some("Choose one of ARK's maps");
        }
        if !plain(&self.session, 63) {
            return Some("The server name may use letters, digits, spaces, _ and -");
        }
        if !(1024..=65530).contains(&self.port) {
            return Some("The port must be between 1024 and 65530");
        }
        if !(4096..=32768).contains(&self.memory_mb) {
            return Some("An ARK map needs between 4 and 32 GB of memory");
        }
        if !(8..=64).contains(&self.cluster.len())
            || !self.cluster.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Some("The cluster key is invalid");
        }
        if !(1..=127).contains(&self.max_players) {
            return Some("Between 1 and 127 players can join a map");
        }
        if !(16..=64).contains(&self.rcon_password.len())
            || !self
                .rcon_password
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        {
            return Some("The RCON password is invalid");
        }
        if self.allowed.is_empty()
            || self.allowed.len() > 500
            || !self.allowed.iter().all(|id| valid_steam_id(id))
        {
            return Some("Allow at least one player by Steam ID");
        }
        if self.admins.len() > 500 || !self.admins.iter().all(|id| valid_steam_id(id)) {
            return Some("An admin's Steam ID is invalid");
        }
        if self.mods.len() > MOST_MODS || self.mods.contains(&0) {
            return Some("The list of mods is invalid");
        }
        None
    }
}

pub fn valid_game(id: &str) -> bool {
    (4..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

impl Draft {
    /// The first thing that can't be accepted, as a sentence.
    pub fn problem(&self) -> Option<&'static str> {
        if !valid_name(&self.name) || self.name.len() > 64 {
            return Some("Use letters, digits, dots and dashes for the name");
        }
        if self.name.starts_with("jadro-") {
            return Some("Names that start with jadro- are kept for Jadro");
        }
        if !valid_reference(&self.image) {
            return Some("Enter an image, such as nginx:1.27-alpine");
        }
        if self.ports.len() > 64 || self.mounts.len() > 32 || self.env.len() > 128 {
            return Some("That's more than a container may have here");
        }
        let mut used = std::collections::BTreeSet::new();
        for port in &self.ports {
            if port.container == 0 || !matches!(port.protocol.as_str(), "tcp" | "udp") {
                return Some("A port is invalid");
            }
            if let Some(host) = port.host {
                if host < 1024 {
                    return Some("Ports on the machine must be 1024 or higher");
                }
                if !used.insert((host, &port.protocol)) {
                    return Some("A port is used twice");
                }
            }
        }
        for mount in &self.mounts {
            let target = mount.target.strip_prefix('/').unwrap_or("");
            if target.is_empty() || !valid_path(target.trim_end_matches('/')) {
                return Some("Say where in the container each volume goes, such as /data");
            }
            match mount.kind.as_str() {
                "volume" if !valid_name(&mount.name) => return Some("Name each volume"),
                "volume" if mount.name.starts_with("jadro-") => {
                    return Some("This volume belongs to Jadro");
                }
                "volume" => {}
                // The Agent compares these with the folders its host allows.
                "bind" if mount.name.starts_with('/') && valid_path(&mount.name[1..]) => {}
                _ => return Some("Only volumes and allowed folders can be attached"),
            }
        }
        for variable in &self.env {
            let name = variable.name.as_bytes();
            if name.is_empty()
                || name[0].is_ascii_digit()
                || !name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
                || variable.value.contains('\0')
            {
                return Some("Variable names use letters, digits and underscores");
            }
        }
        if self.networks.iter().any(|n| !valid_name(n) || n == "host") {
            return Some("The host's own network can't be used");
        }
        if !matches!(
            self.restart_policy.as_str(),
            "no" | "always" | "unless-stopped" | "on-failure"
        ) {
            return Some("The restart policy is unknown");
        }
        if self.memory_limit_bytes.is_some_and(|m| m < 16 << 20) {
            return Some("Allow at least 16 MB of memory");
        }
        if self.cpu_limit.is_some_and(|c| !(0.05..=256.0).contains(&c)) {
            return Some("The CPU limit is invalid");
        }
        None
    }
}

/// Compose features that read the Agent's own files or run a build, refused before Compose sees
/// the file. Looking for the keys everywhere also covers anchors and merged blocks.
pub fn compose_problem(name: &str, text: &str) -> Option<String> {
    let project = !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !project || name.starts_with("jadro-") {
        return Some("Use lowercase letters, digits and dashes for the project's name".into());
    }
    if text.len() > 256 * 1024 {
        return Some("The file is too large".into());
    }
    let file: serde_yaml_ng::Value = match serde_yaml_ng::from_str(text) {
        Ok(file) => file,
        Err(error) => return Some(format!("The file isn't valid: {error}")),
    };
    fn find(value: &serde_yaml_ng::Value, depth: u8) -> Option<String> {
        use serde_yaml_ng::Value::*;
        if depth > 32 {
            return Some("The file is nested too deeply".into());
        }
        match value {
            Mapping(map) => map.iter().find_map(|(key, value)| {
                let key = key.as_str().unwrap_or_default();
                if matches!(
                    key,
                    "include"
                        | "extends"
                        | "env_file"
                        | "label_file"
                        | "build"
                        | "develop"
                        | "file"
                        | "provider"
                        | "credential_spec"
                ) {
                    return Some(format!("“{key}” isn't supported here"));
                }
                find(value, depth + 1)
            }),
            Sequence(items) => items.iter().find_map(|value| find(value, depth + 1)),
            Tagged(_) => Some("Tags such as !reset aren't supported here".into()),
            _ => None,
        }
    }
    find(&file, 0)
}

/// Refuses what would reach the host and publishes ports only where the host allows.
pub fn secure_project(
    project: &mut serde_json::Value,
    publish: &str,
    folder_allowed: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    use serde_json::{Value, json};
    let services = project["services"]
        .as_object_mut()
        .filter(|services| !services.is_empty())
        .ok_or("The file has no services")?;
    if services.len() > 32 {
        return Err("A project can have at most 32 services".into());
    }
    for (name, service) in services {
        let set = |key: &str| {
            !matches!(&service[key], Value::Null | Value::Bool(false))
                && service[key].as_array().is_none_or(|list| !list.is_empty())
        };
        for key in [
            "privileged",
            "devices",
            "device_cgroup_rules",
            "cgroup_parent",
            "cgroup",
            "gpus",
            "userns_mode",
            "runtime",
            "volumes_from",
            "post_start",
            "pre_stop",
            "use_api_socket",
            "security_opt",
            "sysctls",
            "cap_add",
        ] {
            if set(key) {
                return Err(format!("“{key}” in {name} isn't allowed"));
            }
        }
        if !service["deploy"]["resources"]["reservations"]["devices"].is_null() {
            return Err(format!("Devices in {name} aren't allowed"));
        }
        // Both tell Jadro's own containers apart.
        let labels = service["labels"].as_object();
        let named = service["container_name"].as_str().unwrap_or_default();
        if named.starts_with("jadro-")
            || labels.is_some_and(|l| l.keys().any(|k| k.starts_with("org.jadro.")))
        {
            return Err(format!(
                "Names and labels in {name} that belong to Jadro aren't allowed"
            ));
        }
        for key in ["network_mode", "pid", "ipc", "uts"] {
            let value = service[key].as_str().unwrap_or_default();
            if !matches!(value, "" | "none" | "bridge" | "private" | "shareable")
                && !value.starts_with("service:")
            {
                return Err(format!("“{key}: {value}” in {name} isn't allowed"));
            }
        }
        for volume in service["volumes"].as_array().into_iter().flatten() {
            let source = volume["source"].as_str().unwrap_or_default();
            match volume["type"].as_str() {
                Some("volume") if source.starts_with("jadro-") => {
                    return Err(format!("The volume {source} belongs to Jadro"));
                }
                Some("volume" | "tmpfs") => {}
                Some("bind") if folder_allowed(source) => {}
                _ => {
                    return Err(format!(
                        "{source} in {name} isn't one of the folders this machine allows"
                    ));
                }
            }
        }
        let ports = service.get_mut("ports").and_then(|p| p.as_array_mut());
        for port in ports.into_iter().flatten() {
            port["host_ip"] = json!(publish);
        }
        service["security_opt"] = json!(["no-new-privileges:true"]);
    }
    // A named volume with options could mount any path; an external one could be someone else's.
    for (kind, label) in [("volumes", "volume"), ("networks", "network")] {
        for (key, item) in project[kind].as_object().into_iter().flatten() {
            let name = item["name"].as_str().unwrap_or(key);
            let driver = item["driver"].as_str().unwrap_or("local");
            let options = item["driver_opts"]
                .as_object()
                .is_some_and(|o| !o.is_empty());
            if options
                || name.starts_with("jadro-")
                || name == "host"
                || !matches!(driver, "local" | "bridge")
            {
                return Err(format!("The {label} {key} isn't allowed"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_files_cannot_read_or_reach_the_host() {
        let ok = "services:\n  web:\n    image: nginx\n";
        assert_eq!(compose_problem("web", ok), None);
        for bad in [
            "include: [/etc/passwd]\n",
            "services: {a: {env_file: /etc/shadow}}",
            "x: &a {extends: {service: b}}\nservices: {a: {<<: *a}}",
            "secrets: {a: {file: /etc/shadow}}",
            "services: {a: {build: .}}",
            "services: [",
        ] {
            assert!(compose_problem("web", bad).is_some(), "{bad}");
        }
        assert!(compose_problem("jadro-game-a", ok).is_some());
        assert!(compose_problem("../x", ok).is_some());

        let secure = |service: serde_json::Value| {
            let mut project = serde_json::json!({"services":{"a":service}});
            secure_project(&mut project, "127.0.0.1", &|p| p == "/srv/ok").map(|()| project)
        };
        for bad in [
            serde_json::json!({"privileged":true}),
            serde_json::json!({"network_mode":"host"}),
            serde_json::json!({"pid":"host"}),
            serde_json::json!({"container_name":"jadro-game-a"}),
            serde_json::json!({"labels":{"org.jadro.game":"a"}}),
            serde_json::json!({"deploy":{"resources":{"reservations":{"devices":[{}]}}}}),
            serde_json::json!({"cap_add":["SYS_ADMIN"]}),
            serde_json::json!({"security_opt":["seccomp:unconfined"]}),
            serde_json::json!({"volumes":[{"type":"bind","source":"/var/run/docker.sock"}]}),
            serde_json::json!({"volumes":[{"type":"volume","source":"jadro-game-a-data"}]}),
        ] {
            assert!(secure(bad.clone()).is_err(), "{bad}");
        }
        let project = secure(serde_json::json!({"privileged":false,"cap_add":[],
            "volumes":[{"type":"bind","source":"/srv/ok"}],
            "ports":[{"target":80,"published":"8080","host_ip":"0.0.0.0"}]}))
        .unwrap();
        assert_eq!(project["services"]["a"]["ports"][0]["host_ip"], "127.0.0.1");
        let plain = secure(serde_json::json!({"image":"x"})).unwrap();
        assert!(plain["services"]["a"].get("ports").is_none());
        let mut volume = serde_json::json!({"services":{"a":{}},
            "volumes":{"d":{"driver_opts":{"device":"/","o":"bind","type":"none"}}}});
        assert!(secure_project(&mut volume, "127.0.0.1", &|_| true).is_err());
    }

    fn draft() -> Draft {
        serde_json::from_value(serde_json::json!({"name":"web","image":"nginx:1.27",
            "memory_limit_bytes":null,"cpu_limit":null}))
        .unwrap()
    }

    #[test]
    fn paths_and_names_cannot_leave_their_place() {
        for bad in ["..", "a/../b", "/etc", "a//b", "a\\b", "a\nb", "./a", "a/"] {
            assert!(!valid_path(bad), "{bad:?}");
        }
        assert!(valid_path("") && valid_path("config/a b.toml") && valid_path("-rf"));
        assert!(!valid_name("-x") && !valid_name("a/b") && !valid_name("a b") && !valid_name(""));
        assert!(!valid_reference("--privileged") && valid_reference("ghcr.io/a/b:1@sha256:00"));
        assert!(!valid_game("../x") && valid_game("a1b2c3d4"));
    }

    #[test]
    fn drafts_refuse_what_would_reach_the_host() {
        assert_eq!(draft().problem(), None);
        let refused = |change: &dyn Fn(&mut Draft)| {
            let mut value = draft();
            change(&mut value);
            assert!(value.problem().is_some());
        };
        refused(&|d| d.name = "jadro-game-x".into());
        refused(&|d| d.networks = vec!["host".into()]);
        refused(&|d| {
            d.ports = vec![DraftPort {
                host: Some(80),
                container: 80,
                protocol: "tcp".into(),
            }]
        });
        refused(&|d| {
            d.mounts = vec![DraftMount {
                kind: "volume".into(),
                name: "jadro-game-x-data".into(),
                target: "/data".into(),
                read_only: false,
            }]
        });
        refused(&|d| {
            d.mounts = vec![DraftMount {
                kind: "bind".into(),
                name: "/srv/../etc".into(),
                target: "/data".into(),
                read_only: false,
            }]
        });
        refused(&|d| d.image = "--privileged".into());
    }
}
