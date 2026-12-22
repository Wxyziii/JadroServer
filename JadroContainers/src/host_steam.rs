//! Game servers that come from Steam: one shared, read-only copy of each game per machine, and one
//! container with its own folder per server. A new game is one entry in `TITLES`.
//!
//! The containers carry the same label and names as Minecraft's, so starting, stopping, logs, files,
//! backups and deleting are the same code.

use crate::{
    contract::{SteamSpec, valid_token_line},
    engine::Engine,
    host_ark::official,
    host_games::{Games, container, find},
};
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex, time::Duration};

const USER: &str = "65532:65532";

struct Title {
    id: &'static str,
    name: &'static str,
    /// The dedicated server on Steam.
    app: &'static str,
    /// UDP ports it uses, from its own port on.
    ports: u16,
    /// Libraries that Ubuntu's base image lacks; the installer puts them beside the game.
    packages: &'static [&'static str],
    /// Starts the game in /game with the port in `$1`; its arguments are lines of a file.
    entry: &'static str,
    smallest_mb: u64,
    read: fn(&mut Players, &str),
}

const TITLES: [Title; 1] = [Title {
    id: "valheim",
    name: "Valheim",
    app: "896660",
    ports: 2,
    packages: &["libatomic1", "libpulse0"],
    entry: VALHEIM,
    smallest_mb: 2048,
    read: valheim,
}];

fn title(id: &str) -> Reply<&'static Title> {
    TITLES
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| Fault::invalid("This machine's Agent doesn't know the game"))
}

/// The arguments come from a file in the server's folder, because the password is one of them and
/// a container's settings can be read by everyone who may look at containers.
const VALHEIM: &str = r#"
set -eu
port=$1; set --
while IFS= read -r line; do set -- "$@" "$line"; done < /data/.jadro/arguments
cd /game
export SteamAppId=892970 LD_LIBRARY_PATH=/game/linux64:/game/.jadro-lib
exec ./valheim_server.x86_64 -nographics -batchmode -savedir /data -port "$port" -public 0 "$@"
"#;

/// Runs as root in its own container, because apt needs it: Ubuntu's 32-bit runtime for SteamCMD,
/// SteamCMD from Valve, then the game `$1` into `$2`, and the libraries of the packages after that.
/// SteamCMD's first run often stops with "Missing configuration" while it updates itself, so it
/// gets three tries.
pub(crate) const INSTALL: &str = r#"
set -eu
app=$1; to=$2; shift 2
export DEBIAN_FRONTEND=noninteractive
libraries=/usr/lib/x86_64-linux-gnu
ls "$libraries" > /tmp/before
dpkg --add-architecture i386
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends lib32gcc-s1 ca-certificates curl "$@" >/dev/null
if [ $# -gt 0 ]; then
    new="$to/.jadro-lib.new"; rm -rf "$new"; mkdir "$new"
    for file in "$libraries"/*.so* "$libraries"/pulseaudio/*.so*; do
        [ -f "$file" ] || continue
        grep -qxF "${file##*/}" /tmp/before || cp -L "$file" "$new/"
    done
    rm -rf "$to/.jadro-lib"; mv "$new" "$to/.jadro-lib"
fi
mkdir -p /tmp/steamcmd && cd /tmp/steamcmd
curl -sSfL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz
for try in 1 2 3; do
    if ./steamcmd.sh +force_install_dir "$to" +login anonymous +app_update "$app" validate +quit > /tmp/steamcmd.log 2>&1 \
        && grep -q "Success! App '$app'" /tmp/steamcmd.log; then
        chown -R 65532:65532 "$to"
        tail -n 3 /tmp/steamcmd.log
        sed -n 's/^[[:space:]]*"buildid"[[:space:]]*"\([0-9]*\)".*/build=\1/p' "$to/steamapps/appmanifest_$app.acf" | head -n 1
        exit 0
    fi
done
tail -n 20 /tmp/steamcmd.log
exit 1
"#;

fn copy(title: &Title) -> String {
    format!("jadro-steam-{}", title.id)
}

