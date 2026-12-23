//! playit.gg's agent, which brings players from the internet to the servers that are made public.
//!
//! One container per machine. It opens no port and has no way to the host's files; besides its own
//! network it joins only the networks of public servers and reaches each by its container's name.

use crate::{contract::valid_game, engine::Engine, host_games::container};
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

/// playit-agent 2.1.1.
const IMAGE: &str = "ghcr.io/playit-cloud/playit-agent@sha256:aa410c5bc0df8228d32c41adcd20572e9702ba08fcabf55b40aeafac5c1d0958";
const NAME: &str = "jadro-playit";
const LABEL: &str = "org.jadro.playit";

fn gone(result: Reply<Value>) -> Reply<()> {
    match result {
        Err(fault) if fault.status != 404 => Err(fault),
        _ => Ok(()),
    }
}

/// Playit's own container, only if it really is that.
async fn find(engine: &Engine) -> Reply<Option<Value>> {
    match engine.get(&format!("/containers/{NAME}/json")).await {
        Ok(details) if details["Config"]["Labels"][LABEL].is_string() => Ok(Some(details)),
        Ok(_) => Err(Fault::conflict(
            "A container named jadro-playit belongs to something else",
        )),
        Err(fault) if fault.status == 404 => Ok(None),
        Err(fault) => Err(fault),
    }
}

async fn remove(engine: &Engine) -> Reply<()> {
    // Docker refuses a second removal while the first still runs, so that is waited for.
    for _ in 0..20 {
        if find(engine).await?.is_none() {
            return Ok(());
        }
        let path = format!("/containers/{NAME}?force=true");
        match gone(engine.delete(&path).await) {
            Err(fault) if fault.status == 409 => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            done => return done,
        }
    }
    Err(Fault::conflict("Docker doesn't finish removing playit"))
}

/// Takes the agent off a server's network, so that network can be deleted.
pub(crate) async fn leave(engine: &Engine, network: &str) {
    let body = json!({"Container":NAME,"Force":true});
    let path = format!("/networks/{network}/disconnect");
    let _ = engine.post(&path, Some(&body)).await;
}

/// Makes it so that the agent runs with this key and reaches exactly these servers.
pub(crate) async fn run(engine: &Engine, secret: Option<&str>, games: &[String]) -> Reply<Value> {
    if !games.iter().all(|id| valid_game(id)) {
        return Err(Fault::invalid("The list of servers is invalid"));
    }
    let Some(secret) = secret else {
        remove(engine).await?;
        for path in [format!("/volumes/{NAME}"), format!("/networks/{NAME}")] {
            gone(engine.delete(&path).await)?;
        }
        return Ok(json!({"state":null,"joined":[]}));
    };
    // It goes into a file of the agent's own format.
    if !(16..=256).contains(&secret.len()) || !secret.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(Fault::invalid("playit's key is invalid"));
    }
    if games.is_empty() {
        remove(engine).await?;
        return Ok(json!({"state":null,"joined":[]}));
    }
    let print = jadro_common::digest(&format!("{IMAGE} {secret}"));
    let mut details = find(engine).await?;
    if details
        .as_ref()
        .is_some_and(|d| d["Config"]["Labels"][LABEL] != json!(print))
    {
        remove(engine).await?;
        details = None;
    }
    if details.is_none() {
        make(engine, secret, &print).await?;
    }
    let details = find(engine).await?.ok_or_else(Fault::internal)?;
    let mut joined: BTreeSet<String> = details["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flat_map(|n| n.keys().cloned())
        .collect();
    let wanted: BTreeSet<String> = games.iter().map(|id| container(id)).collect();
    for network in joined.clone() {
        if network != NAME && !wanted.contains(&network) {
            leave(engine, &network).await;
            joined.remove(&network);
        }
    }
    for network in wanted {
        if joined.contains(&network) {
            continue;
        }
        let path = format!("/networks/{network}/connect");
        match engine.post(&path, Some(&json!({"Container":NAME}))).await {
            Ok(_) => {
                joined.insert(network);
            }
            // The server isn't installed yet; the next round tries again.
            Err(fault) if fault.status == 404 => {}
            Err(fault) => return Err(fault),
        }
    }
    if details["State"]["Running"] != true {
        engine
            .post(&format!("/containers/{NAME}/start"), None)
            .await?;
    }
    joined.remove(NAME);
    let joined: Vec<_> = joined
        .iter()
        .filter_map(|n| n.strip_prefix("jadro-game-"))
        .collect();
    let state = find(engine).await?.map(|d| d["State"]["Status"].clone());
    Ok(json!({"state":state,"joined":joined}))
}

async fn make(engine: &Engine, secret: &str, print: &str) -> Reply<()> {
    let image = format!("/images/{IMAGE}/json");
    if engine.get(&image).await.is_err() {
        engine.pull(IMAGE, None).await?;
    }
    let labels = json!({LABEL: print});
    let volume = json!({"Name":NAME,"Driver":"local","Labels":{LABEL:""}});
    let made = engine.post("/volumes/create", Some(&volume)).await?;
    if !made["Labels"][LABEL].is_string() {
        return Err(Fault::conflict(
            "A volume named jadro-playit belongs to something else",
        ));
    }
    if engine.get(&format!("/networks/{NAME}")).await.is_err() {
        let body = json!({"Name":NAME,"Driver":"bridge","Labels":{LABEL:""}});
        engine.post("/networks/create", Some(&body)).await?;
    }
    // Through a pipe into a file: in the environment or the arguments, others could read it.
    let mount = format!("type=volume,src={NAME},dst=/var/lib/playit");
    engine
        .run(
            &[
                "run",
                "--rm",
                "-i",
                "--network=none",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--read-only",
                "--mount",
                &mount,
                "--entrypoint=/bin/sh",
                IMAGE,
                "-c",
                "umask 077; cat > /var/lib/playit/new && mv /var/lib/playit/new /var/lib/playit/playit.toml",
            ],
            Some(format!("secret_key = \"{secret}\"\n").as_bytes()),
            4096,
            Duration::from_secs(60),
        )
        .await?;
    let body = json!({
        // It gives its control socket to its own group, which only a member may do without rights.
        "Image": IMAGE, "User": "0:playit", "Labels": labels,
        "Entrypoint": ["/usr/local/bin/playitd"],
        "Cmd": ["--secret-path=/var/lib/playit/playit.toml", "--socket-path=/tmp/playit.sock", "--platform-docker"],
        "HostConfig": {
            "NetworkMode": NAME,
            "Mounts": [{"Type":"volume","Source":NAME,"Target":"/var/lib/playit"}],
            "ReadonlyRootfs": true, "Tmpfs": {"/tmp":"rw,noexec,nosuid,size=4m"},
            "CapDrop": ["ALL"], "SecurityOpt": ["no-new-privileges"],
            "Memory": 256 << 20, "MemorySwap": 256 << 20, "PidsLimit": 128,
            "RestartPolicy": {"Name":"unless-stopped"},
            "LogConfig": {"Type":"json-file","Config":{"max-size":"5m","max-file":"2"}},
        },
    });
    engine
        .post(&format!("/containers/create?name={NAME}"), Some(&body))
        .await
        .map(drop)
}
