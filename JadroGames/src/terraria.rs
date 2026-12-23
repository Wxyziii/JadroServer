//! Terraria. Its server isn't from Steam, but runs like the games that are: from one copy per
//! machine. Its settings are a file it reads at the start, and it takes commands on its console.
//!
//! A ban in the game blocks an address. Behind rootless Docker all players have the same one, so
//! the game's own ban would keep everybody out. Jadro keeps a list of names instead and kicks them.

use crate::{
    Doc, Game, Games, lock,
    steam::{self, Place},
};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const KIND: &str = "terraria";
const WORLDS: &str = "Worlds";

/// Special seeds. They count when a world is made.
const SECRETS: [&str; 8] = [
    "celebration",
    "theconstant",
    "notthebees",
    "notraps",
    "fortheworthy",
    "remix",
    "drunk",
    "zenith",
];
/// The powers of Journey mode: 0 for nobody, 1 for the host, 2 for everybody. A server has no host.
const POWERS: [&str; 15] = [
    "time_setfrozen",
    "time_setdawn",
    "time_setnoon",
    "time_setdusk",
    "time_setmidnight",
    "time_setspeed",
    "godmode",
    "wind_setstrength",
    "wind_setfrozen",
    "rain_setstrength",
    "rain_setfrozen",
    "increaseplacementrange",
    "setdifficulty",
    "biomespread_setfrozen",
    "setspawnrate",
];
const LANGUAGES: [&str; 12] = [
    "en-US", "de-DE", "it-IT", "fr-FR", "es-ES", "ru-RU", "zh-Hans", "pt-BR", "pl-PL", "ja-JP",
    "ko-KR", "zh-Hant",
];

