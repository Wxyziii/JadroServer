//! ARK: Survival Evolved maps on the host.
//!
//! The machine keeps one copy of the game (about 23 GB) in the `jadro-ark-game` volume, installed
//! by SteamCMD in a container of its own. Each map is a container that mounts that copy, its own
//! `Saved` folder over the copy's, and its cluster's volume, which is how maps pass characters,
//! creatures and items. Game ports go to one chosen address; RCON only to loopback, where the
//! Agent talks to it.

use crate::{
    contract::{
        ARK_CONFIGS, ArkConfigFile, ArkFile, ArkSpec, Call, MOST_MODS, valid_game, valid_path,
    },
    engine::Engine,
    host::Inner,
    host_games::Games,
};
use jadro_link::{Fault, Reply, Session};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

const USER: &str = "65532:65532";
const GAME: &str = "jadro-ark-game";
const NETWORK: &str = "jadro-ark";
/// Survival Evolved's dedicated server on Steam.
const APP: &str = "376030";

/// Links Steam's library where the game looks for it, lets only the allowed players in, and
/// starts the map. The allowed list sits in the shared copy, so maps of a cluster share it.
const ENTRY: &str = r#"
set -eu
mkdir -p "$HOME/.steam/sdk64"
ln -sf /ark/ShooterGame/Binaries/Linux/steamclient.so "$HOME/.steam/sdk64/steamclient.so"
printf '%s\n' $JADRO_ALLOWED > /ark/ShooterGame/Binaries/Linux/PlayersExclusiveJoinList.txt
# Players listed here are admins in the game without the admin password (cheat fly, and so on).
printf '%s\n' $JADRO_ADMINS > /ark/ShooterGame/Saved/AllowedCheaterSteamIDs.txt
# The wanted configuration, over whatever the game wrote last time. A locked file stays wanted and
# is read-only, so the game keeps values it would otherwise change back.
mkdir -p /ark/ShooterGame/Saved/Config/LinuxServer && cd /ark/ShooterGame/Saved/Config/LinuxServer
for file in GameUserSettings.ini Game.ini; do
    if [ -f "$file.jadro" ]; then
        rm -f "$file"
        cp "$file.jadro" "$file"
        [ -e "$file.jadro-locked" ] || rm -f "$file.jadro"
    fi
    if [ -f "$file" ]; then
        if [ -e "$file.jadro-locked" ]; then chmod 444 "$file"; else chmod 644 "$file"; fi
    fi
done
# The game logs to a file, which it moves aside at every start. What is new in it goes to the
# container's log, without the admin password that the game writes into it.
log=/ark/ShooterGame/Saved/Logs/ShooterGame.log
mkdir -p "${log%/*}"
tail --pid=$$ -n 0 -F "$log" 2>/dev/null | sed -u -E 's/((Admin|Server|Spectator)Password=)[^? ]*/\1***/Ig' &
cd /ark/ShooterGame/Binaries/Linux
exec ./ShooterGameServer "$@"
"#;

/// Runs as root in its own container, because apt needs it: Ubuntu's 32-bit runtime for
/// SteamCMD, SteamCMD from Valve, then the game. SteamCMD's first run often stops with
/// "Missing configuration" while it updates itself, so it gets three tries.
const INSTALL: &str = r#"
set -eu
export DEBIAN_FRONTEND=noninteractive
dpkg --add-architecture i386
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends lib32gcc-s1 ca-certificates curl >/dev/null
mkdir -p /tmp/steamcmd && cd /tmp/steamcmd
curl -sSfL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz
for try in 1 2 3; do
    if ./steamcmd.sh +force_install_dir /ark +login anonymous +app_update "$1" validate +quit > /tmp/steamcmd.log 2>&1 \
        && grep -q "Success! App '$1'" /tmp/steamcmd.log; then
        chown -R 65532:65532 /ark
        tail -n 3 /tmp/steamcmd.log
        exit 0
    fi
done
tail -n 20 /tmp/steamcmd.log
exit 1
"#;

/// Downloads mods with SteamCMD beside the game, then unpacks them into it. The download is
/// deleted again: SteamCMD would otherwise keep a second copy of every mod.
const MODS: &str = r#"
set -eu
export DEBIAN_FRONTEND=noninteractive
dpkg --add-architecture i386
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends lib32gcc-s1 ca-certificates curl python3 >/dev/null
work=/ark/.jadro-workshop
trap 'rm -rf "$work"' EXIT
rm -rf "$work" && mkdir -p "$work" /tmp/steamcmd && cd /tmp/steamcmd
curl -sSfL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz
unpacker=$1; shift
for try in 1 2 3; do
    items=""; missing=0
    for id in "$@"; do
        [ -d "$work/steamapps/workshop/content/346110/$id" ] || { items="$items +workshop_download_item 346110 $id"; missing=1; }
    done
    [ "$missing" = 1 ] || break
    ./steamcmd.sh +force_install_dir "$work" +login anonymous $items +quit > /tmp/steamcmd.log 2>&1 || true
