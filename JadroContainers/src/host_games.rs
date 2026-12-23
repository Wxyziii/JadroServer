//! Game servers on the host: one container, one world volume and one backup volume each.
//!
//! Files are only ever touched inside a container that sees nothing but that game's volume, so a
//! link or a hostile name in a mod can't lead to the host.

use crate::{
    contract::{Call, FileCall, GameSpec, valid_game, valid_name, valid_path},
    engine::{Engine, Lines, encode, finish, no_cli},
    host::{Follow, Inner, follow, seconds},
};
use http_body_util::BodyExt;
use hyper::Method;
use jadro_link::{Fault, Reply, Session};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::IpAddr, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const USER: &str = "65532:65532";
/// Java releases the official image exists for and Minecraft asks for.
const JAVA: [u16; 5] = [8, 11, 17, 21, 25];
/// Passes commands to the server through a pipe, and turns Docker's stop into the game's own.
const ENTRY: &str = r#"
set -eu
mkdir -p /data/.jadro/tmp /tmp/jadro
rm -rf /data/.jadro/tmp/*
mkfifo -m 600 /tmp/jadro/console
exec 3<>/tmp/jadro/console
pid=
stop() { [ -n "$pid" ] || exit 0; printf 'stop\n' >&3; }
trap stop TERM INT
cd /data
"$@" <&3 3>&- &
pid=$!
while :; do
    code=0
    wait "$pid" || code=$?
    kill -0 "$pid" 2>/dev/null || exit "$code"
done
"#;

#[derive(Clone)]
pub struct Games {
    memory_mb: u64,
    networks: BTreeMap<String, IpAddr>,
    /// Ports held for ARK maps that are off.
    pub(crate) doors: crate::host_doors::Doors,
    /// Who plays on servers that say so only in their log.
    pub(crate) players: std::sync::Arc<crate::host_steam::Watched>,
}

impl Games {
    pub fn configure() -> anyhow::Result<Option<Self>> {
        let Ok(memory) = std::env::var("JADRO_GAMES_MEMORY_MB") else {
            return Ok(None);
        };
        let mut networks = BTreeMap::new();
        for entry in std::env::var("JADRO_GAMES_NETWORKS")
            .unwrap_or_default()
            .split(',')
            .filter(|entry| !entry.is_empty())
        {
            let (name, address) = entry
                .split_once('=')
                .filter(|(name, _)| matches!(*name, "lan" | "tailnet"))
                .ok_or_else(|| {
                    anyhow::anyhow!("JADRO_GAMES_NETWORKS takes lan=ADDRESS,tailnet=ADDRESS")
                })?;
            let address: IpAddr = address.parse()?;
            anyhow::ensure!(private(address), "{name} must be a private address");
            networks.insert(name.to_owned(), address);
        }
        let memory_mb = memory.parse()?;
        anyhow::ensure!(memory_mb >= 1024, "games need at least 1024 MB");
        Ok(Some(Self {
            memory_mb,
            networks,
            doors: Default::default(),
            players: Default::default(),
        }))
    }

    pub(crate) fn address(&self, network: &str) -> Option<IpAddr> {
        self.networks.get(network).copied()
    }

    /// Minecraft servers and ARK maps share the machine's memory for games.
    async fn check_memory(&self, engine: &Engine, bytes: u64, besides: &str) -> Reply<()> {
        // Only running servers hold memory; every start checks there is room.
        let mut all = rows(engine).await?;
        all.extend(crate::host_ark::rows(engine).await?);
        let others: u64 = all
            .iter()
            .filter(|row| row["State"]["Running"] == true)
            .filter(|row| row["Name"].as_str().map(|n| n.trim_start_matches('/')) != Some(besides))
            .filter_map(|row| row["HostConfig"]["Memory"].as_u64())
            .sum();
        if others + bytes > self.memory_mb << 20 {
            return Err(Fault::conflict(
                "The machine doesn't have that much memory left for games",
            ));
        }
        Ok(())
    }

    /// Whether it can ever run here. Making a server or map takes no memory, only starting it does.
    pub(crate) fn check_size(&self, memory_mb: u64) -> Reply<()> {
        if memory_mb > self.memory_mb {
            return Err(Fault::invalid(format!(
                "This machine gives games {} GB of memory in all",
                self.memory_mb / 1024
            )));
        }
        Ok(())
    }

    /// Before a start: the container's own limit must fit next to what already runs.
    pub(crate) async fn room_to_start(&self, engine: &Engine, name: &str) -> Reply<()> {
        let details = engine.get(&format!("/containers/{name}/json")).await?;
        if details["State"]["Running"] == true {
            return Ok(());
        }
        let bytes = details["HostConfig"]["Memory"].as_u64().unwrap_or(0);
        self.check_memory(engine, bytes, name).await
    }

    pub fn offer(&self) -> Value {
        json!({"memory_mb":self.memory_mb,"networks":self.networks,"steam":crate::host_steam::games()})
    }

    pub(crate) async fn perform(
        &self,
        host: &Inner,
        call: Call,
        session: &mut Session,
    ) -> Reply<()> {
        let engine = &host.engine;
        if matches!(
            call,
            Call::ArkImage
                | Call::ArkInstall { .. }
                | Call::ArkMods { .. }
                | Call::ArkConfig { .. }
                | Call::ArkCreate { .. }
                | Call::ArkAction { .. }
                | Call::ArkDelete { .. }
                | Call::Arks
                | Call::ArkLogs { .. }
                | Call::ArkDoors { .. }
                | Call::ArkWorld { .. }
                | Call::ArkRcon { .. }
                | Call::ArkClusterFiles { .. }
        ) {
            return crate::host_ark::perform(self, host, call, session).await;
        }
        let id = match &call {
            Call::GameCreate { game } => Some(&game.id),
            Call::SteamCreate { server } => Some(&server.id),
            Call::GameDelete { id, .. }
            | Call::GamePrepare { id, .. }
            | Call::GameAction { id, .. }
            | Call::GameLogs { id, .. }
            | Call::GameCommand { id, .. }
            | Call::GameInstall { id, .. }
            | Call::GameFiles { id, .. } => Some(id),
            _ => None,
        };
        if id.is_some_and(|id| !valid_game(id)) {
            return Err(Fault::missing());
        }
        let value = match call {
            Call::GameImage { java } => image(engine, java).await?,
            Call::GamePrepare { id, image } => prepare(engine, &id, &image).await?,
            Call::GameCreate { game } => self.create(engine, &game).await?,
            Call::GameDelete { id, data } => delete(engine, &id, data).await?,
            Call::GameAction { id, action } => {
                if action == "start" {
                    self.room_to_start(engine, &container(&id)).await?;
                }
                act(engine, &id, &action).await?
            }
            Call::Games => self.list(host).await?,
            Call::GameLogs {
                id,
                tail,
                follow: live,
            } => {
                if live {
                    return console(
                        engine,
                        &container(&id),
                        ("org.jadro.game", &id),
                        tail,
                        session,
                    )
                    .await;
                }
                let options = Follow {
                    tail,
                    levels: true,
                    ..Default::default()
                };
                return follow(engine, &container(&id), options, session)
                    .await
                    .map(drop);
            }
            Call::GameCommand { id, text } => command(engine, &id, &text).await?,
            Call::GameInstall { id, image, jar } => install(engine, &id, &image, &jar).await?,
            Call::GameFiles { id, image, file } => {
                return files(engine, &id, &image, file, session).await;
            }
            Call::SteamInstall {
                game,
                image,
                missing,
            } => crate::host_steam::install(engine, &game, &image, missing).await?,
            Call::SteamCreate { server } => {
                crate::host_steam::create(self, engine, &server).await?
            }
            Call::Playit { secret, games } => {
                crate::host_playit::run(engine, secret.as_deref(), &games).await?
            }
            _ => return Err(Fault::internal()),
        };
        session.send(value.to_string().as_bytes()).await
    }

    async fn create(&self, engine: &Engine, game: &GameSpec) -> Reply<Value> {
        if !official(&game.image)
            || !(512..=self.memory_mb).contains(&game.memory_mb)
            || game.port < 1024
            || game.arguments.is_empty()
            || game.arguments.len() > 64
            || game
                .arguments
                .iter()
                .any(|a| a.len() > 1024 || a.contains('\0'))
        {
            return Err(Fault::invalid("The game server's settings are invalid"));
        }
        let name = container(&game.id);
        if let Some(old) = find(engine, &game.id).await? {
            if old["State"]["Running"] == true {
                return Err(Fault::conflict("Stop the server first"));
            }
            engine.delete(&format!("/containers/{name}")).await?;
        }
        self.check_size(game.memory_mb)?;
        let labels = json!({"org.jadro.game": game.id});
        // Rootless Docker forwards every published address to the same address inside its own
        // namespace, so one port can be published on one address only.
        if game.networks.len() != 1 {
            return Err(Fault::invalid(ONE_NETWORK));
        }
        let addresses: Vec<String> = game
            .networks
            .iter()
            .map(|network| {
                self.networks
                    .get(network)
                    .map(ToString::to_string)
                    .ok_or_else(|| {
                        Fault::invalid(format!("This machine offers no “{network}” network"))
                    })
            })
            .collect::<Reply<_>>()?;
        let bindings: Vec<_> = addresses
            .iter()
            .map(|ip| json!({"HostIp":ip,"HostPort":game.port.to_string()}))
            .collect();
        let memory = game.memory_mb << 20;
        // Java needs room beside its heap, or the container is killed under load.
        let heap = game.memory_mb - (game.memory_mb / 4).min(2048);
        let mut arguments = vec![
            "jadro".to_owned(),
            "java".to_owned(),
            format!("-Xms{}M", heap.min(1024)),
            format!("-Xmx{heap}M"),
            "-Djava.io.tmpdir=/data/.jadro/tmp".to_owned(),
        ];
        arguments.extend(game.arguments.iter().cloned());
        let body = json!({
            "Image": game.image, "User": USER, "WorkingDir": "/data", "Labels": labels,
            "Entrypoint": ["/bin/sh", "-c", ENTRY], "Cmd": arguments,
            "Env": ["HOME=/data"], "StopTimeout": 90,
            "ExposedPorts": {"25565/tcp": {}},
            "HostConfig": {
                "PortBindings": {"25565/tcp": bindings}, "NetworkMode": name,
                "Mounts": [{"Type":"volume","Source":format!("{name}-data"),"Target":"/data"}],
                "ReadonlyRootfs": true, "Tmpfs": {"/tmp":"rw,noexec,nosuid,size=16m"},
                "CapDrop": ["ALL"], "SecurityOpt": ["no-new-privileges"],
                "Memory": memory, "MemorySwap": memory, "PidsLimit": 1024,
                "RestartPolicy": {"Name":"unless-stopped"},
                "LogConfig": {"Type":"json-file","Config":{"max-size":"10m","max-file":"3"}},
            },
        });
        let made = engine
            .post(&format!("/containers/create?name={name}"), Some(&body))
            .await?;
        Ok(json!({"id": made["Id"]}))
    }

    async fn list(&self, host: &Inner) -> Reply<Value> {
        // Every server is measured at once (stats and a status ping of up to 2 s each), so the
        // list takes as long as the slowest server rather than the sum of all of them.
        let (rows, ran_out) = tokio::join!(rows(&host.engine), ran_out(&host.engine));
        let (rows, ran_out) = (rows?, &ran_out);
        let items = futures_util::future::join_all(rows.iter().map(|row| async move {
            let state = &row["State"];
            let running = state["Status"] == "running";
            let id = row["Id"].as_str().unwrap_or_default();
            let binding = &row["HostConfig"]["PortBindings"]["25565/tcp"][0];
            let port = binding["HostPort"].as_str().and_then(|p| p.parse().ok());
            let address = binding["HostIp"]
                .as_str()
                .and_then(|ip| ip.parse::<IpAddr>().ok());
            let usage = async {
                if running {
                    host.usage(id).await
                } else {
                    (None, None, [None; 2])
                }
            };
            let status = async {
                if running && let Some(game) = row["Config"]["Labels"]["org.jadro.steam"].as_str() {
                    return self.players.look(&host.engine, game, row).await;
                }
                match (address, port) {
                    (Some(address), Some(port)) if running => ping(address, port).await,
                    _ => None,
                }
            };
            let ((cpu, memory, _), status) = tokio::join!(usage, status);
            json!({
                "id": row["Config"]["Labels"]["org.jadro.game"], "container_id": id,
                "state": state["Status"], "exit_code": state["ExitCode"],
                "out_of_memory": state["OOMKilled"], "restart_count": row["RestartCount"],
                "ran_out_at": ran_out.get(id), "steam": row["Config"]["Labels"]["org.jadro.steam"],
                "started_at": seconds(&state["StartedAt"]), "cpu_percent": cpu,
                "memory_bytes": memory, "memory_limit_bytes": row["HostConfig"]["Memory"],
                "status": status,
            })
        }))
        .await;
        Ok(json!(items))
    }
}

/// Addresses that only a home or a tailnet can reach.
fn private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(a) => {
            a.is_private()
                || a.is_loopback()
                || (a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64)
        }
        IpAddr::V6(a) => a.is_loopback() || a.segments()[0] & 0xfe00 == 0xfc00,
    }
}

pub(crate) fn container(id: &str) -> String {
    format!("jadro-game-{id}")
}

/// An image whose tools may work on a server's folder.
fn known(image: &str) -> bool {
    official(image) || crate::host_ark::official(image)
}

fn official(image: &str) -> bool {
    image
        .strip_prefix("eclipse-temurin@sha256:")
        .is_some_and(jadro_common::valid_token)
}

pub(crate) async fn rows(engine: &Engine) -> Reply<Vec<Value>> {
    let filters = crate::engine::encode(r#"{"label":["org.jadro.game"]}"#);
    let list = engine
        .get(&format!("/containers/json?all=1&filters={filters}"))
        .await?;
    // Side by side: one inspection per container, not one after another.
    let details = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["Id"].as_str())
        .map(|id| async move { engine.get(&format!("/containers/{id}/json")).await.ok() });
    Ok(futures_util::future::join_all(details)
        .await
        .into_iter()
        .flatten()
        .collect())
}

pub const ONE_NETWORK: &str =
    "A game server listens on one network. Choose your home network or Tailscale";

/// The game's container, only if it really is that.
pub(crate) async fn find(engine: &Engine, id: &str) -> Reply<Option<Value>> {
    match engine
        .get(&format!("/containers/{}/json", container(id)))
        .await
    {
        Ok(details) if details["Config"]["Labels"]["org.jadro.game"] == json!(id) => {
            Ok(Some(details))
        }
        Ok(_) => Err(Fault::conflict("This container belongs to something else")),
        Err(fault) if fault.status == 404 => Ok(None),
        Err(fault) => Err(fault),
    }
}

async fn image(engine: &Engine, java: u16) -> Reply<Value> {
    if !JAVA.contains(&java) {
        return Err(Fault::invalid(format!("Java {java} isn't available")));
    }
    let tag = format!("eclipse-temurin:{java}-jre");
    let path = format!("/images/{tag}/json");
    let details = match engine.get(&path).await {
        Err(fault) if fault.status == 404 => {
            engine.pull(&tag, None).await?;
            engine.get(&path).await?
        }
        other => other?,
    };
    let image = details["RepoDigests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|digest| official(digest))
        .ok_or_else(|| Fault::new(502, "The Java image has no digest"))?;
    Ok(json!({"image": image}))
}

async fn act(engine: &Engine, id: &str, action: &str) -> Reply<Value> {
    let name = container(id);
    let details = find(engine, id)
        .await?
        .ok_or_else(|| Fault::conflict("The server isn't installed yet"))?;
    match action {
        "start" => {
            engine
                .post(&format!("/containers/{name}/start"), None)
                .await
        }
        // Without a time, Docker waits as long as the container was made to need.
        "stop" => engine.post(&format!("/containers/{name}/stop"), None).await,
        "kill" if details["State"]["Running"] == true => {
            engine
                .post(&format!("/containers/{name}/stop?t=0"), None)
                .await
        }
        "kill" => Ok(Value::Null),
        _ => Err(Fault::invalid("Unknown action")),
    }
}

async fn delete(engine: &Engine, id: &str, data: bool) -> Reply<Value> {
    let name = container(id);
    if let Some(details) = find(engine, id).await? {
        if details["State"]["Running"] == true {
            engine
                .post(&format!("/containers/{name}/stop"), None)
                .await?;
        }
        engine.delete(&format!("/containers/{name}")).await?;
    }
    let gone = |result: Reply<Value>| match result {
        Err(fault) if fault.status != 404 => Err(fault),
        _ => Ok(()),
    };
    crate::host_playit::leave(engine, &name).await;
    gone(engine.delete(&format!("/networks/{name}")).await)?;
    if data {
        for suffix in ["data", "backups"] {
            gone(engine.delete(&format!("/volumes/{name}-{suffix}")).await)?;
        }
    }
    Ok(Value::Null)
}

/// Makes the volumes and the network, and hands the volumes to the user the game runs as.
async fn prepare(engine: &Engine, id: &str, image: &str) -> Reply<Value> {
    if !known(image) {
        return Err(Fault::invalid("The game's image is invalid"));
    }
    let name = container(id);
    let labels = json!({"org.jadro.game": id});
    for suffix in ["data", "backups"] {
        let volume = format!("{name}-{suffix}");
        let body = json!({"Name":volume,"Driver":"local","Labels":labels});
        let made = engine.post("/volumes/create", Some(&body)).await?;
        if made["Labels"]["org.jadro.game"] != json!(id) {
            return Err(Fault::conflict(
                "A volume with this name belongs to something else",
            ));
        }
    }
    // A new volume belongs to root; hand it to the user the game runs as.
    let mounts = [
        format!("type=volume,src={name}-data,dst=/data"),
        format!("type=volume,src={name}-backups,dst=/backups"),
    ];
    engine
        .run(
            &[
                "run",
                "--rm",
                "--network=none",
                "--cap-drop=ALL",
                "--cap-add=CHOWN",
                "--security-opt=no-new-privileges",
                "--read-only",
                "--user=0:0",
                "--mount",
                &mounts[0],
                "--mount",
                &mounts[1],
                "--entrypoint=chown",
                image,
                USER,
                "/data",
                "/backups",
            ],
            None,
            4096,
            Duration::from_secs(30),
        )
        .await?;
    if engine.get(&format!("/networks/{name}")).await.is_err() {
        let body = json!({"Name":name,"Driver":"bridge","Labels":labels});
        engine.post("/networks/create", Some(&body)).await?;
    }
    Ok(Value::Null)
}

/// The log of every run, for as long as someone reads it.
/// A container's log, followed over its restarts; only of a container with `label`.
pub(crate) async fn console(
    engine: &Engine,
    name: &str,
    label: (&str, &str),
    tail: u32,
    session: &mut Session,
) -> Reply<()> {
    let mut options = Follow {
        tail,
        live: true,
        since: None,
        levels: true,
    };
    let mut seen = Value::Null;
    loop {
        if let Ok(details) = engine.get(&format!("/containers/{name}/json")).await
            && details["Config"]["Labels"][label.0] == json!(label.1)
        {
            let started = &details["State"]["StartedAt"];
            // Also shows how a stopped server ended, once.
            if seen.is_null() || (*started != seen && details["State"]["Running"] == true) {
                if !seen.is_null() {
                    options.since = started.as_str().map(str::to_owned);
                }
                seen = started.clone();
                let next = Follow {
                    tail: 2000,
                    live: true,
                    since: None,
                    levels: true,
                };
                if follow(engine, name, std::mem::replace(&mut options, next), session).await? {
                    return Ok(());
                }
            }
        }
        if tokio::time::timeout(Duration::from_secs(1), session.closed())
            .await
            .is_ok()
        {
            return Ok(());
        }
    }
}

async fn command(engine: &Engine, id: &str, text: &str) -> Reply<Value> {
    if text.is_empty() || text.len() > 1000 || text.chars().any(char::is_control) {
        return Err(Fault::invalid("The command is invalid"));
    }
    let name = container(id);
    let line = format!("{text}\n");
    engine
        .run(
            &[
                "exec",
                "-i",
                &name,
                "/bin/sh",
                "-c",
                "[ -p /tmp/jadro/console ] && cat > /tmp/jadro/console",
            ],
            Some(line.as_bytes()),
            1024,
            Duration::from_secs(10),
        )
        .await
        .map_err(|_| Fault::conflict("The server isn't running"))?;
    Ok(Value::Null)
}

async fn install(engine: &Engine, id: &str, image: &str, jar: &str) -> Reply<Value> {
    if !official(image) || !valid_path(jar) || !jar.ends_with(".jar") {
        return Err(Fault::invalid("The installer is invalid"));
    }
    let mount = format!("type=volume,src={}-data,dst=/data", container(id));
    let jar = format!("/data/{jar}");
    // Installers download the game's libraries, so this one container has a network.
    engine
        .run(
            &[
                "run",
                "--rm",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--read-only",
                "--tmpfs=/tmp:rw,size=256m",
                "--memory=2g",
                "--memory-swap=2g",
                "--pids-limit=256",
                "--user",
                USER,
                "--env=HOME=/data",
                "--workdir=/data",
                "--mount",
                &mount,
                "--entrypoint=java",
                image,
                "-Xmx1500M",
                "-jar",
                &jar,
                "--installServer",
            ],
            None,
            16 * 1024 * 1024,
            Duration::from_secs(900),
        )
        .await?;
    Ok(Value::Null)
}

/// Scripts for the game's folder. Names arrive as arguments, never as part of the script.
fn script(file: &FileCall) -> Option<(&'static str, Vec<String>)> {
    let at = |path: &str| valid_path(path).then(|| format!("/data/{path}"));
    let backup = |name: &str| valid_name(name).then(|| name.to_owned());
    Some(match file {
        FileCall::List { path, depth } => (
            r#"[ -d "$1" ] || exit 0; find "$1" -mindepth 1 -maxdepth "$2" -path /data/.jadro -prune -o -printf '%y\t%s\t%T@\t%P\0' | head -c 8000000"#,
            vec![at(path)?, (*depth).min(12).to_string()],
        ),
        FileCall::Read { path } => (r#"[ -f "$1" ] || exit 44; cat -- "$1""#, vec![at(path)?]),
        FileCall::Write { path, sha512 } => (
            r#"mkdir -p -- "$(dirname -- "$1")"; part="$1.jadro-part"; cat > "$part" || { rm -f -- "$part"; exit 47; }
if [ "$(sha512sum < "$part" | cut -d' ' -f1)" != "$2" ]; then rm -f -- "$part"; exit 45; fi
[ ! -d "$1" ] || { rm -f -- "$part"; exit 46; }
mv -f -- "$part" "$1""#,
            vec![at(path).filter(|_| !path.is_empty())?, sha512.clone()],
        ),
        FileCall::Unpack { sha512 } => (
            r#"in=/data/.jadro/in; rm -rf "$in" "$in.tar"; mkdir -p "$in"
cat > "$in.tar" || { rm -f "$in.tar"; exit 47; }
[ "$(sha512sum < "$in.tar" | cut -d' ' -f1)" = "$1" ] || { rm -f "$in.tar"; exit 45; }
tar -C "$in" -xf "$in.tar" || { rm -rf "$in" "$in.tar"; exit 47; }
rm -f "$in.tar"; cp -a --remove-destination "$in/." /data/; rm -rf "$in""#,
            vec![sha512.clone()],
        ),
        FileCall::Move { from, to } => (
            r#"[ -e "$1" ] || exit 44; [ ! -e "$2" ] || exit 46; mkdir -p -- "$(dirname -- "$2")"; mv -- "$1" "$2""#,
            vec![
                at(from).filter(|_| !from.is_empty())?,
                at(to).filter(|_| !to.is_empty())?,
            ],
        ),
        FileCall::Remove { paths } => (
            r#"rm -rf -- "$@""#,
            paths
                .iter()
                .filter(|p| !p.is_empty())
                .map(|p| at(p))
                .collect::<Option<_>>()?,
        ),
        FileCall::Pack { paths } => (
            // The first name is always there, so an empty list never means everything.
            r#"cd /data; first="$1"; [ -e "$first" ] || exit 44; shift
for path; do shift; [ ! -e "$path" ] || set -- "$@" "$path"; done; code=0
tar --warning=no-file-changed -cf - -- "$first" "$@" || code=$?; [ "$code" -le 1 ]"#,
            paths
                .iter()
                .map(|p| (valid_path(p) && !p.is_empty() && !p.starts_with('-')).then(|| p.clone()))
                .collect::<Option<Vec<_>>>()
                .filter(|p| !p.is_empty())?,
        ),
        FileCall::Size { path } => (
            r#"[ -e "$1" ] || exit 44; du -sb -- "$1" | cut -f1"#,
            vec![at(path)?],
        ),
        FileCall::Sha512 { path } => (
            r#"[ -d "$1" ] || exit 0; cd "$1"; find . -maxdepth 1 -type f -exec sha512sum -z {} +"#,
            vec![at(path)?],
        ),
        FileCall::Backup { name } => (
            r#"part="/backups/$1.part"; code=0
tar -C /data --exclude=./.jadro/tmp --exclude=./.jadro/workshop --warning=no-file-changed -czf "$part" . || code=$?
[ "$code" -le 1 ] || { rm -f -- "$part"; exit 47; }
gzip -t "$part"; mv -f -- "$part" "/backups/$1.tar.gz"; stat -c %s "/backups/$1.tar.gz""#,
            vec![backup(name)?],
        ),
        FileCall::Restore { name } => (
            r#"file="/backups/$1.tar.gz"; [ -f "$file" ] || exit 44; gzip -t "$file"
find /data -mindepth 1 -delete; tar -C /data -xzpf "$file""#,
            vec![backup(name)?],
        ),
        FileCall::BackupRemove { name } => {
            (r#"rm -f -- "/backups/$1.tar.gz""#, vec![backup(name)?])
        }
    })
}

async fn files(
    engine: &Engine,
    id: &str,
    image: &str,
    file: FileCall,
    session: &mut Session,
) -> Reply<()> {
    if !known(image) {
        return Err(Fault::invalid("The game's image is invalid"));
    }
    let (body, values) = script(&file).ok_or_else(Fault::missing)?;
    let name = container(id);
    let data = format!("type=volume,src={name}-data,dst=/data");
    let kept = format!("type=volume,src={name}-backups,dst=/backups");
    let backups = matches!(
        file,
        FileCall::Backup { .. } | FileCall::Restore { .. } | FileCall::BackupRemove { .. }
    );
    let input = matches!(file, FileCall::Write { .. } | FileCall::Unpack { .. });
    let mut mounts = vec![data];
    if backups {
        mounts.push(kept);
    }
    run_script(engine, image, &mounts, body, &values, input, session).await
}

/// Runs `body` in a helper container without network, as the game's user, with `mounts`;
/// with `input` the session's bytes are its standard input, and its output goes back.
pub(crate) async fn run_script(
    engine: &Engine,
    image: &str,
    mounts: &[String],
    body: &str,
    values: &[String],
    input: bool,
    session: &mut Session,
) -> Reply<()> {
    let mut arguments = vec![
        "run",
        "--rm",
        "-i",
        "--network=none",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--tmpfs=/tmp:rw,noexec,size=16m",
        "--memory=512m",
        "--memory-swap=512m",
        "--pids-limit=64",
        "--user",
        USER,
        "--log-driver=none",
    ];
    for mount in mounts {
        arguments.extend(["--mount", mount.as_str()]);
    }
    let body = strict(body);
    arguments.extend(["--entrypoint=/bin/sh", image, "-c", &body, "jadro"]);
    arguments.extend(values.iter().map(String::as_str));
    run_with(engine, &arguments, input, session).await
}

/// Stops at the first failure. Some shells don't know `pipefail`, and an unknown option ends a
/// script on the spot, `|| true` or not, so it is tried in a shell of its own first.
fn strict(body: &str) -> String {
    format!("set -eu\nif (set -o pipefail) 2>/dev/null; then set -o pipefail; fi\n{body}")
}

/// As `run_script`, inside a container that already runs: much cheaper for work every few seconds.
pub(crate) async fn exec_script(
    engine: &Engine,
    container: &str,
    body: &str,
    values: &[String],
    input: bool,
    session: &mut Session,
) -> Reply<()> {
    let body = strict(body);
    let mut arguments = vec!["exec", "-i", container, "/bin/sh", "-c", &body, "jadro"];
    arguments.extend(values.iter().map(String::as_str));
    run_with(engine, &arguments, input, session).await
}

async fn run_with(
    engine: &Engine,
    arguments: &[&str],
    input: bool,
    session: &mut Session,
) -> Reply<()> {
    let mut child = engine
        .cli(arguments)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| no_cli())?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().ok_or_else(Fault::internal)?;
    let mut stderr = child.stderr.take().ok_or_else(Fault::internal)?;
    let errors = tokio::spawn(async move {
        let mut text = Vec::new();
        let _ = (&mut stderr).take(16 * 1024).read_to_end(&mut text).await;
        text
    });
    if input {
        // After an interrupted transfer the script sees an early end, and the checksum fails.
        while let Some(data) = session.next().await? {
            if let Some(stdin) = &mut stdin
                && stdin.write_all(&data).await.is_err()
            {
                break;
            }
        }
    }
    drop(stdin);
    let mut buffer = vec![0; 48 * 1024];
    while let Ok(count @ 1..) = stdout.read(&mut buffer).await {
        session.send(&buffer[..count]).await?;
    }
    let errors = errors.await.unwrap_or_default();
    finish(&mut child, &errors).await
}

/// Minecraft's own status request, as its server list sends it.
async fn ping(address: IpAddr, port: u16) -> Option<Value> {
    let work = async {
        let mut stream = TcpStream::connect((address, port)).await.ok()?;
        let mut hello = vec![0x00, 0xff, 0xff, 0xff, 0xff, 0x0f, 9];
        hello.extend(b"localhost");
        hello.extend(port.to_be_bytes());
        hello.push(1);
        let mut packet = vec![hello.len() as u8];
        packet.extend(hello);
        packet.extend([1, 0]);
        stream.write_all(&packet).await.ok()?;
        let length = varint(&mut stream).await?;
        if !(3..=256 * 1024).contains(&length) {
            return None;
        }
        let _packet = varint(&mut stream).await?;
        let size = varint(&mut stream).await?;
        if size > length {
            return None;
        }
        let mut text = vec![0; size as usize];
        stream.read_exact(&mut text).await.ok()?;
        let status: Value = serde_json::from_slice(&text).ok()?;
        let players = &status["players"];
        Some(json!({"online":players["online"],"max":players["max"],
            "sample":players["sample"],"version":status["version"]["name"]}))
    };
    tokio::time::timeout(Duration::from_secs(2), work)
        .await
        .ok()?
}

async fn varint(stream: &mut TcpStream) -> Option<u32> {
    let mut value = 0;
    for shift in 0..5 {
        let byte = stream.read_u8().await.ok()?;
        value |= u32::from(byte & 0x7f) << (7 * shift);
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// When each server last ran out of memory within a quarter of an hour. Docker starts a server
/// again at once and forgets why it ended, so its events are asked.
async fn ran_out(engine: &Engine) -> BTreeMap<String, i64> {
    let mut found = BTreeMap::new();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let filters = encode(r#"{"type":["container"],"event":["oom"],"label":["org.jadro.game"]}"#);
    let path = format!("/events?since={}&until={now}&filters={filters}", now - 900);
    let read = async {
        let mut body = engine.open(Method::GET, &path, None).await.ok()?;
        let mut lines = Lines::default();
        while let Some(Ok(frame)) = body.frame().await {
            let Ok(data) = frame.into_data() else {
                continue;
            };
            for line in lines.push(&data) {
                let event: Value = serde_json::from_slice(&line).unwrap_or_default();
                if let (Some(id), Some(at)) =
                    (event["Actor"]["ID"].as_str(), event["time"].as_i64())
                {
                    found.insert(id.to_owned(), at);
                }
            }
        }
        Some(())
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await;
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_can_have_all_the_memory_for_games_but_no_more() {
        let games = Games {
            memory_mb: 12288,
            networks: Default::default(),
            doors: Default::default(),
            players: Default::default(),
        };
        assert!(games.check_size(12288).is_ok());
        assert!(games.check_size(12289).is_err());
    }

    #[test]
    fn addresses_and_paths_are_bounded() {
        for good in [
            "192.168.1.5",
            "10.0.0.2",
            "100.64.0.1",
            "100.127.1.1",
            "fd7a::1",
        ] {
            assert!(private(good.parse().unwrap()), "{good}");
        }
        for bad in ["8.8.8.8", "0.0.0.0", "100.128.0.1", "::", "2001:db8::1"] {
            assert!(!private(bad.parse().unwrap()), "{bad}");
        }
        assert!(
            script(&FileCall::Read {
                path: "../x".into()
            })
            .is_none()
        );
        assert!(script(&FileCall::Backup { name: "a/b".into() }).is_none());
        let write = FileCall::Write {
            path: String::new(),
            sha512: String::new(),
        };
        assert!(script(&write).is_none());
        let (_, paths) = script(&FileCall::Remove {
            paths: vec![String::new(), "a".into()],
        })
        .unwrap();
        assert_eq!(paths, ["/data/a"], "the folder itself is never removed");
        assert!(!official("eclipse-temurin:21-jre") && !official("evil@sha256:00"));
    }
}
