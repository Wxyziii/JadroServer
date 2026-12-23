//! Game servers that come from Steam or their makers: one shared, read-only copy of each game per machine, and one
//! container with its own folder per server. A new game is one entry in `TITLES`.
//!
//! The containers carry the same label and names as Minecraft's, so starting, stopping, logs, files,
//! backups and deleting are the same code.

use crate::{
    contract::SteamSpec,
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
    /// Puts the game into /game, given `app` and `packages`.
    install: &'static str,
    /// The dedicated server on Steam, if it comes from there.
    app: &'static str,
    /// Ports it uses, from its own port on.
    ports: u16,
    protocol: &'static str,
    /// Libraries its program needs that Ubuntu's base image lacks; the installer puts them beside the game.
    packages: &'static [&'static str],
    /// Runs the game in /game with the port in `$1` and its memory in MB in `$2`; its arguments are
    /// lines of a file.
    entry: &'static str,
    /// Makes the game save its world and quit, and how many seconds that may take.
    signal: &'static str,
    patience: u32,
    /// What /tmp holds at most, and whether programs may be loaded from there.
    scratch: &'static str,
    smallest_mb: u64,
    read: fn(&mut Players, &str),
}

const TITLES: [Title; 4] = [
    Title {
        id: "valheim",
        name: "Valheim",
        install: INSTALL,
        app: "896660",
        ports: 2,
        protocol: "udp",
        packages: &["libatomic1", "libpulse0", "libpulse-mainloop-glib0"],
        entry: VALHEIM,
        signal: "SIGINT",
        patience: 150,
        scratch: "rw,nosuid,size=64m",
        smallest_mb: 2048,
        read: valheim,
    },
    Title {
        id: "zomboid",
        name: "Project Zomboid",
        install: INSTALL,
        app: "380870",
        ports: 2,
        protocol: "udp",
        // It brings its own Java and libraries. The installer still leaves certificates, which it needs
        // to reach Steam, and without which it waits forever.
        packages: &["libatomic1"],
        entry: ZOMBOID,
        signal: "SIGTERM",
        // It may be told to quit while it still loads, and quits only after that.
        patience: 420,
        scratch: "rw,nosuid,exec,size=256m",
        smallest_mb: 4096,
        read: zomboid,
    },
    Title {
        id: "terraria",
        name: "Terraria",
        install: INSTALL_TERRARIA,
        app: "",
        ports: 1,
        protocol: "tcp",
        packages: &[],
        entry: TERRARIA,
        signal: "SIGTERM",
        patience: 150,
        scratch: "rw,nosuid,size=64m",
        smallest_mb: 2048,
        read: terraria,
    },
    Title {
        id: "unturned",
        name: "Unturned",
        install: INSTALL,
        app: "1110390",
        ports: 2,
        protocol: "udp",
        // Only for the certificates, as for Zomboid.
        packages: &["libatomic1"],
        entry: UNTURNED,
        signal: "SIGINT",
        patience: 150,
        scratch: "rw,nosuid,size=64m",
        smallest_mb: 2048,
        read: unturned,
    },
];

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
mkdir -p /data/.jadro/home
while IFS= read -r line; do set -- "$@" "$line"; done < /data/.jadro/arguments
cd /game
export SteamAppId=892970 LD_LIBRARY_PATH=/game/linux64:/game/.jadro-lib
exec ./valheim_server.x86_64 -nographics -batchmode -savedir /data -port "$port" -public 0 "$@"
"#;

/// Commands come through a pipe, as for Minecraft. Java gets what the container has, less what the
/// game needs besides its heap. Workshop mods, which the server downloads itself, land in the
/// server's own folder through a link the installer made. Who comes and goes is only in the game's
/// `user` log, so that is passed on to the container's.
const ZOMBOID: &str = r#"
set -eu
port=$1; heap=$(($2 - 1400)); set --
mkdir -p /data/.jadro/home /data/.jadro/workshop /tmp/jadro
mkfifo -m 600 /tmp/jadro/console
exec 3<>/tmp/jadro/console
while IFS= read -r line; do set -- "$@" "$line"; done < /data/.jadro/arguments
cd /game
settings=/data/Server/jadro_SandboxVars.lua
if [ ! -e "$settings" ] && [ -f /data/.jadro/preset ]; then
    preset=media/lua/shared/Sandbox/$(tr -cd A-Za-z < /data/.jadro/preset).lua
    mkdir -p /data/Server
    [ ! -f "$preset" ] || tr -d '\r' < "$preset" | sed 's/^return {/SandboxVars = {/' > "$settings"