done
python3 -I -c "$unpacker" "$work/steamapps/workshop/content/346110" /ark/ShooterGame/Content/Mods "$@"
chown -R 65532:65532 /ark/ShooterGame/Content/Mods
"#;
const UNPACK: &str = include_str!("ark_mods.py");

pub(crate) async fn perform(
    games: &Games,
    host: &Inner,
    call: Call,
    session: &mut Session,
) -> Reply<()> {
    let engine = &host.engine;
    let id = match &call {
        Call::ArkCreate { map } => Some(&map.id),
        Call::ArkAction { id, .. }
        | Call::ArkDelete { id, .. }
        | Call::ArkLogs { id, .. }
        | Call::ArkWorld { id, .. }
        | Call::ArkRcon { id, .. }
        | Call::ArkConfig { id, .. } => Some(id),
        _ => None,
    };
    if id.is_some_and(|id| !valid_game(id)) {
        return Err(Fault::missing());
    }
    let value = match call {
        Call::ArkImage => image(engine).await?,
        Call::ArkInstall { image } => install(engine, &image).await?,
        Call::ArkMods { image, mods } => install_mods(engine, &image, &mods).await?,
        Call::ArkConfig { id, image, file } => {
            return config(engine, &id, &image, file, session).await;
        }
        Call::ArkCreate { map } => {
            games.free_port(map.port).await;
            create(games, engine, &map).await?
        }
        Call::ArkAction { id, action } => {
            if action == "start" {
                games.close_door(&id).await;
                games.room_to_start(engine, &container(&id)).await?;
            }
            act(engine, &id, &action).await?
        }
        Call::ArkDelete { id, data } => {
            games.close_door(&id).await;
            delete(engine, &id, data).await?
        }
        Call::Arks => list(host).await?,
        Call::ArkWorld { id, image, restore } => {
            return world(engine, &id, &image, restore, session).await;
        }
        Call::ArkDoors { doors } => return games.keep_doors(doors, session).await,
        Call::ArkLogs { id, tail } => {
            let label = ("org.jadro.ark", id.as_str());
            return crate::host_games::console(engine, &container(&id), label, tail, session).await;
        }
        Call::ArkRcon {
            id,
            password,
            command,
        } => rcon(engine, &id, &password, &command).await?,
        Call::ArkClusterFiles {
            cluster,
            image,
            file,
        } => return cluster_files(engine, &cluster, &image, file, session).await,
        _ => return Err(Fault::internal()),
    };
    session.send(value.to_string().as_bytes()).await
}

fn container(id: &str) -> String {
    format!("jadro-ark-{id}")
}

pub(crate) fn official(image: &str) -> bool {
    image
        .strip_prefix("ubuntu@sha256:")
        .is_some_and(jadro_common::valid_token)
}

