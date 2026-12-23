//! Servers that anyone on the internet can join, through playit.gg.
//!
//! The owner approves Jadro on playit's site once per machine; Core gets that machine's key and
//! keeps it. From then on Core makes one tunnel for each server that is made public, removes it
//! when it isn't any more, and has the machine's Agent run playit's own program for exactly those
//! servers. No port is opened anywhere.

use crate::{Doc, Game, Games, lock, web::keep_secret};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use jadro_containers::contract::Call;
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    time::{Duration, Instant},
};

const NAME: &str = "jadro-";
const NO_ROOM: &str = "playit asks for Premium for this server. A free account has 4 ports: Minecraft and Terraria use 1, the other games 2";
/// How long an approval link stays open.
const PATIENCE: Duration = Duration::from_secs(900);
/// How long playit may take to show a tunnel that was just made.
const GRACE: Duration = Duration::from_secs(300);

#[derive(Default)]
pub struct Live {
    claims: HashMap<String, Claim>,
    machines: HashMap<String, Value>,
    /// Why a server has no address yet.
    notes: HashMap<String, String>,
    made: HashMap<String, Instant>,
}

struct Claim {
    code: String,
    state: &'static str,
    since: Instant,
}

/// What to do about one machine's tunnels.
#[derive(Debug, Default, PartialEq)]
struct Plan {
    /// Server and tunnel.
    keep: Vec<(String, String)>,
    create: Vec<String>,
    delete: Vec<String>,
}

/// What keeps a server from being opened to strangers, or would once it is open.
pub(crate) fn problem(doc: &Doc) -> Option<&'static str> {
    const PASSWORD: &str = "A server that is open to the internet needs a password";
    if let Some(own) = &doc.valheim {
        return own
            .crossplay
            .then_some("Players join a crossplay server with its code, so it needs no playit");
    }
    if let Some(own) = &doc.zomboid {
        return own.password.is_empty().then_some(PASSWORD);
    }
    if let Some(own) = &doc.terraria {
        return own.rules.password.is_empty().then_some(PASSWORD);
    }
    let own = doc.unturned.as_ref()?;
    if own.token.is_empty() {
        return Some(
            "Unturned only lets players join from the internet if the server has a login token. Add one under Game Settings",
        );
    }
    (own.rules.password.is_empty() && !own.rules.allowed_only).then_some(
        "A server that is open to the internet needs a password, or let in only allowed players",
    )
}

/// Whether a server that is open to strangers may be changed this way.
pub(crate) fn check_change(game: &Game, edit: impl FnOnce(&mut Doc)) -> Reply<()> {
    if !game.doc.playit {
        return Ok(());
    }
    let mut next = game.doc.clone();
    edit(&mut next);
    problem(&next).map_or(Ok(()), |problem| Err(Fault::conflict(problem)))
}

/// The kind of tunnel a game needs.
fn ports(game: &Game) -> Value {
    if game.is_zomboid() {
        // playit's own Zomboid tunnel is only on its site; it is the same pair of ports.
        return json!({"type":"custom-udp","details":2});
    }
    let kind = game.steam().map_or("minecraft-java", |t| t.id);
    json!({"type":"tunnel-type","details":kind})
}

/// Where playit's program finds the server: Docker's name for it, in the network they share.
fn origin(game: &Game) -> Value {
    let port = if game.steam().is_some() {
        game.port
    } else {
        25565
    };
    json!({"fields":[
        {"name":"local_ip","value":format!("jadro-game-{}", game.id)},
        {"name":"local_port","value":port.to_string()},
    ]})
}

/// Whether a tunnel still leads to the port the server had before.
fn astray(tunnel: &Value, game: &Game) -> bool {
    let port = |config: &Value| {
        let fields = config["fields"].as_array()?;
        let field = fields.iter().find(|f| f["name"] == "local_port")?;
        field["value"].as_str().map(str::to_owned)
    };
    port(&tunnel["agent_config"]).is_some_and(|now| Some(now) != port(&origin(game)))
}

/// These games look names up badly or not at all, so players get the number behind the name. One
/// of several numbers stays as long as it is valid.
async fn numeric(text: &str, before: Option<&str>) -> Result<String, String> {
    let found = tokio::net::lookup_host(text).await;
    let mut all: Vec<String> = found
        .into_iter()
        .flatten()
        .filter(std::net::SocketAddr::is_ipv4)
        .map(|a| a.to_string())
        .collect();
    all.sort();
    match before.filter(|b| all.iter().any(|a| a == b)) {
        Some(before) => Ok(before.to_owned()),
        None => all
            .into_iter()
            .next()
            .ok_or_else(|| "Jadro is looking up the address".into()),
    }
}