/// How a world is made. It means nothing once the world is there.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Making {
    /// 1 small, 2 medium, 3 large.
    pub size: u8,
    /// 0 classic, 1 expert, 2 master, 3 journey.
    pub difficulty: u8,
    pub seed: String,
    pub secrets: BTreeSet<String>,
}
impl Default for Making {
    fn default() -> Self {
        Self {
            size: 2,
            difficulty: 0,
            seed: String::new(),
            secrets: BTreeSet::new(),
        }
    }
}
impl Making {
    fn check(&self) -> Reply<()> {
        if !(1..=3).contains(&self.size)
            || self.difficulty > 3
            || !line(&self.seed, 60)
            || !self.secrets.iter().all(|s| SECRETS.contains(&s.as_str()))
        {
            return Err(Fault::invalid("The new world's settings are invalid"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Rules {
    /// Empty lets everybody in who reaches the server.
    pub password: String,
    pub max_players: u32,
    pub motd: String,
    /// The game's own protection against cheating.
    pub secure: bool,
    pub language: String,
    /// Sends enemies' positions more often the lower it is; 0 is off.
    pub npcstream: u16,
    /// Powers of Journey mode that nobody may use.
    pub locked: BTreeSet<String>,
}
impl Default for Rules {
    fn default() -> Self {
        Self {
            password: String::new(),
            max_players: 8,
            motd: String::new(),
            secure: true,
            language: "en-US".into(),
            npcstream: 60,
            locked: BTreeSet::new(),
        }
    }
}
impl Rules {
    fn check(&self) -> Reply<()> {
        if !line(&self.password, 64) {
            return Err(Fault::invalid(
                "The password can have at most 64 characters, without spaces at its ends",
            ));
        }
        if !(1..=255).contains(&self.max_players) {
            return Err(Fault::invalid("Between 1 and 255 players can join"));
        }
        if !line(&self.motd, 200) {
            return Err(Fault::invalid(
                "The welcome message can have at most 200 characters",
            ));
        }
        if !LANGUAGES.contains(&self.language.as_str())
            || self.npcstream > 1000
            || !self.locked.iter().all(|p| POWERS.contains(&p.as_str()))
        {
            return Err(Fault::invalid("The game's settings are invalid"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Terraria {
    pub rules: Rules,
    pub making: Making,
    /// Who was here before.
    pub names: BTreeSet<String>,
    /// Kicked as soon as they come.
    pub banned: BTreeSet<String>,
}

#[derive(Deserialize)]
pub struct Draft {
    name: String,
    machine_id: String,
    memory_bytes: u64,
    port: Option<u16>,
    networks: Vec<String>,
    /// Anyone on the internet can join through playit, on top of the network.
    #[serde(default)]
    playit: bool,
    world: String,
    #[serde(default)]
    making: Making,
    #[serde(default)]
    rules: Rules,
}

#[derive(Deserialize)]
pub struct Change {
    revision: i64,
    rules: Rules,
}

#[derive(Deserialize)]
pub struct NewWorld {
    name: String,
    #[serde(flatten)]
    making: Making,
}

/// One line of the settings file; the game trims nothing and knows no quotes.
fn line(text: &str, most: usize) -> bool {
    text.chars().count() <= most && !text.chars().any(char::is_control) && text.trim() == text
}

fn world_name(name: &str) -> bool {
    (1..=27).contains(&name.chars().count())
        && name.trim() == name
        && !name.starts_with(['.', '-'])
        && !name.ends_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.' | '\''))
}

fn player(name: &str) -> bool {
    !name.is_empty() && line(name, 20)
}

fn config(game: &Game) -> String {
    let own = game.doc.terraria.clone().unwrap_or_default();
    let (rules, making) = (&own.rules, &own.making);
    let world = &game.doc.world;
    let mut text = format!(
        "world=/data/{WORLDS}/{world}.wld\nworldname={world}\nautocreate={}\ndifficulty={}\n\
         maxplayers={}\nsecure={}\nlanguage={}\nnpcstream={}\nupnp=0\nworldrollbackstokeep=2\n\
         banlist=/tmp/jadro/banlist.txt\n",
        making.size,
        making.difficulty,
        rules.max_players,
        u8::from(rules.secure),
        rules.language,
        rules.npcstream,
    );
    for (key, value) in [
        ("seed", &making.seed),
        ("password", &rules.password),
        ("motd", &rules.motd),
    ] {
        if !value.is_empty() {
            text += &format!("{key}={value}\n");
        }
    }
    for secret in &making.secrets {
        text += &format!("seed_{secret}=1\n");
    }
    for power in POWERS {
        let who = if rules.locked.contains(power) { 0 } else { 2 };
        text += &format!("journeypermission_{power}={who}\n");
    }
    text
}

/// The game's own ban would keep everybody out.
pub(crate) fn check_command(text: &str) -> Reply<()> {
    let first = text.split_whitespace().next().unwrap_or_default();
    if first.eq_ignore_ascii_case("ban") {
        return Err(Fault::conflict(
            "Terraria's own ban would keep every player out, because the server sees them all under one address. Ban the name under Players instead",
        ));
    }
    if first.eq_ignore_ascii_case("exit-nosave") || first.eq_ignore_ascii_case("exit") {
        return Err(Fault::conflict("Use Stop, which saves the world first"));
    }
    Ok(())
}

impl Game {
    pub fn is_terraria(&self) -> bool {
        self.doc.kind == KIND
    }
}

impl Games {
    pub(crate) async fn create_terraria(&self, draft: Draft) -> Reply<Game> {
        let name = steam::check_name(&draft.name)?;
        draft.rules.check()?;
        draft.making.check()?;
        if !world_name(&draft.world) {
            return Err(Fault::invalid("Give the world a plain name"));
        }
        let place = Place {
            machine: draft.machine_id,
            memory_bytes: draft.memory_bytes,
            port: draft.port,
            networks: draft.networks,
        };
        let doc = Doc {
            playit: draft.playit,
            world: draft.world,
            max_players: draft.rules.max_players,
            motd: draft.rules.motd.clone(),
            terraria: Some(Terraria {
                rules: draft.rules,
                making: draft.making,
                ..Default::default()
            }),
            ..Default::default()
        };
        let title = steam::title(KIND).ok_or_else(Fault::internal)?;
        self.create_steam(title, name, place, doc).await
    }

    pub(crate) async fn ready_terraria(&self, game: &Game) -> Reply<()> {
        self.write(game, ".jadro/config", config(game).as_bytes())
            .await
    }

    pub(crate) fn terraria_options() -> Value {
        json!({"secrets":SECRETS,"powers":POWERS,"languages":LANGUAGES})
    }

    pub(crate) fn terraria_settings(&self, game: &Game) -> Value {
        let own = game.doc.terraria.clone().unwrap_or_default();
        json!({"revision":game.revision,"world":game.doc.world,"rules":own.rules,
            "options":Self::terraria_options()})
    }

    /// They count from the next start.
    pub(crate) async fn set_terraria(&self, game: &Game, change: Change) -> Reply<Game> {
        if change.revision != game.revision {
            return Err(Fault::conflict(
                "The server changed meanwhile. Reload and try again",
            ));
        }
        change.rules.check()?;
        crate::playit::check_change(game, |doc| {
            let rules = &mut doc.terraria.get_or_insert_default().rules;
            rules.password.clone_from(&change.rules.password);
        })?;
        self.change(&game.id, |g| {
            g.doc.max_players = change.rules.max_players;
            g.doc.motd = change.rules.motd.clone();
            g.doc.terraria.get_or_insert_default().rules = change.rules;
        })
        .await
    }

    /// The next start makes it. The world before stays.
    pub(crate) async fn new_terraria_world(&self, game: &Game, new: NewWorld) -> Reply<Game> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        new.making.check()?;
        if !world_name(&new.name) {
            return Err(Fault::invalid("Give the world a plain name"));
        }
        let worlds = self.terraria_worlds(game).await?;
        let same = |w: &Value| {
            let other = w["name"].as_str().unwrap_or_default();
            other.to_lowercase() == new.name.to_lowercase()
        };
        if worlds.iter().any(same) {
            return Err(Fault::conflict("There is a world with this name already"));
        }
        self.change(&game.id, |g| {
            g.doc.world = new.name;
            g.doc.terraria.get_or_insert_default().making = new.making;
        })
        .await
    }

    /// Keeps the version and who was here, and sends away who is banned.
    pub(crate) async fn note_terraria(&self, game: &Game, status: &Value) {
        let own = game.doc.terraria.clone().unwrap_or_default();
        let here: BTreeSet<String> = status["sample"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["name"].as_str())
            .filter(|n| player(n))
            .map(str::to_owned)
            .collect();
        for name in &here {
            if banned(&own.banned, name)
                && let Err(fault) = self.command(game, &format!("kick {name}")).await
            {
                tracing::warn!(error = %fault.message, "cannot kick a banned player");
            }
        }
        let version = status["version"].as_str().unwrap_or(&game.doc.version);
        let new: Vec<String> = here.difference(&own.names).take(50).cloned().collect();
        if version == game.doc.version && (new.is_empty() || own.names.len() >= 1000) {
            return;
        }
        let stored = self.change(&game.id, |g| {
            g.doc.version = version.chars().take(32).collect();
            let names = &mut g.doc.terraria.get_or_insert_default().names;
            if names.len() < 1000 {
                names.extend(new);
            }
        });
        if let Err(fault) = stored.await {
            tracing::warn!(error = %fault.message, "cannot keep who played Terraria");
        }
    }

    pub(crate) fn terraria_players(&self, game: &Game) -> Vec<Value> {
        let own = game.doc.terraria.clone().unwrap_or_default();
        let mut players: BTreeMap<String, bool> = own
            .names
            .iter()
            .chain(&own.banned)
            .map(|n| (n.clone(), false))
            .collect();
        if self.running(game) {
            let status = lock(&self.live)
                .get(&game.id)
                .map(|l| l.row["status"].clone())
                .unwrap_or_default();
            for p in status["sample"].as_array().into_iter().flatten() {
                if let Some(name) = p["name"].as_str() {
                    players.insert(name.into(), true);
                }
            }
        }
        let mut rows: Vec<_> = players
            .into_iter()
            .map(|(name, online)| {
                json!({"uuid":name,"name":name,"online":online,"operator":false,"whitelisted":false,
                    "banned":banned(&own.banned, &name),"last_seen_at":null})
            })
            .collect();
        rows.sort_by_key(|p| p["online"] != true);
        rows
    }

    pub(crate) async fn act_in_terraria(&self, game: &Game, who: &str, action: &str) -> Reply<()> {
        let who = who.trim();
        if !player(who) {
            return Err(Fault::invalid(
                "Enter the character's name, at most 20 characters",
            ));
        }
        match action {
            "ban" => {
                self.change(&game.id, |g| {
                    let own = g.doc.terraria.get_or_insert_default();
                    if own.banned.len() < 1000 {
                        own.banned.insert(who.to_owned());
                    }
                })
                .await?;
            }
            "pardon" => {
                self.change(&game.id, |g| {
                    let own = g.doc.terraria.get_or_insert_default();
                    own.banned.retain(|b| !same(b, who));
                })
                .await?;
                return Ok(());
            }
            "kick" => {}
            _ => return Err(Fault::invalid("Unknown action")),
        }
        let online = self
            .terraria_players(game)
            .iter()
            .any(|p| p["online"] == true && p["name"].as_str().is_some_and(|n| same(n, who)));
        if online {
            self.command(game, &format!("kick {who}")).await
        } else if action == "kick" {
            Err(Fault::conflict("This player isn't on the server"))
        } else {
            Ok(())
        }
    }

    pub(crate) async fn terraria_worlds(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let top = self.list(game, "", 1).await?;
        if !top.iter().any(|e| e.folder && e.path == WORLDS) {
            return Ok(Vec::new());
        }
        let mut worlds = Vec::new();
        for entry in self.list(game, WORLDS, 1).await? {
            let name = entry.path.rsplit('/').next().unwrap_or_default();
            let Some(name) = name.strip_suffix(".wld").filter(|n| world_name(n)) else {
                continue;
            };
            if entry.folder {
                continue;
            }
            let active = name == game.doc.world;
            if active {
                self.measured(&game.id, entry.size);
            }
            worlds.push(
                json!({"name":name,"active":active,"size_bytes":entry.size,"seed":null,
                "last_played_at":entry.modified}),
            );
        }
        Ok(worlds)
    }

    pub(crate) async fn terraria_size(&self, game: &Game) -> Reply<u64> {
        let worlds = self.terraria_worlds(game).await?;
        let active = worlds.iter().find(|w| w["active"] == true);
        Ok(active.and_then(|w| w["size_bytes"].as_u64()).unwrap_or(0))
    }

    async fn a_terraria_world(&self, game: &Game, name: &str) -> Reply<()> {
        let worlds = self.terraria_worlds(game).await?;
        if worlds.iter().any(|w| w["name"] == name) {
            Ok(())
        } else {
            Err(Fault::missing())
        }
    }

    pub(crate) async fn take_terraria_world(
        &self,
        game: &Game,
        name: &str,
    ) -> Reply<crate::files::Ready> {
        self.a_terraria_world(game, name).await?;
        let _busy = self.claim(&game.id, "backing up")?;
        if self.running(game) && name == game.doc.world {
            self.quiet(game).await?;
        }
        let paths = vec![format!("{WORLDS}/{name}.wld")];
        self.zipped(game, paths, format!("{WORLDS}/"), name).await
    }

    pub(crate) async fn delete_terraria_world(&self, game: &Game, name: &str) -> Reply<()> {
        if name == game.doc.world {
            return Err(Fault::conflict(
                "The server plays this world. Switch to another one first",
            ));
        }
        self.a_terraria_world(game, name).await?;
        let _busy = self.claim(&game.id, "saving")?;
        // Also the game's own copies of it.
        let own = format!("{WORLDS}/{name}.wld");
        let copies = format!("{own}.bak");
        let paths = self
            .list(game, WORLDS, 1)
            .await?
            .into_iter()
            .map(|e| e.path)
            .filter(|p| *p == own || p.starts_with(&copies))
            .collect();
        self.remove(game, paths).await
    }

    pub(crate) async fn activate_terraria(&self, game: &Game, name: &str) -> Reply<()> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        self.a_terraria_world(game, name).await?;
        self.change(&game.id, |g| g.doc.world = name.into())
            .await
            .map(drop)
    }
}

/// The game's `kick` doesn't tell cases apart either.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}
fn banned(list: &BTreeSet<String>, name: &str) -> bool {
    list.iter().any(|b| same(b, name))
}

/// What belongs to the world that is being played.
pub(crate) fn played(world: &str, path: &str) -> bool {
    path == WORLDS
        || path
            .strip_prefix(WORLDS)
            .and_then(|p| p.strip_prefix('/'))
            .is_some_and(|file| file.starts_with(&format!("{world}.wld")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(own: Terraria) -> Game {
        Game {
            id: "a".into(),
            machine: "m".into(),
            name: "Forest".into(),
            port: 7777,
            revision: 1,
            doc: Doc {
                world: "Test World".into(),
                terraria: Some(own),
                ..Default::default()
            },
        }
    }

    #[test]
    fn the_file_says_what_was_chosen() {
        let mut own = Terraria::default();
        own.rules.password = "two words".into();
        own.rules.locked.insert("godmode".into());
        own.making = Making {
            size: 3,
            difficulty: 1,
            seed: "abc".into(),
            secrets: ["drunk".to_owned()].into(),
        };
        let text = config(&game(own));
        for line in [
            "world=/data/Worlds/Test World.wld",
            "worldname=Test World",
            "autocreate=3",
            "difficulty=1",
            "seed=abc",
            "seed_drunk=1",
            "password=two words",
            "journeypermission_godmode=0",
            "journeypermission_setspawnrate=2",
            "banlist=/tmp/jadro/banlist.txt",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}");
        }
        assert!(!text.contains("motd="), "an empty message isn't one");
    }

    #[test]
    fn a_setting_cannot_add_another() {
        let rules = |password: &str| Rules {
            password: password.into(),
            ..Default::default()
        };
        assert!(rules("").check().is_ok());
        assert!(rules("a\nport=1").check().is_err());
        assert!(rules(" a").check().is_err());
        assert!(!world_name("../a") && !world_name("a/b") && !world_name(""));
        assert!(world_name("Freya's World"));
        let mut making = Making::default();
        assert!(making.check().is_ok());
        making.secrets.insert("other".into());
        assert!(making.check().is_err());
    }

    #[test]
    fn the_games_own_ban_is_refused() {
        assert!(check_command("ban Freya").is_err());
        assert!(check_command(" BAN Freya").is_err());
        assert!(check_command("exit-nosave").is_err());
        assert!(check_command("say ban nobody").is_ok());
        assert!(banned(&["Freya".to_owned()].into(), "freya"));
    }

    #[test]
    fn only_the_played_world_is_closed() {
        for path in ["Worlds", "Worlds/A.wld", "Worlds/A.wld.bak"] {
            assert!(played("A", path), "{path}");
        }
        for path in ["Worlds/AB.wld", "Worlds/B.wld", ".jadro/config"] {
            assert!(!played("A", path), "{path}");
        }
    }
}