async fn image(engine: &Engine) -> Reply<Value> {
    let tag = "ubuntu:24.04";
    let path = format!("/images/{tag}/json");
    let details = match engine.get(&path).await {
        Err(fault) if fault.status == 404 => {
            engine.pull(tag, None).await?;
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
        .ok_or_else(|| Fault::new(502, "The Ubuntu image has no digest"))?;
    Ok(json!({"image": image}))
}

async fn volume(engine: &Engine, name: &str, labels: &Value) -> Reply<()> {
    let body = json!({"Name":name,"Driver":"local","Labels":labels});
    let made = engine.post("/volumes/create", Some(&body)).await?;
    if made["Labels"]["org.jadro.ark"] != labels["org.jadro.ark"] {
        return Err(Fault::conflict(
            "A volume with this name belongs to something else",
        ));
    }
    Ok(())
}

/// A container that runs SteamCMD as root with the game's copy at /ark; a script follows.
fn installer<'a>(mount: &'a str, image: &'a str) -> Vec<&'a str> {
    vec![
        "run",
        "--rm",
        "--cap-drop=ALL",
        "--cap-add=CHOWN",
        "--cap-add=DAC_OVERRIDE",
        "--cap-add=FOWNER",
        "--cap-add=SETUID",
        "--cap-add=SETGID",
        "--security-opt=no-new-privileges",
        "--user=0:0",
        "--tmpfs=/tmp:rw,exec,size=1g",
        "--memory=2g",
        "--memory-swap=2g",
        "--pids-limit=256",
        // Rootless Docker hands out a huge open-file limit, and SteamCMD then spins at
        // full CPU closing every possible descriptor instead of downloading.
        "--ulimit=nofile=4096:4096",
        "--label=org.jadro.ark=installer",
        "--mount",
        mount,
        "--entrypoint=/bin/sh",
        image,
        "-c",
    ]
}

/// Installs or updates the game. Maps must be stopped: they run from this copy.
async fn install(engine: &Engine, image: &str) -> Reply<Value> {
    if !official(image) {
        return Err(Fault::invalid("The installer's image is invalid"));
    }
    if rows(engine)
        .await?
        .iter()
        .any(|row| row["State"]["Running"] == true)
    {
        return Err(Fault::conflict("Stop every ARK map on this machine first"));
    }
    volume(engine, GAME, &json!({"org.jadro.ark": "game"})).await?;
    let mount = format!("type=volume,src={GAME},dst=/ark");
    let mut arguments = installer(&mount, image);
    arguments.extend([INSTALL, "install", APP]);
    let output = engine
        .run(&arguments, None, 64 * 1024, Duration::from_secs(4 * 3600))
        .await?;
    Ok(json!({"log": String::from_utf8_lossy(&output).trim()}))
}

/// Makes volumes and hands new ones, which belong to root, to the user the game runs as.
async fn prepare(engine: &Engine, image: &str, volumes: &[(&String, &Value)]) -> Reply<()> {
    let mut mounts = Vec::new();
    let mut folders = Vec::new();
    for (index, (name, labels)) in volumes.iter().enumerate() {
        volume(engine, name, labels).await?;
        mounts.push(format!("type=volume,src={name},dst=/v{index}"));
        folders.push(format!("/v{index}"));
    }
    let mut arguments = vec![
        "run",
        "--rm",
        "--network=none",
        "--cap-drop=ALL",
        "--cap-add=CHOWN",
        "--security-opt=no-new-privileges",
        "--read-only",
        "--user=0:0",
    ];
    for mount in &mounts {
        arguments.extend(["--mount", mount.as_str()]);
    }
    arguments.extend(["--entrypoint=chown", image, USER]);
    arguments.extend(folders.iter().map(String::as_str));
    engine
        .run(&arguments, None, 4096, Duration::from_secs(30))
        .await?;
    Ok(())
}

/// What the unpacker said about each mod.
fn mod_results(text: &str) -> (Vec<u64>, Vec<(u64, String)>) {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        match (parts.next(), parts.next().and_then(|id| id.parse().ok())) {
            (Some("ok"), Some(id)) => done.push(id),
            (Some("failed"), Some(id)) => {
                failed.push((id, parts.next().unwrap_or("it failed").to_owned()));
            }
            _ => {}
        }
    }
    (done, failed)
}

async fn install_mods(engine: &Engine, image: &str, mods: &[u64]) -> Reply<Value> {
    if !official(image) {
        return Err(Fault::invalid("The installer's image is invalid"));
    }
    if mods.is_empty() || mods.len() > MOST_MODS {
        return Err(Fault::invalid("The list of mods is invalid"));
    }
    if engine.get(&format!("/volumes/{GAME}")).await.is_err() {
        return Err(Fault::conflict("Install ARK on this machine first"));
    }
    let mount = format!("type=volume,src={GAME},dst=/ark");
    let ids: Vec<String> = mods.iter().map(u64::to_string).collect();
    let mut arguments = installer(&mount, image);
    arguments.extend([MODS, "mods", UNPACK]);
    arguments.extend(ids.iter().map(String::as_str));
    let output = engine
        .run(&arguments, None, 64 * 1024, Duration::from_secs(2 * 3600))
        .await?;
    let (done, failed) = mod_results(&String::from_utf8_lossy(&output));
    Ok(json!({"installed": done, "failed": failed}))
}

/// The world with its characters and tribes. The game's own dated copies stay behind: there are
/// many, and each is as large as the world. A file that changes meanwhile makes tar fail.
const PACK: &str = r#"
[ -d /saved/SavedArks ] || exit 44
cd /saved
exec tar --exclude='*_[0-9][0-9].[0-9][0-9].[0-9][0-9][0-9][0-9]_*' --exclude='*AntiCorruptionBackup*' -czf - SavedArks
"#;
/// The new world is unpacked beside the old one and takes its place only when it is whole.
const UNPACK_WORLD: &str = r#"
in=/saved/.jadro-in; old=/saved/.jadro-old
rm -rf "$in" "$old" "$in.tgz"
cat > "$in.tgz" || { rm -f "$in.tgz"; exit 47; }
[ "$(sha512sum < "$in.tgz" | cut -d' ' -f1)" = "$1" ] || { rm -f "$in.tgz"; exit 45; }
mkdir "$in"
tar -C "$in" -xzf "$in.tgz" && [ -d "$in/SavedArks" ] || { rm -rf "$in" "$in.tgz"; exit 47; }
if [ -d /saved/SavedArks ]; then mv /saved/SavedArks "$old"; fi
mv "$in/SavedArks" /saved/SavedArks
rm -rf "$in" "$old" "$in.tgz"
"#;

async fn world(
    engine: &Engine,
    id: &str,
    image: &str,
    restore: Option<String>,
    session: &mut Session,
) -> Reply<()> {
    if !official(image) {
        return Err(Fault::invalid("The image is invalid"));
    }
    let saved = format!("{}-saved", container(id));
    let mounts = [format!("type=volume,src={saved},dst=/saved")];
    let Some(sha512) = restore else {
        if engine.get(&format!("/volumes/{saved}")).await.is_err() {
            return Err(Fault::missing());
        }
        return crate::host_games::run_script(engine, image, &mounts, PACK, &[], false, session)
            .await;
    };
    if sha512.len() != 128 || !sha512.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Fault::invalid("The checksum is invalid"));
    }
    if find(engine, id)
        .await?
        .is_some_and(|map| map["State"]["Running"] == true)
    {
        return Err(Fault::conflict("Stop the map first"));
    }
    if engine.get(&format!("/volumes/{saved}")).await.is_err() {
        prepare(engine, image, &[(&saved, &json!({"org.jadro.ark": id}))]).await?;
    }
    crate::host_games::run_script(
        engine,
        image,
        &mounts,
        UNPACK_WORLD,
        &[sha512],
        true,
        session,
    )
    .await
}