pub(crate) fn public_port(doc: &Doc) -> Option<u16> {
    doc.public_address
        .as_ref()?
        .rsplit_once(':')?
        .1
        .parse()
        .ok()
}

fn tunnels(data: &Value) -> impl Iterator<Item = &Value> {
    ["tunnels", "pending"]
        .into_iter()
        .flat_map(|key| data[key].as_array().into_iter().flatten())
}

/// `wanted` are public servers with the tunnel each has, and whether that one is brand new.
/// Only tunnels that carry Jadro's own names are ever removed.
fn plan(data: &Value, wanted: &[(String, Option<String>, bool)]) -> Plan {
    let mut plan = Plan::default();
    for (id, known, fresh) in wanted {
        let mine = |t: &&Value| t["name"] == json!(format!("{NAME}{id}"));
        let exact = known
            .as_ref()
            .and_then(|known| tunnels(data).find(|t| t["id"] == json!(known)));
        let found = exact.or_else(|| tunnels(data).find(mine));
        match found.and_then(|t| t["id"].as_str()) {
            Some(tunnel) => plan.keep.push((id.clone(), tunnel.to_owned())),
            None if *fresh => {}
            None => plan.create.push(id.clone()),
        }
    }
    for tunnel in tunnels(data) {
        let (Some(id), Some(name)) = (tunnel["id"].as_str(), tunnel["name"].as_str()) else {
            continue;
        };
        let ours = name
            .strip_prefix(NAME)
            .is_some_and(|rest| rest.len() == 12 && rest.bytes().all(|b| b.is_ascii_hexdigit()));
        let kept = plan.keep.iter().any(|k| k.1 == id);
        if ours && !kept {
            plan.delete.push(id.to_owned());
        }
    }
    plan
}

/// The address players type, once the tunnel has one, or why it has none.
fn address(data: &Value, tunnel: &str) -> Result<String, String> {
    let row = tunnels(data).find(|t| t["id"] == json!(tunnel));
    let Some(row) = row else {
        return Err("playit is making the address".into());
    };
    if let Some(reason) = row["disabled_reason"].as_str() {
        return Err(match reason {
            "requires-premium" => "playit asks for Premium for this tunnel".into(),
            "over-port-limit" => NO_ROOM.into(),
            other => format!("playit turned this tunnel off ({other})"),
        });
    }
    match row["display_address"].as_str() {
        Some(text) if crate::servers::valid_public_address(text) => Ok(text.to_ascii_lowercase()),
        _ => Err("playit is making the address".into()),
    }
}

/// playit's reasons in plain words. They come as a word, or as an object with one key.
fn reason(fault: &Value) -> String {
    let word = fault
        .as_str()
        .or_else(|| fault["message"].as_str())
        .or_else(|| fault.as_object()?.keys().next().map(String::as_str))
        .unwrap_or("unknown");
    match word {
        "RequiresVerifiedAccount" | "EmailMustBeVerified" | "GuestAccountNotAllowed" => {
            "Confirm your email address on playit.gg first".into()
        }
        "RequiresPlayitPremium" | "RegionRequiresPlayitPremium" => NO_ROOM.into(),
        "AgentVersionTooOld" => "playit wants a newer version. Update Jadro".into(),
        "InvalidAgentKey" | "NoLongerValid" | "AuthRequired" | "AccountDoesNotExist" => {
            "playit no longer accepts this connection. Disconnect playit and connect it again"
                .into()
        }
        other => format!("playit refused ({other})"),
    }
}