fi
pid=
stop() { [ -n "$pid" ] || exit 0; printf 'quit\n' >&3; }
trap stop TERM INT
LD_LIBRARY_PATH=/game/linux64:/game:/game/jre64/lib LD_PRELOAD=libjsig.so \
    ./jre64/bin/java -Djava.awt.headless=true "-Xmx${heap}m" -Dzomboid.steam=1 -Dzomboid.znetlog=1 \
    -Djava.library.path=linux64/ -Djava.security.egd=file:/dev/urandom -XX:+UseZGC \
    -XX:-OmitStackTraceInFastThrow -Duser.home=/data/.jadro/home \
    -cp java/.:java/projectzomboid.jar zombie.network.GameServer \
    -cachedir=/data -port "$port" -udpport "$((port + 1))" "$@" <&3 3>&- &
pid=$!
(
    exec 3>&-
    while kill -0 "$pid" 2>/dev/null; do
        for file in /data/Logs/*_user.txt; do
            [ "$file" -nt /tmp/jadro ] && exec tail -n +1 -f --pid="$pid" "$file"
        done
        sleep 2
    done
) &
while :; do
    code=0
    wait "$pid" || code=$?
    kill -0 "$pid" 2>/dev/null || exit "$code"
done
"#;

/// Docker's stop would end the game without saving, so it becomes the game's own `exit`. The game
/// writes thousands of lines with percentages, which would push everything else out of the log.
const TERRARIA: &str = r#"
set -eu
umask 077
port=$1
mkdir -p /data/Worlds /data/.jadro/home /tmp/jadro
mkfifo /tmp/jadro/console /tmp/jadro/log
exec 3<>/tmp/jadro/console
{ cat /data/.jadro/config; echo "port=$port"; } > /tmp/jadro/config
sed -u -e 's/.*\r\(.\)/\1/' -e '/[0-9]%\r*$/d' < /tmp/jadro/log 3>&- &
log=$!
pid=
stop() { [ -n "$pid" ] || exit 0; printf 'exit\n' >&3; }
trap stop TERM INT
cd /game
./TerrariaServer.bin.x86_64 -config /tmp/jadro/config <&3 3>&- > /tmp/jadro/log 2>&1 &
pid=$!
while :; do
    code=0
    wait "$pid" || code=$?
    kill -0 "$pid" 2>/dev/null || { wait "$log" || :; exit "$code"; }
done
"#;

/// The game writes beside its program and opens even its maps for writing, so each server gets a
/// folder of links to the shared copy, with own copies of the program and the maps' small files.
/// It takes commands only from a terminal, which `script` gives it. Mono asks that terminal where
/// the cursor is and loses commands until it gets an answer, so the filter for the log answers.
/// The port is in `Commands.dat`, with the server's other settings.
const UNTURNED: &str = r#"
set -eu
umask 077
own=/data/.jadro/tmp/game
rm -rf "$own"
mkdir -p "$own/Servers" "$own/Logs" "$own/Maps" /data/.jadro/home /data/.jadro/workshop /data/Workshop /tmp/jadro
[ -L /data/Workshop/Steam ] || { rm -rf /data/Workshop/Steam; ln -s ../.jadro/workshop /data/Workshop/Steam; }
for file in /game/*; do
    [ -e "$own/${file##*/}" ] || ln -s "$file" "$own/"