/// Scripts for a map's configuration folder.
fn config_script(file: &ArkConfigFile) -> Option<(&'static str, Vec<String>, bool)> {
    let known = |name: &str| ARK_CONFIGS.contains(&name).then(|| name.to_owned());
    Some(match file {
        ArkConfigFile::Read => (
            r#"cd /saved/Config/LinuxServer 2>/dev/null || cd /
for file in GameUserSettings.ini Game.ini; do
    locked=0; waiting=0; from="$file"
    if [ -e "$file.jadro-locked" ]; then locked=1; fi
    if [ -f "$file.jadro" ]; then from="$file.jadro"; cmp -s "$file.jadro" "$file" || waiting=1; fi
    printf '%s\t%s\t%s\t' "$file" "$locked" "$waiting"
    if [ -f "$from" ]; then head -c 1048576 -- "$from" | base64 -w0; fi
    echo
done"#,
            vec![],
            false,
        ),
        ArkConfigFile::Write { name, sha512 } => (
            r#"mkdir -p /saved/Config/LinuxServer; cd /saved/Config/LinuxServer
part="$1.jadro-part"; cat > "$part" || { rm -f "$part"; exit 47; }
if [ "$(sha512sum < "$part" | cut -d' ' -f1)" != "$2" ]; then rm -f "$part"; exit 45; fi
mv -f "$part" "$1.jadro""#,
            vec![known(name)?, sha512.clone()],
            true,
        ),
        ArkConfigFile::Lock { name, locked } => (
            r#"mkdir -p /saved/Config/LinuxServer; cd /saved/Config/LinuxServer
if [ "$2" = 1 ]; then
    [ -f "$1.jadro" ] || { [ ! -f "$1" ] || cp "$1" "$1.jadro"; }
    : > "$1.jadro-locked"
    [ ! -f "$1" ] || chmod 444 "$1"
else
    rm -f "$1.jadro-locked"
    [ ! -f "$1" ] || chmod 644 "$1"
    if cmp -s "$1.jadro" "$1"; then rm -f "$1.jadro"; fi
fi"#,
            vec![known(name)?, u8::from(*locked).to_string()],
            false,
        ),
    })
}

async fn config(
    engine: &Engine,
    id: &str,
    image: &str,
    file: ArkConfigFile,
    session: &mut Session,
) -> Reply<()> {
    if !official(image) {
        return Err(Fault::invalid("The image is invalid"));
    }
    let (body, values, input) = config_script(&file).ok_or_else(Fault::missing)?;
    let saved = format!("{}-saved", container(id));
    // A map that hasn't started yet has no folder; its settings can be chosen all the same.
    if engine.get(&format!("/volumes/{saved}")).await.is_err() {
        prepare(engine, image, &[(&saved, &json!({"org.jadro.ark": id}))]).await?;
    }
    let mounts = [format!("type=volume,src={saved},dst=/saved")];
    crate::host_games::run_script(engine, image, &mounts, body, &values, input, session).await
}