impl Games {
    fn playit_file(&self) -> PathBuf {
        self.root.join("playit.json")
    }
    /// Each connected machine's key.
    async fn playit_keys(&self) -> Reply<BTreeMap<String, String>> {
        match tokio::fs::read(self.playit_file()).await {
            Ok(text) => serde_json::from_slice(&text).map_err(|_| Fault::internal()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(_) => Err(Fault::internal()),
        }
    }
    async fn keep_playit_key(&self, machine: &str, key: Option<String>) -> Reply<()> {
        let _writing = self.writing.lock().await;
        let mut keys = self.playit_keys().await?;
        match key {
            Some(key) => keys.insert(machine.to_owned(), key),
            None => keys.remove(machine),
        };
        let text = serde_json::to_vec(&keys).map_err(|_| Fault::internal())?;
        keep_secret(&self.playit_file(), &text).await
    }
    pub(crate) async fn playit_connected(&self, machine: &str) -> Reply<bool> {
        Ok(self.playit_keys().await?.contains_key(machine))
    }

    async fn playit_call(&self, path: &str, key: Option<&str>, body: &Value) -> Reply<Value> {
        self.web
            .playit(path, key, body)
            .await?
            .map_err(|fault| Fault::conflict(reason(&fault)))
    }

    /// How a public server is doing, for clients.
    pub(crate) fn playit_state(&self, game: &Game) -> Value {
        if !game.doc.playit {
            return Value::Null;
        }
        let ready = game.doc.public_address.is_some();
        let mut note = lock(&self.playit).notes.get(&game.id).cloned();
        if note.is_none()
            && game.is_zomboid()
            && public_port(&game.doc).is_some_and(|p| p != game.port)
        {
            // The game tells players its own port, so it has to be the public one.
            note = Some(if self.running(game) {
                "Restart the server, so that it uses its public port".into()
            } else {
                "The server takes over its public port when it starts".into()
            });
        }
        json!({"state":if ready && note.is_none() { "ready" } else { "waiting" },"detail":note})
    }

    /// Brings one machine's tunnels, addresses and program in line with its public servers.
    async fn playit_round(&self, machine: &str, key: &str) -> Reply<()> {
        // The list first: without it, nothing may be taken for unwanted.
        let games: Vec<Game> = self
            .load(None, false)
            .await?
            .into_iter()
            .filter(|g| g.machine == machine && g.doc.playit)
            .collect();
        let rundata = "/v1/agents/rundata";
        let mut data = self.playit_call(rundata, Some(key), &json!({})).await?;
        let wanted: Vec<_> = {
            let mut live = lock(&self.playit);
            live.made.retain(|_, at| at.elapsed() < GRACE);
            games
                .iter()
                .map(|g| {
                    // Without a tunnel on record it was switched off meanwhile.
                    let fresh = g.doc.tunnel.is_some() && live.made.contains_key(&g.id);
                    (g.id.clone(), g.doc.tunnel.clone(), fresh)
                })
                .collect()
        };
        let todo = plan(&data, &wanted);
        for tunnel in &todo.delete {
            let body = json!({"tunnel_id":tunnel});
            self.playit_call("/tunnels/delete", Some(key), &body)
                .await?;
        }
        for (id, tunnel) in &todo.keep {
            if games
                .iter()
                .any(|g| g.id == *id && g.doc.tunnel.as_ref() != Some(tunnel))
            {
                self.change(id, |g| g.doc.tunnel = Some(tunnel.clone()))
                    .await?;
            }
            let row = tunnels(&data).find(|t| t["id"] == json!(tunnel));
            let game = games.iter().find(|g| g.id == *id);
            if let (Some(row), Some(game)) = (row, game)
                && astray(row, game)
            {
                let body =
                    json!({"tunnel_id":tunnel,"new_agent_id":null,"new_config":origin(game)});
                self.playit_call("/v1/tunnels/config", Some(key), &body)
                    .await?;
            }
        }
        for id in &todo.create {
            let Some(game) = games.iter().find(|g| g.id == *id) else {
                continue;
            };
            let body = json!({
                "ports":ports(game),
                "origin":{"type":"agent","data":{"agent_id":null,"config":origin(game)}},
                "enabled":true,"alloc":null,"name":format!("{NAME}{id}"),"firewall_id":null,
            });
            match self
                .playit_call("/v1/tunnels/create", Some(key), &body)
                .await
            {
                Ok(made) => {
                    let tunnel = made["id"].as_str().map(str::to_owned);
                    lock(&self.playit).made.insert(id.clone(), Instant::now());
                    self.change(id, |g| g.doc.tunnel = tunnel).await?;
                }
                Err(fault) => {
                    lock(&self.playit).notes.insert(id.clone(), fault.message);
                    self.changed(id);
                }
            }
        }
        if !todo.create.is_empty() {
            data = self.playit_call(rundata, Some(key), &json!({})).await?;
        }
        for game in self.load(None, false).await? {
            let Some(tunnel) = game
                .doc
                .tunnel
                .as_ref()
                .filter(|_| game.machine == machine && game.doc.playit)
            else {
                continue;
            };
            let mut found = address(&data, tunnel);
            if game.steam().is_some_and(|t| t.udp)
                && let Ok(text) = &found
            {
                found = numeric(text, game.doc.public_address.as_deref()).await;
            }
            let note = found.as_ref().err().cloned();
            let before = {
                let mut live = lock(&self.playit);
                match note.clone() {
                    Some(note) => live.notes.insert(game.id.clone(), note),
                    None => live.notes.remove(&game.id),
                }
            };
            let found = found.ok();
            if game.doc.public_address != found {
                self.change(&game.id, |g| {
                    if g.doc.playit {
                        g.doc.public_address = found;
                    }
                })
                .await?;
            } else if before != note {
                self.changed(&game.id);
            }
        }
        let call = Call::Playit {
            secret: Some(key.to_owned()),
            games: games.iter().map(|g| g.id.clone()).collect(),
        };
        let run: Value = self
            .hub
            .ask(machine, &call, Duration::from_secs(300))
            .await?;
        let notices: Vec<_> = data["notices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["message"].as_str())
            .collect();
        lock(&self.playit).machines.insert(
            machine.to_owned(),
            json!({
                "program":run["state"],"premium":data["permissions"]["has_premium"],
                "verified":data["permissions"]["account_status"] == "verified","notices":notices,
                "tunnels":data["tunnels"].as_array().map_or(0, Vec::len),"error":null,
            }),
        );
        Ok(())
    }

    async fn playit_rounds(&self) -> bool {
        let Ok(keys) = self.playit_keys().await else {
            return false;
        };
        for (machine, key) in keys {
            let Err(fault) = self.playit_round(&machine, &key).await else {
                continue;
            };
            let mut live = lock(&self.playit);
            let known = live.machines.entry(machine).or_insert_with(|| json!({}));
            known["error"] = json!(fault.message);
        }
        !lock(&self.playit).notes.is_empty()
    }

    /// Before a start: gives Zomboid the public port as its own. The game tells players which port
    /// to use, and that has to be the one they reach it by.
    pub(crate) async fn take_public_port(&self, game: Game) -> Reply<Game> {
        let port = public_port(&game.doc).filter(|p| *p != game.port && *p >= 1024);
        let (Some(port), Some(title)) = (port, game.steam()) else {
            return Ok(game);
        };
        if !game.is_zomboid() || !game.doc.playit || self.running(&game) {
            return Ok(game);
        }
        if let Err(fault) = self
            .check_steam_port(title, &game.machine, &game.id, port)
            .await
        {
            tracing::warn!(error = %fault.message, "a server can't take its public port");
            return Ok(game);
        }
        let next = self.change(&game.id, |g| g.port = port).await?;
        self.make_steam(&next).await?;
        self.playit_poke.notify_one();
        Ok(next)
    }

    pub(crate) async fn keep_playit(self) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            let waiting = self.playit_rounds().await;
            let pause = Duration::from_secs(if waiting { 10 } else { 60 });
            // A change made meanwhile is seen at once.
            let _ = tokio::time::timeout(pause, self.playit_poke.notified()).await;
        }
    }