/// Installs or updates a game. Its servers must be stopped: they run from this copy.
pub(crate) async fn install(engine: &Engine, game: &str, image: &str) -> Reply<Value> {
    let title = title(game)?;
    if !official(image) {
        return Err(Fault::invalid("The installer's image is invalid"));
    }
    let running = crate::host_games::rows(engine).await?.iter().any(|row| {
        row["Config"]["Labels"]["org.jadro.steam"] == title.id && row["State"]["Running"] == true
    });
    if running {
        return Err(Fault::conflict(format!(
            "Stop every {} server on this machine first",
            title.name
        )));
    }
    let name = copy(title);
    let body = json!({"Name":name,"Driver":"local","Labels":{"org.jadro.steam":title.id}});
    let made = engine.post("/volumes/create", Some(&body)).await?;
    if made["Labels"]["org.jadro.steam"] != title.id {
        return Err(Fault::conflict(
            "A volume with this name belongs to something else",
        ));
    }
    let mount = format!("type=volume,src={name},dst=/game");
    let mut arguments = crate::host_ark::installer(&mount, image);
    arguments.extend([INSTALL, "install", title.app, "/game"]);
    arguments.extend(title.packages);
    let output = engine
        .run(&arguments, None, 64 * 1024, Duration::from_secs(4 * 3600))
        .await?;
    let log = String::from_utf8_lossy(&output);
    let build = log.lines().find_map(|line| line.strip_prefix("build="));
    Ok(json!({"build": build}))
}

/// Makes a server's container. Its folder was prepared before, as for Minecraft.
pub(crate) async fn create(games: &Games, engine: &Engine, server: &SteamSpec) -> Reply<Value> {
    let title = title(&server.game)?;
    if !official(&server.image)
        || server.port < 1024
        || server.port > u16::MAX - title.ports
        || server.memory_mb < title.smallest_mb
    {
        return Err(Fault::invalid("The game server's settings are invalid"));
    }
    let address = games.address(&server.network).ok_or_else(|| {
        Fault::invalid(format!(
            "This machine offers no “{}” network",
            server.network
        ))
    })?;
    let source = copy(title);
    if engine.get(&format!("/volumes/{source}")).await.is_err() {
        return Err(Fault::conflict(format!(
            "Install {} on this machine first",
            title.name
        )));
    }
    let name = container(&server.id);
    if let Some(old) = find(engine, &server.id).await? {
        if old["State"]["Running"] == true {
            return Err(Fault::conflict("Stop the server first"));
        }
        engine.delete(&format!("/containers/{name}")).await?;
    }
    let memory = server.memory_mb << 20;
    games.check_memory(engine, memory, &name).await?;
    let ports = || (server.port..server.port + title.ports).map(|port| (format!("{port}/udp"), port));
    let exposed: serde_json::Map<_, _> = ports().map(|(key, _)| (key, json!({}))).collect();
    let bindings: serde_json::Map<_, _> = ports()
        .map(|(key, port)| {
            let at = json!([{"HostIp":address.to_string(),"HostPort":port.to_string()}]);
            (key, at)
        })
        .collect();
    let body = json!({
        "Image": server.image, "User": USER, "WorkingDir": "/data",
        "Labels": {"org.jadro.game": server.id, "org.jadro.steam": title.id},
        "Entrypoint": ["/bin/sh", "-c", title.entry, "jadro"], "Cmd": [server.port.to_string()],
        "Env": ["HOME=/data/.jadro/home"],
        // Ctrl-C makes the game save its world and quit.
        "StopSignal": "SIGINT", "StopTimeout": 150,
        "ExposedPorts": exposed,
        "HostConfig": {
            "PortBindings": bindings, "NetworkMode": name,
            "Mounts": [
                {"Type":"volume","Source":source,"Target":"/game","ReadOnly":true},
                {"Type":"volume","Source":format!("{name}-data"),"Target":"/data"},
            ],
            "ReadonlyRootfs": true, "Tmpfs": {"/tmp":"rw,nosuid,size=64m"},
            "CapDrop": ["ALL"], "SecurityOpt": ["no-new-privileges"],
            "Ulimits": [{"Name":"nofile","Soft":100000,"Hard":100000}],
            "Memory": memory, "MemorySwap": memory, "PidsLimit": 1024,
            "RestartPolicy": {"Name":"unless-stopped"},
            "LogConfig": {"Type":"json-file","Config":{"max-size":"10m","max-file":"3"}},
        },
    });
    // Steam's dedicated servers exist for Intel processors only.
    let made = engine
        .post(
            &format!("/containers/create?name={name}&platform=linux/amd64"),
            Some(&body),
        )
        .await?;
    Ok(json!({"id": made["Id"]}))
}