async fn create(games: &Games, engine: &Engine, map: &ArkSpec) -> Reply<Value> {
    if let Some(problem) = map.problem() {
        return Err(Fault::invalid(problem));
    }
    if !official(&map.image) {
        return Err(Fault::invalid("The map's image is invalid"));
    }
    let address = games.address(&map.network).ok_or_else(|| {
        Fault::invalid(format!("This machine offers no “{}” network", map.network))
    })?;
    if engine.get(&format!("/volumes/{GAME}")).await.is_err() {
        return Err(Fault::conflict("Install ARK on this machine first"));
    }
    let name = container(&map.id);
    if let Some(old) = find(engine, &map.id).await? {
        if old["State"]["Running"] == true {
            return Err(Fault::conflict("Stop the map first"));
        }
        engine.delete(&format!("/containers/{name}")).await?;
    }
    games
        .check_memory(engine, map.memory_mb << 20, &name)
        .await?;
    let labels = json!({"org.jadro.ark": map.id, "org.jadro.ark.cluster": map.cluster});
    let saved = format!("{name}-saved");
    let cluster = format!("jadro-ark-cluster-{}", map.cluster);
    let shared = json!({"org.jadro.ark": format!("cluster-{}", map.cluster)});
    prepare(
        engine,
        &map.image,
        &[(&saved, &labels), (&cluster, &shared)],
    )
    .await?;
    if engine.get(&format!("/networks/{NETWORK}")).await.is_err() {
        let body = json!({"Name":NETWORK,"Driver":"bridge","Labels":{"org.jadro.ark":"network"}});
        engine.post("/networks/create", Some(&body)).await?;
    }
    let (game, raw, query, rcon) = (map.port, map.port + 1, map.port + 2, map.port + 3);
    let mut options = format!(
        "{}?listen?SessionName={}?Port={game}?QueryPort={query}?MaxPlayers={}?RCONEnabled=True?RCONPort={rcon}?ServerAdminPassword={}",
        map.map, map.session, map.max_players, map.rcon_password,
    );
    if !map.mods.is_empty() {
        let ids: Vec<String> = map.mods.iter().map(u64::to_string).collect();
        options.push_str(&format!("?GameModIds={}", ids.join(",")));
    }
    let cluster_flag = format!("-clusterid={}", map.cluster);
    let udp = |port: u16| json!([{"HostIp": address.to_string(), "HostPort": port.to_string()}]);
    let body = json!({
        "Image": map.image, "User": USER, "Labels": labels,
        "Entrypoint": ["/bin/sh", "-c", ENTRY, "jadro"],
        "Cmd": [options, "-server", "-log", "-forcelogflush", "-exclusivejoin", "-NoTransferFromFiltering",
                cluster_flag, "-ClusterDirOverride=/cluster"],
        "Env": ["HOME=/home/ark", format!("JADRO_ALLOWED={}", map.allowed.join(" ")), format!("JADRO_ADMINS={}", map.admins.join(" "))],
        // The game's own Ctrl-C saves and quits; it can take a few minutes.
        "StopSignal": "SIGINT", "StopTimeout": 300,
        "ExposedPorts": {
            format!("{game}/udp"): {}, format!("{raw}/udp"): {}, format!("{query}/udp"): {},
            format!("{rcon}/tcp"): {},
        },
        "HostConfig": {
            "PortBindings": {
                format!("{game}/udp"): udp(game), format!("{raw}/udp"): udp(raw),
                format!("{query}/udp"): udp(query),
                format!("{rcon}/tcp"): [{"HostIp": "127.0.0.1", "HostPort": rcon.to_string()}],
            },
            "NetworkMode": NETWORK,
            "Mounts": [
                {"Type":"volume","Source":GAME,"Target":"/ark"},
                {"Type":"volume","Source":saved,"Target":"/ark/ShooterGame/Saved"},
                {"Type":"volume","Source":cluster,"Target":"/cluster"},
            ],
            "ReadonlyRootfs": true,
            "Tmpfs": {"/tmp":"rw,nosuid,size=64m","/home/ark":"rw,nosuid,size=16m"},
            "CapDrop": ["ALL"], "SecurityOpt": ["no-new-privileges"],
            "Ulimits": [{"Name":"nofile","Soft":100000,"Hard":100000}],
            "Memory": map.memory_mb << 20, "MemorySwap": map.memory_mb << 20, "PidsLimit": 2048,
            "RestartPolicy": {"Name":"no"},
            "LogConfig": {"Type":"json-file","Config":{"max-size":"10m","max-file":"3"}},
        },
    });
    let made = engine
        .post(&format!("/containers/create?name={name}"), Some(&body))
        .await?;
    Ok(json!({"id": made["Id"]}))
}