done
rm "$own/Unturned_Headless.x86_64"
cp /game/Unturned_Headless.x86_64 "$own/"
cp -rs /game/Maps/. "$own/Maps/"
(cd /game/Maps && find . -name '*.dat' -exec cp --remove-destination --parents -t "$own/Maps" {} +)
chmod -R u+w "$own/Maps"
ln -s /data "$own/Servers/jadro"
mkfifo /tmp/jadro/console /tmp/jadro/log
exec 3<>/tmp/jadro/console
perl -e '
    $| = 1; my $text = "";
    while (sysread(STDIN, my $new, 65536)) {
        $text .= $new;
        while ($text =~ s/\e\[6n//) { syswrite(STDERR, "\e[1;1R") }
        while ($text =~ s/^([^\n]*)\n//) {
            my $line = $1;
            $line =~ s/\e[\[(][0-9;?]*[A-Za-z]|\e[=>]|[\r\e]//g;
            last if $quiet;
            $quiet = 1 if $line =~ /^Memory Statistics:/;
            next if $quiet || $line =~ /^\s*$|^\s*"memorysetup|^Unloading |^Total: |^UnloadTime|^(WARNING|ERROR): Shader|^Shader .*fallback|^(Searched|Read|Loaded) \d+ of|^\/{20}/;
            print "$line\n";
        }
    }' < /tmp/jadro/log 2>&3 3>&- &
log=$!
pid=
stop() { [ -n "$pid" ] || exit 0; printf 'Shutdown\n' >&3; }
trap stop TERM INT
cd "$own"
export TERM=vt100 LD_LIBRARY_PATH=/game/linux64
script -qfec 'stty -echo cols 500; exec ./Unturned_Headless.x86_64 -batchmode -nographics +InternetServer/jadro' /dev/null <&3 3>&- > /tmp/jadro/log 2>&1 &
pid=$!
while :; do
    code=0
    wait "$pid" || code=$?
    kill -0 "$pid" 2>/dev/null || { wait "$log" || :; exit "$code"; }
done
"#;

/// Terraria's server isn't on Steam for everyone; its makers offer it on their own site.
const INSTALL_TERRARIA: &str = r#"
set -eu
to=$2
export DEBIAN_FRONTEND=noninteractive
cp -a /etc /tmp/etc; rm -f /tmp/etc/shadow* /tmp/etc/gshadow*
echo 'jadro:x:65532:65532::/data/.jadro/home:/usr/sbin/nologin' >> /tmp/etc/passwd
cp -a /tmp/etc/. /system/
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends ca-certificates curl unzip >/dev/null 2>/tmp/apt.log \
    || { tail -n 3 /tmp/apt.log >&2; exit 1; }
fail() { echo "terraria.org didn't deliver the game. Try again later" >&2; exit 1; }
site=https://terraria.org/api
file=$(curl -sSf --proto '=https' --retry 3 "$site/get/dedicated-servers-names" \
    | grep -o 'terraria-server-[0-9]*\.zip' | sort -V | tail -n 1) || fail
[ -n "$file" ] || fail
build=$(printf %s "$file" | tr -cd 0-9)
if [ "$(cat "$to/.jadro-build" 2>/dev/null || :)" != "build=$build" ]; then
    curl -sSf --proto '=https' --retry 3 -o /tmp/game.zip "$site/download/pc-dedicated-server/$file" || fail
    unzip -q /tmp/game.zip "$build/Linux/*" -d /tmp/new || fail
    [ -f "/tmp/new/$build/Linux/TerrariaServer.bin.x86_64" ] || fail
    find "$to" -mindepth 1 -delete
    cp -R "/tmp/new/$build/Linux/." "$to/"
    chmod -R a+rX "$to"; chmod 755 "$to/TerrariaServer.bin.x86_64"
    chown -hR 65532:65532 "$to"
    echo "build=$build" > "$to/.jadro-build"
fi
cat "$to/.jadro-build"
"#;

/// Runs as root in its own container, because apt needs it: Ubuntu's 32-bit runtime for SteamCMD,
/// SteamCMD from Valve, then the game `$1` into `$2`, and the libraries of the packages after that.
/// SteamCMD's first run often stops with "Missing configuration" while it updates itself, so it
/// gets three tries.
///
/// With packages, `/system` becomes the `/etc` of the game's servers: Valheim's crossplay needs
/// certificates, and crashes when its user isn't in `passwd`.
pub(crate) const INSTALL: &str = r#"
set -eu
app=$1; to=$2; shift 2
export DEBIAN_FRONTEND=noninteractive
libraries=/usr/lib/x86_64-linux-gnu
[ $# -eq 0 ] || { cp -a /etc /tmp/etc; rm -f /tmp/etc/shadow* /tmp/etc/gshadow*; }
ls "$libraries" > /tmp/before
dpkg --add-architecture i386
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends lib32gcc-s1 ca-certificates curl "$@" >/dev/null 2>/tmp/apt.log \
    || { tail -n 3 /tmp/apt.log >&2; exit 1; }
if [ $# -gt 0 ]; then
    new="$to/.jadro-lib.new"; rm -rf "$new"; mkdir "$new"
    for file in "$libraries"/*.so* "$libraries"/pulseaudio/*.so*; do
        [ -f "$file" ] || continue
        grep -qxF "${file##*/}" /tmp/before || cp -L "$file" "$new/"
    done
    rm -rf "$to/.jadro-lib"; mv "$new" "$to/.jadro-lib"
    echo 'jadro:x:65532:65532::/data/.jadro/home:/usr/sbin/nologin' >> /tmp/etc/passwd
    mkdir -p /tmp/etc/ssl/certs
    cp -L /etc/ssl/certs/ca-certificates.crt /tmp/etc/ssl/certs/
    cp -a /tmp/etc/. /system/
fi
mkdir -p /tmp/steamcmd && cd /tmp/steamcmd
curl -sSfL https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz | tar -xz
for try in 1 2 3; do
    if ./steamcmd.sh +force_install_dir "$to" +login anonymous +app_update "$app" validate +quit > /tmp/steamcmd.log 2>&1 \
        && grep -q "Success! App '$app'" /tmp/steamcmd.log; then
        # Each server's mods go to its own folder; the game itself is read-only for them.
        if [ "$app" = 380870 ]; then
            rm -rf "$to/steamapps/workshop"
            ln -s /data/.jadro/workshop "$to/steamapps/workshop"
        fi
        chown -hR 65532:65532 "$to"
        tail -n 3 /tmp/steamcmd.log
        # SteamCMD's last line has no end.
        echo
        sed -n 's/^[[:space:]]*"buildid"[[:space:]]*"\([0-9]*\)".*/build=\1/p' "$to/steamapps/appmanifest_$app.acf" | head -n 1 > "$to/.jadro-build"
        cat "$to/.jadro-build"
        exit 0
    fi
done
tail -n 20 /tmp/steamcmd.log
echo "Steam didn't deliver the game. Try again later" >&2
exit 1
"#;

fn copy(title: &Title) -> String {
    format!("jadro-steam-{}", title.id)
}
fn system(title: &Title) -> String {
    format!("{}-system", copy(title))
}

/// The games this Agent can host, for Core.
pub(crate) fn games() -> Vec<&'static str> {
    TITLES.iter().map(|t| t.id).collect()
}

fn build(output: &[u8]) -> Option<String> {
    let log = String::from_utf8_lossy(output);
    let line = log.lines().rev().find_map(|l| l.strip_prefix("build="))?;
    Some(line.trim().to_owned())
}

/// The build that is there, if the game was installed completely.
async fn installed(engine: &Engine, title: &Title, image: &str) -> Option<String> {
    let mount = format!("type=volume,src={},dst=/game,readonly", copy(title));
    for name in [copy(title), system(title)] {
        engine.get(&format!("/volumes/{name}")).await.ok()?;
    }
    let mut arguments = crate::host_ark::installer(&mount, image);
    arguments.push("cat /game/.jadro-build");
    let output = engine
        .run(&arguments, None, 4096, Duration::from_secs(60))
        .await
        .ok()?;
    build(&output)
}

/// Installs or updates a game. Its servers must be stopped: they run from this copy. With
/// `missing`, a copy that is there is left as it is.
pub(crate) async fn install(
    engine: &Engine,
    game: &str,
    image: &str,
    missing: bool,
) -> Reply<Value> {
    let title = title(game)?;
    if !official(image) {
        return Err(Fault::invalid("The installer's image is invalid"));
    }
    if missing && let Some(build) = installed(engine, title, image).await {
        return Ok(json!({"build": build}));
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
    for name in [copy(title), system(title)] {
        let body = json!({"Name":name,"Driver":"local","Labels":{"org.jadro.steam":title.id}});
        let made = engine.post("/volumes/create", Some(&body)).await?;
        if made["Labels"]["org.jadro.steam"] != title.id {
            return Err(Fault::conflict(
                "A volume with this name belongs to something else",
            ));
        }
    }
    let mount = format!("type=volume,src={},dst=/game", copy(title));
    let etc = format!("--mount=type=volume,src={},dst=/system", system(title));
    let mut arguments = crate::host_ark::installer(&mount, image);
    // SteamCMD exists for Intel processors only, and options come before the image.
    arguments.splice(2..2, ["--platform=linux/amd64", etc.as_str()]);
    arguments.extend([title.install, "install", title.app, "/game"]);
    arguments.extend(title.packages);
    let output = engine
        .run(&arguments, None, 64 * 1024, Duration::from_secs(4 * 3600))
        .await?;
    let build = build(&output)
        .ok_or_else(|| Fault::new(502, "The installer didn't say what it installed"))?;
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
    let (source, etc) = (copy(title), system(title));
    for name in [&source, &etc] {
        if engine.get(&format!("/volumes/{name}")).await.is_err() {
            return Err(Fault::conflict(format!(
                "Install {} on this machine first",
                title.name
            )));
        }
    }
    let name = container(&server.id);
    if let Some(old) = find(engine, &server.id).await? {
        if old["State"]["Running"] == true {
            return Err(Fault::conflict("Stop the server first"));
        }
        engine.delete(&format!("/containers/{name}")).await?;
    }
    let memory = server.memory_mb << 20;
    games.check_size(server.memory_mb)?;
    let ports = || {
        (server.port..server.port + title.ports)
            .map(|port| (format!("{port}/{}", title.protocol), port))
    };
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
        "Entrypoint": ["/bin/sh", "-c", title.entry, "jadro"],
        "Cmd": [server.port.to_string(), server.memory_mb.to_string()],
        "Env": ["HOME=/data/.jadro/home"],
        "StopSignal": title.signal, "StopTimeout": title.patience,
        "ExposedPorts": exposed,
        "HostConfig": {
            "PortBindings": bindings, "NetworkMode": name,
            "Mounts": [
                {"Type":"volume","Source":source,"Target":"/game","ReadOnly":true},
                {"Type":"volume","Source":etc,"Target":"/etc","ReadOnly":true},
                // Without NoCopy, Docker gives a folder that is still empty back to root.
                {"Type":"volume","Source":format!("{name}-data"),"Target":"/data",
                    "VolumeOptions":{"NoCopy":true}},
            ],
            "ReadonlyRootfs": true, "Tmpfs": {"/tmp":title.scratch},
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

/// Who plays, as far as a game's log tells.
#[derive(Clone, Debug, Default, PartialEq)]
struct Players {
    ready: bool,
    version: Option<String>,
    /// What players enter to join from anywhere, in Valheim with crossplay.
    code: Option<String>,
    /// Account and, once in the world, the character's name.
    people: Vec<(String, Option<String>)>,
}

impl Players {
    fn status(&self) -> Option<Value> {
        let here = self
            .people
            .iter()
            .filter_map(|(id, name)| Some((id, name.as_ref()?)));
        let sample: Vec<_> = here
            .map(|(id, name)| json!({"id":id,"name":name}))
            .collect();
        self.ready.then(|| {
            json!({"online":sample.len(),"max":null,"sample":sample,"version":self.version,
                "code":self.code})
        })
    }
}

/// Reads a line of Valheim's log. The server answers no questions while it isn't public.
fn valheim(players: &mut Players, line: &str) {
    // "12/22/2026 21:12:55: " comes before most lines.
    let text = match line.split_once(": ") {
        Some((time, rest)) if time.len() == 19 && time.as_bytes()[2] == b'/' => rest,
        _ => line,
    };
    let text = text.trim();
    if text == "Game server connected" {
        players.ready = true;
    } else if let Some(version) = text.strip_prefix("Valheim version: ") {
        let version = version.split(' ').next().unwrap_or(version);
        players.version = Some(version.trim_start_matches("l-").into());
    } else if let Some((_, code)) = text.split_once(" registered with join code ") {
        players.code = Some(code.chars().filter(char::is_ascii_digit).collect());
    } else if let Some((_, count)) = text.split_once(", now ")
        && text.contains(" that has join code ")
    {
        // Only this is certain about players who come through the relay.
        if count.starts_with("0 ") {
            players.people.clear();
        }
    } else if let Some(id) = text.strip_prefix("Got handshake from client ") {
        players.people.retain(|p| p.0 != id);
        players.people.push((id.into(), None));
    } else if let Some(rest) = text.strip_prefix("Got character ZDOID from ") {
        // It comes again after every death.
        let name = rest.rsplit_once(" : ").map_or(rest, |r| r.0).trim();
        if !players.people.iter().any(|p| p.1.as_deref() == Some(name))
            && let Some(person) = players.people.iter_mut().find(|p| p.1.is_none())
        {
            person.1 = Some(name.into());
        }
    } else if let Some(id) = text.strip_prefix("Closing socket ") {
        players.people.retain(|p| p.0 != id.trim());
    }
}

/// Reads a line of Project Zomboid's log, or of its `user` log.
fn zomboid(players: &mut Players, line: &str) {
    if line.ends_with("*** SERVER STARTED ****") {
        players.ready = true;
    } else if let Some((_, rest)) = line.split_once("> version=") {
        players.version = rest.split(' ').next().map(str::to_owned);
    } else if let Some(((id, name), come)) = visit(line) {
        players
            .people
            .retain(|p| p.0 != id || p.1.as_deref() != Some(name));
        if come {
            players.people.push((id.into(), Some(name.into())));
        }
    }
}

/// Reads a line of Terraria's console. Its prompt, a colon, may come before each line. Chat starts
/// with `<`, so nobody can write that somebody came.
fn terraria(players: &mut Players, line: &str) {
    let mut text = line.trim();
    while let Some(rest) = text.strip_prefix(':') {
        text = rest.trim_start();
    }
    if text.starts_with('<') {
        return;
    }
    if text == "Server started" {
        players.ready = true;
    } else if let Some(version) = text.strip_prefix("Terraria Server v") {
        players.version = Some(version.into());
    } else if let Some(name) = text.strip_suffix(" has joined.") {
        // Names are unique on a server.
        players.people.retain(|p| p.0 != name);
        players.people.push((name.into(), Some(name.into())));
    } else if let Some(name) = text.strip_suffix(" has left.") {
        players.people.retain(|p| p.0 != name);
    }
}

/// Reads a line of Unturned's console. Chat starts with where it was said, so nobody can write that
/// somebody came.
fn unturned(players: &mut Players, line: &str) {
    let line = line.trim();
    let person = |text: &str| {
        let (id, rest) = text.split_once(" Name: ")?;
        let name = rest.rsplit_once(" Character: ")?.1;
        let known = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
        known.then(|| (id.to_owned(), name.to_owned()))
    };
    if line == "Loading level: 100%" {
        players.ready = true;
    } else if let Some(rest) = line.strip_prefix("Game version: ") {
        players.version = rest.split(' ').next().map(str::to_owned);
    } else if let Some(code) = line.strip_prefix("Server Code: ") {
        players.code = Some(code.into());
    } else if let Some((id, name)) = line.strip_prefix("Connecting: PlayerID: ").and_then(person) {
        players.people.retain(|p| p.0 != id);
        players.people.push((id, Some(name)));
    } else if let Some((id, _)) = line
        .strip_prefix("Disconnecting: PlayerID: ")
        .and_then(person)
    {
        players.people.retain(|p| p.0 != id);
    }
}

/// `[22-12-26 22:01:11.123] 7656… "Freya" fully connected (1,2,0).`
fn visit(line: &str) -> Option<((&str, &str), bool)> {
    let text = line.strip_prefix('[')?.split_once("] ")?.1;
    let (id, rest) = text.split_once(" \"")?;
    let (name, what) = rest.rsplit_once("\" ")?;
    if id.contains(' ') || name.is_empty() {
        return None;
    }
    let come = match what {
        w if w.starts_with("fully connected") => true,
        w if w.starts_with("disconnected player") => false,
        _ => return None,
    };
    Some(((id, name), come))
}

struct Seen {
    /// The container and when it started: another start is another story.
    run: String,
    until: String,
    players: Players,
}

/// What the logs of running servers told so far.
#[derive(Default)]
pub(crate) struct Watched(Mutex<HashMap<String, Seen>>);

impl Watched {
    /// What `ping` answers for Minecraft, or None while the game still starts.
    pub(crate) async fn look(&self, engine: &Engine, game: &str, row: &Value) -> Option<Value> {
        let title = TITLES.iter().find(|t| t.id == game)?;
        let (id, started) = (row["Id"].as_str()?, row["State"]["StartedAt"].as_str()?);
        let run = format!("{id} {started}");
        let known = {
            let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
            all.remove(id).filter(|seen| seen.run == run)
        };
        let mut seen = known.unwrap_or_else(|| Seen {
            run,
            until: started.into(),
            players: Players::default(),
        });
        let arguments = [
            "container",
            "logs",
            "--timestamps",
            "--since",
            &seen.until,
            id,
        ];
        let log = engine
            .run(&arguments, None, 40 << 20, Duration::from_secs(15))
            .await;
        for line in String::from_utf8_lossy(&log.unwrap_or_default()).lines() {
            let Some((time, text)) = line.split_once(' ') else {
                continue;
            };
            // Docker gives the last line again.
            if time > seen.until.as_str() {
                (title.read)(&mut seen.players, text);
                seen.until = time.into();
            }
        }
        let status = seen.players.status();
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.insert(id.into(), seen);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[&str]) -> Players {
        let mut players = Players::default();
        for line in lines {
            valheim(&mut players, line);
        }
        players
    }

    #[test]
    fn valheims_log_says_who_plays() {
        let start = [
            "12/22/2026 21:12:55: Valheim version: l-1.0.32 (network version 42)",
            "12/22/2026 21:19:48: Opened Steam server",
        ];
        assert_eq!(read(&start).status(), None, "it still starts");
        let mut lines = start.to_vec();
        lines.extend([
            "12/22/2026 21:19:48: Game server connected",
            "12/22/2026 21:20:01: Got handshake from client 11",
            "12/22/2026 21:20:02: Got handshake from client 22",
            "12/22/2026 21:20:03: Peer 22 has wrong password",
            "12/22/2026 21:20:03: Closing socket 22",
            "12/22/2026 21:20:09: Got character ZDOID from Ragnar the : Red : 12345:1",
            "12/22/2026 21:25:09: Got character ZDOID from Ragnar the : Red : 0:0",
            "12/22/2026 21:26:00: Got handshake from client 33",
        ]);
        let status = read(&lines).status().unwrap();
        assert_eq!(status["online"], 1, "one is still connecting");
        assert_eq!(status["version"], "1.0.32");
        assert_eq!(
            status["sample"][0],
            json!({"id":"11","name":"Ragnar the : Red"})
        );
        lines.push("12/22/2026 21:30:00: Closing socket 11");
        assert_eq!(read(&lines).status().unwrap()["online"], 0);
    }

    #[test]
    fn crossplay_has_a_join_code() {
        let players = read(&[
            "12/22/2026 21:17:44: Game server connected",
            "12/22/2026 21:17:50: New session server \"A\" that has join code , now 0 player(s)",
            "12/22/2026 21:17:53: Session \"A\" registered with join code 646260",
            "12/22/2026 21:18:00: Got handshake from client playfab/AB",
            "12/22/2026 21:18:05: Got character ZDOID from Freya : 1:1",
        ]);
        assert_eq!(players.status().unwrap()["code"], "646260");
        assert_eq!(players.status().unwrap()["online"], 1);
        let mut players = players;
        valheim(
            &mut players,
            "Player connection lost server \"A\" that has join code 646260, now 0 player(s)",
        );
        assert_eq!(players.status().unwrap()["online"], 0);
    }

    #[test]
    fn zomboids_user_log_says_who_plays() {
        let mut players = Players::default();
        for line in [
            "LOG  : General      f:0 st:265,083,059> version=42.23.0 bda9fe80f6",
            "LOG  : Network      f:0 st:265,251,342> *** SERVER STARTED ****",
            "[22-12-26 22:01:11.123] 76561190000000001 \"Freya\" allowed to join.",
            "[22-12-26 22:01:12.123] 76561190000000001 \"Freya\" fully connected (1,2,0).",
            "[22-12-26 22:01:13.123] 76561190000000002 \"Red Axe\" fully connected (1,2,0).",
            "[22-12-26 22:01:14.123] 76561190000000001 \"Freya\" fully connected (1,2,0).",
        ] {
            zomboid(&mut players, line);
        }
        let status = players.status().unwrap();
        assert_eq!(
            (&status["online"], &status["version"]),
            (&json!(2), &json!("42.23.0"))
        );
        zomboid(
            &mut players,
            "[22-12-26 22:09:11.123] 76561190000000001 \"Freya\" disconnected player (1,2,0).",
        );
        let status = players.status().unwrap();
        assert_eq!(
            status["sample"],
            json!([{"id":"76561190000000002","name":"Red Axe"}])
        );
    }

    #[test]
    fn terrarias_console_says_who_plays() {
        let mut players = Players::default();
        for line in [
            "Terraria Server v1.4.6.2",
            "Listening on port 7777",
            ": Server started",
            "127.0.0.1:35922 is connecting...",
            "Olaf has joined.",
            ": : Freya B has joined.",
            "<Olaf> Loki has joined.",
            ": Olaf has left.",
        ] {
            terraria(&mut players, line);
        }
        assert_eq!(
            players.status().unwrap(),
            json!({"online":1,"max":null,"sample":[{"id":"Freya B","name":"Freya B"}],
                "version":"1.4.6.2","code":null})
        );
    }

    #[test]
    fn unturneds_console_says_who_plays() {
        let mut players = Players::default();
        for line in [
            "Game version: 3.26.3.17 Engine version: 2022.3.62f3",
            "Loading level: 90%",
            "Server Code: 90300000000000001",
        ] {
            unturned(&mut players, line);
        }
        assert_eq!(players.status(), None, "it still starts");
        for line in [
            "Loading level: 100%",
            "Connecting: PlayerID: 76561190000000001 Name: Olaf Character: Ola Character: Red",
            "Connecting: PlayerID: 76561190000000002 Name: Freya Character: Freya",
            "[World] Red [Olaf]: \"Disconnecting: PlayerID: 76561190000000002 Name: a Character: b\"",
            "Disconnecting: PlayerID: 76561190000000001 Name: Olaf Character: Ola Character: Red",
        ] {
            unturned(&mut players, line);
        }
        assert_eq!(
            players.status().unwrap(),
            json!({"online":1,"max":null,"sample":[{"id":"76561190000000002","name":"Freya"}],
                "version":"3.26.3.17","code":"90300000000000001"})
        );
    }

    #[test]
    fn the_build_is_found_behind_steams_colours() {
        assert_eq!(
            build(b"\x1b[0mOK\n\x1b[0m\nbuild=27032955\n").as_deref(),
            Some("27032955")
        );
        assert_eq!(build(b"nothing"), None);
    }
}