    /// Waits for the owner's approval on playit's site, then keeps the key.
    async fn await_approval(self, machine: String, code: String) {
        let outcome = loop {
            let current = lock(&self.playit)
                .claims
                .get(&machine)
                .map(|c| (c.code == code, c.since.elapsed()));
            match current {
                Some((true, age)) if age < PATIENCE => {}
                Some((true, _)) => break "expired",
                // Another link was asked for, or it was called off.
                _ => return,
            }
            let setup = json!({"code":code,"agent_type":"self-managed","version":"jadro 0.1"});
            match self.playit_call("/claim/setup", None, &setup).await {
                Ok(answer) if answer == "UserAccepted" => {
                    let body = json!({"code":code});
                    let key = self.playit_call("/claim/exchange", None, &body).await;
                    let key = key
                        .ok()
                        .and_then(|k| k["secret_key"].as_str().map(str::to_owned));
                    if let Some(key) = key {
                        match self.keep_playit_key(&machine, Some(key)).await {
                            Ok(()) => break "connected",
                            Err(_) => break "failed",
                        }
                    }
                }
                Ok(answer) if answer == "UserRejected" => break "rejected",
                // Also a moment without internet.
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        };
        {
            let mut live = lock(&self.playit);
            if outcome == "connected" {
                live.claims.remove(&machine);
            } else if let Some(claim) = live.claims.get_mut(&machine) {
                claim.state = outcome;
            }
        }
        self.playit_poke.notify_one();
    }
}

pub fn routes(router: Router<Games>) -> Router<Games> {
    router.route("/v1/games/playit", get(show)).route(
        "/v1/games/playit/{machine}",
        post(connect).delete(disconnect),
    )
}

async fn show(State(games): State<Games>, headers: HeaderMap) -> Reply<Json<Value>> {
    games.identity.admin(&headers).await?;
    let keys = games.playit_keys().await?;
    let public = games.load(None, false).await?;
    let machines: Vec<_> = games.offers().await?.into_keys().collect();
    let live = lock(&games.playit);
    let items: Vec<_> = machines
        .into_iter()
        .map(|id| {
            let claim = live.claims.get(&id);
            let connected = keys.contains_key(&id);
            let state = match claim {
                Some(claim) => claim.state,
                None if connected => "connected",
                None => "off",
            };
            let url = claim
                .filter(|c| c.state == "waiting")
                .map(|c| format!("https://playit.gg/claim/{}", c.code));
            let servers = public.iter().filter(|g| g.machine == id && g.doc.playit);
            json!({"machine_id":id,"state":state,"url":url,"servers":servers.count(),
                "status":connected.then(|| live.machines.get(&id)).flatten()})
        })
        .collect();
    Ok(Json(json!({"items":items})))
}

/// Starts connecting a machine: the answer has the link to approve.
async fn connect(
    State(games): State<Games>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    if !games.offers().await?.contains_key(&machine) {
        return Err(Fault::invalid("This machine doesn't host games"));
    }
    if games.playit_connected(&machine).await? {
        return Err(Fault::conflict("playit is already connected"));
    }
    let code = jadro_common::token()[..10].to_owned();
    // The link only works once playit knows the code.
    let setup = json!({"code":code,"agent_type":"self-managed","version":"jadro 0.1"});
    games.playit_call("/claim/setup", None, &setup).await?;
    let claim = Claim {
        code: code.clone(),
        state: "waiting",
        since: Instant::now(),
    };
    lock(&games.playit).claims.insert(machine.clone(), claim);
    games
        .record(&actor, "games.playit.connect", &machine)
        .await?;
    tokio::spawn(games.clone().await_approval(machine, code.clone()));
    let url = format!("https://playit.gg/claim/{code}");
    Ok((StatusCode::ACCEPTED, Json(json!({"url":url}))))
}

/// Forgets the key. Its tunnels go first, so no address is left behind that leads nowhere.
async fn disconnect(
    State(games): State<Games>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    lock(&games.playit).claims.remove(&machine);
    let Some(key) = games.playit_keys().await?.remove(&machine) else {
        return Ok(StatusCode::NO_CONTENT);
    };
    let stop = Call::Playit {
        secret: None,
        games: Vec::new(),
    };
    games
        .hub
        .ask::<Value>(&machine, &stop, Duration::from_secs(120))
        .await?;
    games.keep_playit_key(&machine, None).await?;
    for game in games.load(None, false).await? {
        if game.machine == machine && game.doc.playit {
            games
                .change(&game.id, |g| {
                    g.doc.playit = false;
                    g.doc.tunnel = None;
                    g.doc.public_address = None;
                })
                .await?;
        }
    }
    let nothing = json!({});
    let rundata = games.playit_call("/v1/agents/rundata", Some(&key), &nothing);
    if let Ok(data) = rundata.await {
        for tunnel in plan(&data, &[]).delete {
            let body = json!({"tunnel_id":tunnel});
            let _ = games
                .playit_call("/tunnels/delete", Some(&key), &body)
                .await;
        }
    }
    lock(&games.playit).machines.remove(&machine);
    games
        .record(&actor, "games.playit.disconnect", &machine)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> Value {
        json!({"tunnels":[
            {"id":"t1","name":"jadro-aaaaaaaaaaaa","display_address":"One.joinmc.link","disabled_reason":null},
            {"id":"t2","name":"jadro-bbbbbbbbbbbb","display_address":"two.gl.ply.gg:4711","disabled_reason":"over-port-limit"},
            {"id":"t3","name":"my own tunnel","display_address":"x.ply.gg:1"},
            {"id":"t4","name":"jadro-aaaaaaaaaaaa","display_address":"old.joinmc.link"}],
            "pending":[{"id":"t5","name":"jadro-cccccccccccc","status_msg":"pending"}]})
    }

    #[test]
    fn plans_only_touch_jadros_own_tunnels() {
        let want = |id: &str, tunnel: Option<&str>, fresh| {
            (id.repeat(12), tunnel.map(str::to_owned), fresh)
        };
        let wanted = [
            want("a", Some("t1"), false),
            // Its record was lost, so it is found by name.
            want("c", None, false),
            want("d", None, false),
            // Made a moment ago and not listed yet: no second one.
            want("e", Some("t9"), true),
        ];
        let plan = plan(&data(), &wanted);
        let kept = |id: &str, t: &str| (id.repeat(12), t.to_owned());
        assert_eq!(plan.keep, [kept("a", "t1"), kept("c", "t5")]);
        assert_eq!(plan.create, ["d".repeat(12)]);
        assert_eq!(plan.delete, ["t2", "t4"]);
        assert_eq!(super::plan(&data(), &[]).delete, ["t1", "t2", "t4", "t5"]);
    }

    #[test]
    fn addresses_come_only_from_working_tunnels() {
        assert_eq!(address(&data(), "t1").unwrap(), "one.joinmc.link");
        assert!(address(&data(), "t2").unwrap_err().contains("4 ports"));
        assert!(address(&data(), "t5").unwrap_err().contains("making"));
        assert!(address(&data(), "t9").unwrap_err().contains("making"));
    }

    fn game(kind: &str, port: u16) -> Game {
        Game {
            id: "a".repeat(12),
            machine: String::new(),
            name: String::new(),
            port,
            revision: 1,
            doc: Doc {
                kind: kind.into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn each_game_gets_its_tunnel() {
        assert_eq!(ports(&game("paper", 25570))["details"], "minecraft-java");
        assert_eq!(ports(&game("terraria", 7777))["details"], "terraria");
        assert_eq!(ports(&game("zomboid", 16261))["type"], "custom-udp");
        assert_eq!(origin(&game("paper", 25570))["fields"][1]["value"], "25565");
        let own = game("unturned", 27015);
        let tunnel = json!({"agent_config":origin(&own)});
        assert!(!astray(&tunnel, &own) && !astray(&json!({}), &own));
        assert!(astray(&tunnel, &game("unturned", 27017)));
    }

    #[test]
    fn strangers_need_a_password() {
        let mut doc = Doc {
            terraria: Some(Default::default()),
            ..Default::default()
        };
        assert!(problem(&doc).unwrap().contains("password"));
        doc.terraria.as_mut().unwrap().rules.password = "deep".into();
        assert!(problem(&doc).is_none());
        doc = Doc {
            unturned: Some(Default::default()),
            ..Default::default()
        };
        assert!(problem(&doc).unwrap().contains("login token"));
        doc.unturned.as_mut().unwrap().token = "A".repeat(32);
        assert!(problem(&doc).unwrap().contains("allowed"));
        doc.unturned.as_mut().unwrap().rules.allowed_only = true;
        assert!(problem(&doc).is_none());
        doc = Doc {
            valheim: Some(crate::valheim::Valheim {
                crossplay: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(problem(&doc).unwrap().contains("code"));
    }

    #[tokio::test]
    async fn an_address_becomes_a_number_and_stays() {
        assert_eq!(
            numeric("localhost:41000", None).await.unwrap(),
            "127.0.0.1:41000"
        );
        assert_eq!(
            numeric("127.0.0.1:41000", Some("9.9.9.9:41000"))
                .await
                .unwrap(),
            "127.0.0.1:41000"
        );
    }

    #[test]
    fn reasons_are_plain() {
        assert!(reason(&json!("RequiresVerifiedAccount")).contains("email"));
        assert!(reason(&json!({"InvalidTunnelConfig":{}})).contains("InvalidTunnelConfig"));
        assert!(reason(&json!({"type":"auth","message":"InvalidAgentKey"})).contains("no longer"));
    }
}