pub(crate) async fn rows(engine: &Engine) -> Reply<Vec<Value>> {
    let filters = crate::engine::encode(r#"{"label":["org.jadro.ark.cluster"]}"#);
    let list = engine
        .get(&format!("/containers/json?all=1&filters={filters}"))
        .await?;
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

/// The map's container, only if it really is that.
async fn find(engine: &Engine, id: &str) -> Reply<Option<Value>> {
    match engine
        .get(&format!("/containers/{}/json", container(id)))
        .await
    {
        Ok(details) if details["Config"]["Labels"]["org.jadro.ark"] == json!(id) => {
            Ok(Some(details))
        }
        Ok(_) => Err(Fault::conflict("This container belongs to something else")),
        Err(fault) if fault.status == 404 => Ok(None),
        Err(fault) => Err(fault),
    }
}

async fn act(engine: &Engine, id: &str, action: &str) -> Reply<Value> {
    let name = container(id);
    let details = find(engine, id)
        .await?
        .ok_or_else(|| Fault::conflict("The map isn't set up on this machine"))?;
    match action {
        "start" => {
            engine
                .post(&format!("/containers/{name}/start"), None)
                .await
        }
        "stop" => {
            engine
                .post(&format!("/containers/{name}/stop?t=300"), None)
                .await
        }
        "kill" if details["State"]["Running"] == true => {
            engine.post(&format!("/containers/{name}/kill"), None).await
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
                .post(&format!("/containers/{name}/stop?t=300"), None)
                .await?;
        }
        engine.delete(&format!("/containers/{name}")).await?;
    }
    if data {
        match engine.delete(&format!("/volumes/{name}-saved")).await {
            Err(fault) if fault.status != 404 => return Err(fault),
            _ => {}
        }
    }
    Ok(Value::Null)
}

async fn list(host: &Inner) -> Reply<Value> {
    let rows = rows(&host.engine).await?;
    let items = futures_util::future::join_all(rows.iter().map(|row| async move {
        let state = &row["State"];
        let running = state["Status"] == "running";
        let id = row["Id"].as_str().unwrap_or_default();
        let (cpu, memory, _) = if running { host.usage(id).await } else { (None, None, [None; 2]) };
        json!({
            "id": row["Config"]["Labels"]["org.jadro.ark"], "container_id": id,
            "state": state["Status"], "exit_code": state["ExitCode"],
            "out_of_memory": state["OOMKilled"], "started_at": crate::host::seconds(&state["StartedAt"]),
            "cpu_percent": cpu, "memory_bytes": memory, "memory_limit_bytes": row["HostConfig"]["Memory"],
        })
    }))
    .await;
    Ok(json!(items))
}

/// Scripts for a cluster's folder. Names arrive as arguments, never as part of the script.
fn cluster_script(file: &ArkFile) -> Option<(&'static str, Vec<String>, bool)> {
    let at =
        |path: &str| (!path.is_empty() && valid_path(path)).then(|| format!("/cluster/{path}"));
    Some(match file {
        ArkFile::List => (
            r#"find /cluster -path /cluster/.jadro-kept -prune -o -type f ! -name '*.jadro-part' -printf '%s\t%T@\t%P\n' | head -c 4000000"#,
            vec![],
            false,
        ),
        ArkFile::Read { path } => (
            r#"[ -f "$1" ] || exit 44; cat -- "$1""#,
            vec![at(path)?],
            false,
        ),
        ArkFile::Write {
            path,
            sha512,
            mtime,
        } => (
            r#"mkdir -p -- "$(dirname -- "$1")"; part="$1.jadro-part"; cat > "$part" || { rm -f -- "$part"; exit 47; }
if [ "$(sha512sum < "$part" | cut -d' ' -f1)" != "$2" ]; then rm -f -- "$part"; exit 45; fi
[ ! -d "$1" ] || { rm -f -- "$part"; exit 46; }
touch -d "@$3" -- "$part"
kept=/cluster/.jadro-kept; mkdir -p "$kept"
[ ! -f "$1" ] || cp -p -- "$1" "$kept/$(date +%Y%m%d-%H%M%S)-$(basename -- "$1")"
mv -f -- "$part" "$1"
find "$kept" -type f -mtime +14 -delete"#,
            vec![at(path)?, sha512.clone(), mtime.to_string()],
            true,
        ),
        // What is replaced or deleted holds characters, so a copy stays for two weeks.
        ArkFile::Remove { path } => (
            r#"kept=/cluster/.jadro-kept; mkdir -p "$kept"
[ ! -f "$1" ] || mv -f -- "$1" "$kept/$(date +%Y%m%d-%H%M%S)-$(basename -- "$1")""#,
            vec![at(path)?],
            false,
        ),
    })
}

async fn cluster_files(
    engine: &Engine,
    cluster: &str,
    image: &str,
    file: ArkFile,
    session: &mut Session,
) -> Reply<()> {
    if !official(image) {
        return Err(Fault::invalid("The image is invalid"));
    }
    if !(8..=64).contains(&cluster.len()) || !cluster.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Fault::missing());
    }
    if let ArkFile::Write { sha512, .. } = &file
        && (sha512.len() != 128 || !sha512.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(Fault::invalid("The checksum is invalid"));
    }
    let volume = format!("jadro-ark-cluster-{cluster}");
    if engine.get(&format!("/volumes/{volume}")).await.is_err() {
        // No map of this cluster has been set up here. An empty list would look like everything
        // had been deleted.
        return Err(Fault::missing());
    }
    let (body, values, input) = cluster_script(&file).ok_or_else(Fault::missing)?;
    // A running map of the cluster has the folder at the same place.
    let running = rows(engine).await?.into_iter().find(|row| {
        row["State"]["Running"] == true
            && row["Config"]["Labels"]["org.jadro.ark.cluster"] == json!(cluster)
    });
    if let Some(id) = running.as_ref().and_then(|row| row["Id"].as_str()) {
        return crate::host_games::exec_script(engine, id, body, &values, input, session).await;
    }
    let mounts = [format!("type=volume,src={volume},dst=/cluster")];
    crate::host_games::run_script(engine, image, &mounts, body, &values, input, session).await
}

/// RCON's port on loopback, as Docker published it: never a port the caller names.
fn rcon_port(details: &Value) -> Option<u16> {
    let bindings = details["HostConfig"]["PortBindings"].as_object()?;
    bindings.iter().find_map(|(key, value)| {
        let binding = &value[0];
        (key.ends_with("/tcp") && binding["HostIp"] == "127.0.0.1")
            .then(|| binding["HostPort"].as_str()?.parse().ok())
            .flatten()
    })
}

async fn rcon(engine: &Engine, id: &str, password: &str, command: &str) -> Reply<Value> {
    if command.is_empty() || command.len() > 500 || command.chars().any(char::is_control) {
        return Err(Fault::invalid("The command is invalid"));
    }
    let details = find(engine, id)
        .await?
        .ok_or_else(|| Fault::conflict("The map isn't set up"))?;
    if details["State"]["Running"] != true {
        return Err(Fault::conflict("The map isn't running"));
    }
    let port = rcon_port(&details).ok_or_else(|| Fault::conflict("The map has no RCON port"))?;
    let work = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        send(&mut stream, 1, 3, password).await?;
        // ARK answers a login with an empty reply first, then the result.
        loop {
            let (ident, kind, _) = receive(&mut stream).await?;
            if kind == 2 {
                if ident == -1 {
                    return Some(Err(Fault::conflict("RCON refused the password")));
                }
                break;
            }
        }
        send(&mut stream, 2, 2, command).await?;
        let (_, _, text) = receive(&mut stream).await?;
        Some(Ok(text))
    };
    let text = tokio::time::timeout(Duration::from_secs(15), work)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| Fault::conflict("The map doesn't answer yet; it may still be loading"))??;
    Ok(json!({"text": text.trim_end_matches(['\0', '\n', ' '])}))
}

async fn send(stream: &mut TcpStream, ident: i32, kind: i32, body: &str) -> Option<()> {
    let mut data = Vec::with_capacity(body.len() + 14);
    data.extend(((body.len() + 10) as i32).to_le_bytes());
    data.extend(ident.to_le_bytes());
    data.extend(kind.to_le_bytes());
    data.extend(body.as_bytes());
    data.extend([0, 0]);
    stream.write_all(&data).await.ok()
}

async fn receive(stream: &mut TcpStream) -> Option<(i32, i32, String)> {
    let mut size = [0; 4];
    stream.read_exact(&mut size).await.ok()?;
    let size = i32::from_le_bytes(size);
    if !(10..=1 << 20).contains(&size) {
        return None;
    }
    let mut data = vec![0; size as usize];
    stream.read_exact(&mut data).await.ok()?;
    let ident = i32::from_le_bytes(data[0..4].try_into().ok()?);
    let kind = i32::from_le_bytes(data[4..8].try_into().ok()?);
    Some((
        ident,
        kind,
        String::from_utf8_lossy(&data[8..data.len() - 2]).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ArkSpec;

    fn spec() -> ArkSpec {
        ArkSpec {
            id: "abcd1234".into(),
            image: "ubuntu@sha256:abc".into(),
            map: "TheIsland".into(),
            session: "My Island".into(),
            port: 7777,
            network: "lan".into(),
            memory_mb: 7168,
            cluster: "a1b2c3d4e5f6".into(),
            max_players: 10,
            rcon_password: "0123456789abcdef".into(),
            allowed: vec!["76561198000000001".into()],
            admins: vec!["76561198000000002".into()],
            mods: vec![1404697612],
        }
    }

    #[test]
    fn checks_every_part_of_a_map() {
        assert_eq!(spec().problem(), None);
        for (change, bad) in [
            (
                Box::new(|s: &mut ArkSpec| s.map = "../x".into()) as Box<dyn Fn(&mut ArkSpec)>,
                "map",
            ),
            (
                Box::new(|s: &mut ArkSpec| s.session = "a?listen".into()),
                "session",
            ),
            (Box::new(|s: &mut ArkSpec| s.port = 65534), "port"),
            (Box::new(|s: &mut ArkSpec| s.memory_mb = 1024), "memory"),
            (
                Box::new(|s: &mut ArkSpec| s.cluster = "short".into()),
                "cluster",
            ),
            (
                Box::new(|s: &mut ArkSpec| s.rcon_password = "a?b".into()),
                "rcon",
            ),
            (
                Box::new(|s: &mut ArkSpec| s.allowed = vec!["123".into()]),
                "allowed",
            ),
            (Box::new(|s: &mut ArkSpec| s.allowed.clear()), "nobody"),
            (
                Box::new(|s: &mut ArkSpec| s.admins = vec!["x".into()]),
                "admin",
            ),
        ] {
            let mut s = spec();
            change(&mut s);
            assert!(s.problem().is_some(), "{bad} should be refused");
        }
    }

    #[test]
    fn only_digest_pinned_ubuntu() {
        let digest = "0123456789abcdef".repeat(4);
        assert!(official(&format!("ubuntu@sha256:{digest}")));
        assert!(!official("ubuntu@sha256:0123abcd"));
        assert!(!official("ubuntu:24.04"));
        assert!(!official("evil/ubuntu@sha256:0123"));
    }

    #[test]
    fn reads_what_the_unpacker_says() {
        let (done, failed) =
            mod_results("noise\nok 731604991\nfailed 999 this isn't a mod\nok x\n");
        assert_eq!(done, [731604991]);
        assert_eq!(failed, [(999, "this isn't a mod".to_owned())]);
    }

    #[test]
    fn only_the_two_configuration_files() {
        let write = |name: &str| ArkConfigFile::Write {
            name: name.into(),
            sha512: "a".repeat(128),
        };
        assert!(config_script(&write("Game.ini")).is_some());
        assert!(config_script(&write("../Game.ini")).is_none());
        assert!(
            config_script(&ArkConfigFile::Lock {
                name: "x.ini".into(),
                locked: true
            })
            .is_none()
        );
    }

    #[test]
    fn cluster_paths_stay_inside() {
        assert!(
            cluster_script(&ArkFile::Read {
                path: "../etc/passwd".into()
            })
            .is_none()
        );
        assert!(cluster_script(&ArkFile::Remove { path: "".into() }).is_none());
        let (_, values, input) = cluster_script(&ArkFile::Write {
            path: "clusters/abc/76561198000000001".into(),
            sha512: "a".repeat(128),
            mtime: 1700000000,
        })
        .unwrap();
        assert!(input);
        assert_eq!(
            values,
            [
                "/cluster/clusters/abc/76561198000000001".to_owned(),
                "a".repeat(128),
                "1700000000".to_owned()
            ]
        );
    }

    #[test]
    fn rcon_only_on_loopback() {
        let details = json!({"HostConfig":{"PortBindings":{
            "7777/udp":[{"HostIp":"192.168.1.10","HostPort":"7777"}],
            "7780/tcp":[{"HostIp":"127.0.0.1","HostPort":"7780"}]}}});
        assert_eq!(rcon_port(&details), Some(7780));
        let open = json!({"HostConfig":{"PortBindings":{"7780/tcp":[{"HostIp":"0.0.0.0","HostPort":"7780"}]}}});
        assert_eq!(rcon_port(&open), None);
    }
}
