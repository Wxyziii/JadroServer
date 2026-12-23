//! What an ARK map is played with: Workshop mods, configuration files and presets.
//!
//! Mods belong to a cluster, because a character can only travel between maps with the same ones;
//! each machine downloads them once for all its maps. Configuration belongs to a map. The game
//! writes its files again while it runs and when it stops, so Jadro keeps the wanted version
//! beside them and the Agent puts it in place at every start. A locked file is also read-only.
//!
//! A cluster can have settings for all its maps. They go into a map's files when it starts, so new
//! maps and machines that were off get them too, unless the map has a value of its own.

use crate::{
    Games,
    ark::{Cluster, ClusterDoc, Map, MapDoc},
    ark_ini::{self as ini, AREAS, FILES, Ini, Kind, Named, READY},
    lock,
    transfer::sha512,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use jadro_containers::contract::{ArkConfigFile, Call, MOST_MODS};
use jadro_link::{Fault, Reply};
use serde::Deserialize;
use serde_json::{Map as Object, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const LARGEST: usize = 512 * 1024;
const STEAM: &str = "https://api.steampowered.com/ISteamRemoteStorage";
/// ARK: Survival Evolved, whose Workshop the mods come from.
const GAME: u64 = 346110;

/// One of a map's files as it will be at the next start.
struct File {
    /// As it is on the machine.
    stored: String,
    /// With the cluster's settings.
    text: String,
    locked: bool,
    waiting: bool,
}

/// `id`s from what someone pastes: numbers and Workshop addresses, in any mix.
pub fn mod_ids(text: &str) -> Vec<u64> {
    let mut ids = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let number = match word.split_once("id=") {
            Some((_, rest)) => rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or(""),
            None => word,
        };
        if let Ok(id) = number.parse::<u64>()
            && id > 0
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// The mods a Workshop search page lists, in its order.
pub fn listed(page: &str) -> Vec<u64> {
    let mut ids = Vec::new();
    for part in page.split("filedetails/?id=").skip(1) {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(id) = digits.parse()
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// Whether two values mean the same to the game, which writes 2 as 2.000000.
fn same(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() < 1e-6,
        _ => a.eq_ignore_ascii_case(b),
    }
}

fn value_of<'a>(
    index: &'a std::collections::HashMap<(String, String), String>,
    at: usize,
    key: &str,
) -> Option<&'a String> {
    let (section, name) = ini::place(at, key);
    index.get(&(section.to_ascii_lowercase(), name.to_ascii_lowercase()))
}

/// Whether these lines are a value Jadro can keep as a setting.
fn fits(key: &str, lines: &[String]) -> bool {
    let [line] = lines else {
        return false;
    };
    match ini::known(key) {
        Some((_, setting)) => ini::check(setting, &line.as_str().into()).is_ok(),
        None => ini::is_mods(key) && ini::is_line(line),
    }
}

/// Lines kept from before Jadro knew their settings become the cluster's settings.
pub fn adopt(doc: &mut ClusterDoc) {
    for (key, (at, lines)) in std::mem::take(&mut doc.extra) {
        for (key, lines) in ini::opened(at, key, lines) {
            if fits(&key, &lines) {
                let value = lines.into_iter().next().unwrap_or_default();
                doc.rules.entry(key).or_insert(value);
            } else {
                doc.extra.insert(key, (at, lines));
            }
        }
    }
}

/// One of a map's files with the cluster's settings in it, and without those the cluster gave up.
fn settle(cluster: &ClusterDoc, map: &MapDoc, at: usize, text: &str) -> String {
    let here = |key: &str| !map.own.contains(key) && ini::file_of(key) == Some(at);
    let mut file = Ini::parse(text);
    for key in map.applied.iter().filter(|k| here(k)) {
        if !cluster.rules.contains_key(key) {
            file.put(at, key, &[]);
        }
    }
    let now = file.index();
    for (key, value) in cluster.rules.iter().filter(|(k, _)| here(k)) {
        if !value_of(&now, at, key).is_some_and(|now| same(now, value)) {
            file.put(at, key, std::slice::from_ref(value));
        }
    }
    file.text()
}

/// Notes which of a map's new values differ from the cluster's. A setting without a value goes
/// back to the cluster's.
fn note_own(cluster: &ClusterDoc, map: &mut MapDoc, values: &[(usize, String, Vec<String>)]) {
    for (_, key, lines) in values {
        let Some(rule) = cluster.rules.get(key) else {
            continue;
        };
        if lines.is_empty() || (lines.len() == 1 && same(&lines[0], rule)) {
            map.own.remove(key);
        } else {
            map.own.insert(key.clone());
        }
    }
}

type Values = Vec<(usize, String, Vec<String>)>;

/// Checked settings from a request; null has no lines.
fn read_values(input: &Object<String, Value>) -> Reply<Values> {
    let mut values = Vec::new();
    for (key, value) in input {
        let Some((file, setting)) = ini::known(key) else {
            let text = match value {
                Value::Null => None,
                Value::Bool(on) => Some(if *on { "True" } else { "False" }.to_owned()),
                Value::String(text) => Some(text.trim().to_owned()),
                other => Some(other.to_string()),
            };
            let file = ini::file_of(key).filter(|_| ini::is_mods(key));
            let file = file.ok_or_else(|| Fault::invalid(format!("There is no setting {key}")))?;
            if text.as_ref().is_some_and(|t| !ini::is_line(t)) {
                return Err(Fault::invalid(format!("{key} takes one line of text")));
            }
            values.push((file, key.clone(), text.into_iter().collect()));
            continue;
        };
        let lines = if value.is_null() {
            Vec::new()
        } else {
            vec![ini::check(setting, value).map_err(Fault::invalid)?]
        };
        values.push((file, setting.key.to_owned(), lines));
    }
    Ok(values)
}

/// What uploaded configuration files hold.
#[derive(Debug, Default)]
struct Upload {
    values: Values,
    /// Settings by file.
    files: Vec<(String, usize)>,
    left_out: Vec<&'static str>,
}

/// Reads a person's own files. Their sections say which file each is, whatever it is called.
fn read_upload(files: &[(String, Vec<u8>)]) -> Reply<Upload> {
    let mut upload = Upload::default();
    for (name, data) in files {
        let text = ini::decode(data);
        if data.len() > LARGEST
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(Fault::invalid(format!(
                "{name} isn't a text file or is too large"
            )));
        }
        let file = Ini::parse(&text);
        let mut count = 0;
        for at in [0, 1] {
            for (key, mut lines) in file.portable(ini::section(at)) {
                let key = match ini::spelled(at, &key) {
                    // The game goes by the last one.
                    Some(setting) => {
                        lines = lines.split_off(lines.len() - 1);
                        setting.key.to_owned()
                    }
                    None => key,
                };
                // Without a value it says nothing.
                lines.retain(|l| !l.trim().is_empty());
                if lines.is_empty() {
                    continue;
                }
                upload.values.retain(|v| !(v.0 == at && v.1 == key));
                upload.values.push((at, key, lines));
                count += 1;
            }
            upload.left_out.extend(file.left_out(ini::section(at)));
        }
        let at = usize::from(file.has(ini::section(1)) && !file.has(ini::section(0)));
        let mods = file.mods();
        let empty = mods.is_empty();
        for (name, lines) in mods {
            count += lines.len();
            for (key, lines) in ini::opened(at, name, lines) {
                upload.values.retain(|v| !v.1.eq_ignore_ascii_case(&key));
                upload.values.push((at, key, lines));
            }
        }
        if empty && !file.has(ini::section(0)) && !file.has(ini::section(1)) {
            return Err(Fault::invalid(format!(
                "{name} isn't one of ARK's settings files: it has neither [{}] nor [{}]",
                ini::section(0),
                ini::section(1)
            )));
        }
        upload.files.push((name.clone(), count));
    }
    if upload.values.is_empty() {
        return Err(Fault::invalid("There are no settings to take over in it"));
    }
    Ok(upload)
}

/// What a mod is called and the settings its Workshop page names.
#[derive(Clone)]
pub struct ModPage {
    id: u64,
    title: String,
    named: Vec<Named>,
}

/// Mods' pages from Steam, asked again after an hour.
static PAGES: LazyLock<Mutex<HashMap<u64, (Instant, ModPage)>>> = LazyLock::new(Mutex::default);

/// The settings of the game and of the cluster's mods, each with what `value` finds for it.
/// `present` are the settings of mods that have a value, whether Jadro knows them or not.
fn describe_settings(
    mods: &[u64],
    pages: &[ModPage],
    present: &[String],
    value: impl Fn(usize, &str) -> Value,
) -> Vec<Value> {
    let mut settings = Vec::new();
    let row = |area: &str, key: &str, file: usize, mut row: Value| {
        row["area"] = area.into();
        row["key"] = key.into();
        row["file"] = FILES[file].into();
        if let (Some(row), Value::Object(more)) = (row.as_object_mut(), value(file, key)) {
            row.extend(more);
        }
        row
    };
    let mut done = std::collections::HashSet::new();
    for area in &AREAS {
        let owner = area.owner;
        if owner.is_some_and(|(section, id)| {
            !mods.contains(&id)
                && !present
                    .iter()
                    .any(|k| ini::file_of(k) == Some(area.file) && ini::place(0, k).0 == section)
        }) {
            continue;
        }
        for s in area.settings {
            let (kind, low, high) = match s.kind {
                Kind::Bool => ("bool", None, None),
                Kind::Text => ("text", None, None),
                Kind::Whole(low, high) => ("integer", Some(low), Some(high)),
                Kind::Number(low, high) => ("number", Some(low), Some(high)),
            };
            done.insert(s.key.to_ascii_lowercase());
            let about = json!({
                "title": s.title, "group": s.group, "kind": kind,
                "min": low, "max": high, "default": s.default, "hint": s.hint,
            });
            settings.push(row(area.title, s.key, area.file, about));
        }
    }
    // What the pages name comes in their order, then whatever else is there.
    let named = pages.iter().flat_map(|p| {
        p.named
            .iter()
            .map(|n| (format!("{}::{}", n.section, n.name), n.text.as_str()))
    });
    let rest = present.iter().map(|k| (k.clone(), ""));
    let mut found: Vec<(String, Vec<Value>)> = Vec::new();
    for (key, text) in named.chain(rest) {
        let lower = key.to_ascii_lowercase();
        let Some(file) = ini::file_of(&key).filter(|_| done.insert(lower.clone())) else {
            continue;
        };
        // The cluster's or map's own spelling.
        let key = present
            .iter()
            .find(|k| k.eq_ignore_ascii_case(&key))
            .cloned()
            .unwrap_or(key);
        let (section, name) = ini::place(file, &key);
        let known = AREAS
            .iter()
            .find(|a| a.file == file && a.owner.is_some_and(|o| o.0.eq_ignore_ascii_case(section)));
        let area = match known {
            Some(area) => area.title.to_owned(),
            None => pages
                .iter()
                .find(|p| {
                    p.named
                        .iter()
                        .any(|n| n.section.eq_ignore_ascii_case(section))
                })
                .map_or_else(|| section.to_owned(), |p| p.title.clone()),
        };
        let mut about = row(
            &area,
            &key,
            file,
            json!({
                "title": ini::words(name), "group": if known.is_some() { "More" } else { "Settings" },
                "min": null, "max": null, "default": "",
                "hint": hint(text),
            }),
        );
        let sample = about["value"].as_str().or(about["cluster"].as_str());
        about["kind"] = kind_of(sample.unwrap_or(text)).into();
        match found.iter_mut().find(|(a, _)| *a == area) {
            Some((_, rows)) => rows.push(about),
            None => found.push((area, vec![about])),
        }
    }
    for (area, rows) in found {
        // Settings Jadro didn't know of a mod it knows stand with the others.
        let at = settings
            .iter()
            .rposition(|s: &Value| s["area"] == area.as_str());
        let at = at.map_or(settings.len(), |i| i + 1);
        settings.splice(at..at, rows);
    }
    settings
}

/// Names of the mods without a settings page.
fn unknown_mods(pages: &[ModPage], settings: &[Value]) -> Vec<String> {
    pages
        .iter()
        .filter(|p| {
            let built_in = AREAS.iter().any(|a| a.owner.is_some_and(|o| o.1 == p.id));
            !built_in && !settings.iter().any(|s| s["area"] == p.title.as_str())
        })
        .map(|p| p.title.clone())
        .collect()
}

fn kind_of(sample: &str) -> &'static str {
    let first = sample
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or_default();
    if first.eq_ignore_ascii_case("true") || first.eq_ignore_ascii_case("false") {
        "bool"
    } else if first.parse::<f64>().is_ok() {
        "number"
    } else {
        "text"
    }
}

/// What a mod's page says about a setting.
fn hint(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("On the mod's page: {text}")
    }
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

impl Games {
    // ---- Mods ----

    /// Steam's public details, in the order asked for; what isn't an ARK mod is left out.
    async fn mod_details(&self, ids: &[u64]) -> Reply<Vec<Value>> {
        self.workshop_details(ids, GAME).await
    }

    /// The same for the mods of any game on Steam.
    pub(crate) async fn workshop_details(&self, ids: &[u64], game: u64) -> Reply<Vec<Value>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let answer = self
            .web
            .form(
                &format!("{STEAM}/GetPublishedFileDetails/v1/"),
                &form("itemcount", ids),
            )
            .await?;
        let rows = answer["response"]["publishedfiledetails"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok(ids
            .iter()
            .filter_map(|id| {
                rows.iter()
                    .find(|r| number(&r["publishedfileid"]) == Some(*id))
            })
            .filter(|r| {
                r["result"] == 1 && number(&r["consumer_app_id"]) == Some(game) && r["banned"] != 1
            })
            .cloned()
            .collect())
    }

    pub(crate) fn describe_mod(&self, row: &Value) -> Value {
        let about: String = row["description"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(400)
            .collect();
        let id = number(&row["publishedfileid"]).unwrap_or(0);
        json!({
            "id": id.to_string(), "name": row["title"], "summary": plain(&about),
            "size_bytes": number(&row["file_size"]), "updated_at": number(&row["time_updated"]),
            "subscribers": number(&row["subscriptions"]), "icon": self.web.icon(row["preview_url"].as_str()),
            "page": format!("https://steamcommunity.com/sharedfiles/filedetails/?id={id}"),
        })
    }

    pub(crate) async fn search_workshop(&self, game: u64, words: &str) -> Reply<Vec<Value>> {
        let sort = if words.is_empty() {
            "totaluniquesubscribers"
        } else {
            "textsearch"
        };
        let url = format!(
            "https://steamcommunity.com/workshop/browse/?appid={game}&section=readytouseitems&browsesort={sort}&searchtext={}",
            crate::web::encode(words)
        );
        let page = self.web.page(&url, 4 << 20).await?;
        let ids: Vec<u64> = listed(&page).into_iter().take(30).collect();
        let items: Vec<Value> = self
            .workshop_details(&ids, game)
            .await?
            .iter()
            .map(|r| self.describe_mod(r))
            .collect();
        Ok(items)
    }

    /// Mods and collections named by `text`, collections opened up.
    async fn resolve_mods(&self, text: &str) -> Reply<Vec<u64>> {
        self.resolve_workshop(text, GAME, MOST_MODS, "ARK: Survival Evolved")
            .await
    }

    pub(crate) async fn resolve_workshop(
        &self,
        text: &str,
        game: u64,
        most: usize,
        name: &str,
    ) -> Reply<Vec<u64>> {
        let named = mod_ids(text);
        if named.is_empty() {
            return Err(Fault::invalid(
                "Give a mod's number or its Steam Workshop address",
            ));
        }
        if named.len() > most {
            return Err(Fault::invalid(format!("Add up to {most} mods")));
        }
        let answer = self
            .web
            .form(
                &format!("{STEAM}/GetCollectionDetails/v1/"),
                &form("collectioncount", &named),
            )
            .await?;
        let rows = answer["response"]["collectiondetails"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut ids = Vec::new();
        for id in named {
            let children = rows
                .iter()
                .find(|r| number(&r["publishedfileid"]) == Some(id))
                .and_then(|r| r["children"].as_array());
            match children {
                Some(children) => ids.extend(
                    children
                        .iter()
                        .filter_map(|c| number(&c["publishedfileid"])),
                ),
                None => ids.push(id),
            }
        }
        let found: Vec<u64> = self
            .workshop_details(&ids, game)
            .await?
            .iter()
            .filter_map(|r| number(&r["publishedfileid"]))
            .collect();
        if found.is_empty() {
            return Err(Fault::invalid(format!("That isn't a mod for {name}")));
        }
        Ok(found)
    }

    /// Downloads what the cluster's mods lack on a machine. A newer version waits while a running
    /// map there uses the mod: its files can't change under it.
    pub(crate) async fn ensure_mods(&self, machine: &str, cluster: &Cluster) -> Reply<()> {
        if cluster.doc.mods.is_empty() {
            return Ok(());
        }
        let _turn = self.installer_turn(machine).await?;
        let mut doc = self.machine_doc(machine).await?;
        let image = doc
            .image
            .clone()
            .filter(|_| doc.installed)
            .ok_or_else(|| Fault::conflict("Install ARK on this machine first"))?;
        let newest: HashMap<u64, i64> = match self.mod_details(&cluster.doc.mods).await {
            Ok(rows) => rows
                .iter()
                .filter_map(|r| {
                    Some((
                        number(&r["publishedfileid"])?,
                        number(&r["time_updated"])? as i64,
                    ))
                })
                .collect(),
            // Steam being away only matters for mods that aren't here yet.
            Err(_) => HashMap::new(),
        };
        let clusters = self.clusters().await?;
        let in_use: Vec<u64> = self
            .ark_maps(None)
            .await?
            .iter()
            .filter(|m| m.machine == machine && self.map_running(m))
            .filter_map(|m| clusters.iter().find(|c| c.id == m.cluster))
            .flat_map(|c| c.doc.mods.clone())
            .collect();
        let needed: Vec<u64> = cluster
            .doc
            .mods
            .iter()
            .copied()
            .filter(|id| match doc.mods.get(id) {
                None => true,
                Some(have) => newest.get(id).is_some_and(|new| new > have) && !in_use.contains(id),
            })
            .collect();
        if needed.is_empty() {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct Done {
            installed: Vec<u64>,
            failed: Vec<(u64, String)>,
        }
        let done: Done = self
            .ask_ark(
                machine,
                Call::ArkMods {
                    image,
                    mods: needed.clone(),
                },
                2 * 3600 + 60,
            )
            .await?;
        for id in &done.installed {
            doc.mods.insert(*id, newest.get(id).copied().unwrap_or(0));
        }
        self.set_machine_doc(machine, &doc).await?;
        // An update that failed leaves the older version, which still works.
        let missing: Vec<String> = needed
            .iter()
            .filter(|id| !doc.mods.contains_key(id))
            .map(|id| {
                let why = done
                    .failed
                    .iter()
                    .find(|f| f.0 == *id)
                    .map_or("Steam didn't send it", |f| &f.1);
                format!("{id} ({why})")
            })
            .collect();
        if !missing.is_empty() {
            return Err(Fault::new(
                502,
                format!("These mods couldn't be installed: {}", missing.join(", ")),
            ));
        }
        Ok(())
    }

    async fn describe_mods(&self, cluster: &Cluster) -> Reply<Value> {
        let ids = &cluster.doc.mods;
        let (rows, steam) = match self.mod_details(ids).await {
            Ok(rows) => (rows, true),
            Err(_) => (Vec::new(), false),
        };
        let mut machines: Vec<String> = self
            .ark_maps(Some(&cluster.id))
            .await?
            .into_iter()
            .map(|m| m.machine)
            .collect();
        machines.sort_unstable();
        machines.dedup();
        let mut docs = Vec::new();
        for machine in machines {
            let doc = self.machine_doc(&machine).await?;
            let installing = lock(&self.ark).is_installing(&machine, "mods");
            docs.push((machine, doc, installing));
        }
        let items: Vec<Value> = ids
            .iter()
            .map(|id| {
                let row = rows
                    .iter()
                    .find(|r| number(&r["publishedfileid"]) == Some(*id));
                let mut item = row.map_or_else(
                    || json!({"id": id.to_string(), "name": format!("Mod {id}")}),
                    |r| self.describe_mod(r),
                );
                let newest = row
                    .and_then(|r| number(&r["time_updated"]))
                    .map(|t| t as i64);
                item["gone"] = (steam && row.is_none()).into();
                item["machines"] = docs
                    .iter()
                    .map(|(machine, doc, _)| {
                        let have = doc.mods.get(id);
                        json!({"id": machine, "installed": have.is_some(),
                               "outdated": have.zip(newest).is_some_and(|(have, new)| new > *have)})
                    })
                    .collect();
                item
            })
            .collect();
        Ok(json!({
            "revision": cluster.revision, "items": items, "steam": steam,
            "machines": docs.iter().map(|(id, doc, installing)| json!({"id": id, "installing": installing, "detail": doc.mods_detail})).collect::<Vec<_>>(),
        }))
    }

    // ---- Configuration ----

    async fn config_call(
        &self,
        map: &Map,
        file: ArkConfigFile,
        data: Option<&[u8]>,
    ) -> Reply<Vec<u8>> {
        let image = self
            .machine_doc(&map.machine)
            .await?
            .image
            .ok_or_else(|| Fault::conflict("Install ARK on this map's machine first"))?;
        let call = Call::ArkConfig {
            id: map.id.clone(),
            image,
            file,
        };
        let work = async {
            let mut session = self.hub.open(&map.machine, &call).await?;
            if let Some(data) = data {
                session.send(data).await?;
            }
            session.finish().await?;
            session.collect(4 << 20).await
        };
        tokio::time::timeout(Duration::from_secs(60), work)
            .await
            .map_err(|_| Fault::new(504, "The machine took too long"))?
    }

    async fn read_config(&self, map: &Map) -> Reply<Vec<File>> {
        let cluster = self.cluster(&map.cluster).await?;
        let data = self.config_call(map, ArkConfigFile::Read, None).await?;
        let text = String::from_utf8_lossy(&data);
        let mut files = Vec::new();
        for (at, name) in FILES.into_iter().enumerate() {
            let line = text
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('\t'))
                .ok_or_else(|| Fault::new(502, "The machine's answer is invalid"))?;
            let mut parts = line.splitn(3, '\t');
            let locked = parts.next() == Some("1");
            let waiting = parts.next() == Some("1");
            let data = STANDARD
                .decode(parts.next().unwrap_or("").trim())
                .map_err(|_| Fault::new(502, "The machine's answer is invalid"))?;
            let stored = Ini::parse(&ini::decode(&data)).without_password().text();
            let text = settle(&cluster.doc, &map.doc, at, &stored);
            files.push(File {
                waiting: waiting || text != stored,
                stored,
                text,
                locked,
            });
        }
        Ok(files)
    }

    async fn write_config(&self, map: &Map, file: usize, text: &str) -> Reply<()> {
        if text.len() > LARGEST {
            return Err(Fault::invalid("The file is too large"));
        }
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(Fault::invalid("The file may only hold text"));
        }
        let mut next = Ini::parse(text).without_password();
        if file == 0 {
            next = next.with_version();
        }
        let data = ini::encode(&next.text());
        let call = ArkConfigFile::Write {
            name: FILES[file].into(),
            sha512: sha512(&data),
        };
        self.config_call(map, call, Some(&data)).await.map(drop)
    }

    /// Remembers which settings the map's files now have from the cluster.
    async fn note_config(&self, map: &Map, cluster: &Cluster) -> Reply<()> {
        let own = map.doc.own.clone();
        let applied = cluster
            .doc
            .rules
            .keys()
            .filter(|k| !own.contains(*k))
            .cloned()
            .collect();
        let now = self.ark_map(&map.id).await?;
        if now.doc.own != own || now.doc.applied != applied {
            self.change_map(&map.id, |m| (m.doc.own, m.doc.applied) = (own, applied))
                .await?;
        }
        Ok(())
    }

    /// What the pages of these mods say. Without Steam it is what was known before.
    async fn mod_pages(&self, ids: &[u64]) -> Vec<ModPage> {
        let have = |fresh: bool| -> Vec<ModPage> {
            let pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
            ids.iter()
                .filter_map(|id| pages.get(id))
                .filter(|(at, _)| !fresh || at.elapsed() < Duration::from_secs(3600))
                .map(|(_, page)| page.clone())
                .collect()
        };
        if have(true).len() == ids.len() {
            return have(false);
        }
        let asked = tokio::time::timeout(Duration::from_secs(5), self.mod_details(ids)).await;
        if let Ok(Ok(rows)) = asked {
            let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
            for row in rows {
                let Some(id) = number(&row["publishedfileid"]) else {
                    continue;
                };
                let title = row["title"].as_str().unwrap_or_default().trim();
                let page = ModPage {
                    id,
                    title: title.chars().take(60).collect(),
                    named: ini::named(row["description"].as_str().unwrap_or_default()),
                };
                pages.insert(id, (Instant::now(), page));
            }
        }
        have(false)
    }

    /// Changes settings on a map, in whichever file each belongs to, leaving the rest alone but
    /// for the cluster's settings, which are brought up to date. A value that differs from the
    /// cluster's becomes the map's own.
    pub(crate) async fn change_config(
        &self,
        map: &Map,
        values: &[(usize, String, Vec<String>)],
    ) -> Reply<()> {
        let _turn = self.configuring.lock().await;
        let cluster = self.cluster(&map.cluster).await?;
        let mut map = map.clone();
        note_own(&cluster.doc, &mut map.doc, values);
        let map = &map;
        let files = self.read_config(map).await?;
        for (index, file) in files.iter().enumerate() {
            let mut next = Ini::parse(&file.text);
            for (_, key, lines) in values.iter().filter(|(at, _, _)| *at == index) {
                let shared = cluster.doc.rules.contains_key(key) && !map.doc.own.contains(key);
                if !shared {
                    next.put(index, key, lines);
                }
            }
            if index == 0 {
                next = next.with_version();
            }
            let next = next.text();
            if next != file.stored {
                self.write_config(map, index, &next).await?;
            }
        }
        self.note_config(map, &cluster).await?;
        self.ark_changed(&map.id);
        Ok(())
    }

    /// Puts a map's rules on another one, as if saved as a preset.
    pub(crate) async fn copy_rules(&self, from: &Map, to: &Map) -> Reply<()> {
        let files = self.read_config(from).await?;
        let cluster = self.cluster(&to.cluster).await?;
        let mut values = Vec::new();
        for (at, file) in files.iter().enumerate() {
            for (key, lines) in Ini::parse(&file.text).whole(at) {
                // An exception of the other map isn't one of this map.
                if !cluster.doc.rules.contains_key(&key) {
                    values.push((at, key, lines));
                }
            }
        }
        self.change_config(to, &values).await
    }

    /// Changes the cluster's settings; one without a value is given up. With `replace` the maps
    /// lose their own values for them.
    async fn change_rules(&self, id: &str, values: &Values, replace: bool) -> Reply<Cluster> {
        let cluster = self
            .change_cluster(id, |c| {
                for (_, key, lines) in values {
                    // Another spelling of it is the same setting.
                    let other = |k: &String| k != key && k.eq_ignore_ascii_case(key);
                    c.doc.rules.retain(|k, _| !other(k));
                    c.doc.extra.retain(|k, _| k != key && !other(k));
                    match lines.first() {
                        Some(value) => c.doc.rules.insert(key.clone(), value.clone()),
                        None => c.doc.rules.remove(key),
                    };
                }
            })
            .await?;
        for map in self.ark_maps(Some(id)).await? {
            let mut own = map.doc.own.clone();
            own.retain(|key| {
                cluster.doc.rules.contains_key(key)
                    && !(replace && values.iter().any(|v| v.1 == *key))
            });
            if own != map.doc.own {
                self.change_map(&map.id, |m| m.doc.own = own).await?;
            }
        }
        Ok(cluster)
    }

    /// Puts settings on a whole cluster: those Jadro knows become the cluster's, the rest go into
    /// each map's files. Says where that failed.
    async fn put_everywhere(&self, id: &str, values: Values) -> Reply<Vec<String>> {
        let (shared, rest): (Values, Values) = values.into_iter().partition(|(_, key, lines)| {
            fits(key, lines) || (lines.is_empty() && ini::file_of(key).is_some())
        });
        self.change_rules(id, &shared, true).await?;
        // Back to the game's default also where a map had set it by itself.
        let direct: Values = shared
            .into_iter()
            .filter(|(_, _, lines)| lines.is_empty())
            .chain(rest)
            .collect();
        if direct.is_empty() {
            return Ok(Vec::new());
        }
        // New maps and machines that are off get them at the next start.
        let extra: Vec<_> = direct.iter().filter(|v| !v.2.is_empty()).collect();
        if !extra.is_empty() {
            self.change_cluster(id, |c| {
                for (at, key, lines) in &extra {
                    c.doc.extra.insert(key.clone(), (*at, lines.clone()));
                }
            })
            .await?;
        }
        let maps = self.ark_maps(Some(id)).await?;
        let mut failed = Vec::new();
        for map in &maps {
            let result = self.change_config(map, &direct).await;
            if !extra.is_empty() {
                let given = result.is_ok();
                self.change_map(&map.id, |m| m.doc.given = given).await?;
            }
            if let Err(fault) = result {
                failed.push(format!("{}: {}", map.name, fault.message));
            }
        }
        Ok(failed)
    }

    /// Gives a map what it lacks of the cluster's settings, before it starts.
    pub(crate) async fn settle_map(&self, map: &Map, cluster: &Cluster) -> Reply<()> {
        let extra: Values = cluster
            .doc
            .extra
            .iter()
            .filter(|_| !map.doc.given)
            .map(|(key, (at, lines))| (*at, key.clone(), lines.clone()))
            .collect();
        if cluster.doc.rules.is_empty() && map.doc.applied.is_empty() && extra.is_empty() {
            return Ok(());
        }
        self.change_config(map, &extra).await?;
        if !extra.is_empty() {
            self.change_map(&map.id, |m| m.doc.given = true).await?;
        }
        Ok(())
    }

    async fn describe_rules(&self, cluster: &Cluster) -> Reply<Value> {
        let maps: Vec<Value> = self
            .ark_maps(Some(&cluster.id))
            .await?
            .iter()
            .map(|m| {
                json!({"id": m.id, "name": m.name, "own": m.doc.own, "running": self.map_running(m)})
            })
            .collect();
        let pages = self.mod_pages(&cluster.doc.mods).await;
        let present: Vec<String> = cluster
            .doc
            .rules
            .keys()
            .filter(|k| k.contains("::"))
            .cloned()
            .collect();
        let settings = describe_settings(
            &cluster.doc.mods,
            &pages,
            &present,
            |_, key| json!({"value": cluster.doc.rules.get(key)}),
        );
        Ok(
            json!({"unknown_mods": unknown_mods(&pages, &settings), "settings": settings, "maps": maps}),
        )
    }

    async fn describe_config(&self, map: &Map) -> Reply<Value> {
        let files = self.read_config(map).await?;
        let cluster = self.cluster(&map.cluster).await?;
        let texts = [0, 1].map(|at| Ini::parse(&files[at].text).index());
        let pages = self.mod_pages(&cluster.doc.mods).await;
        // One value each; what repeats is for the text editor.
        let mut present: Vec<String> = [0, 1]
            .into_iter()
            .flat_map(|at| Ini::parse(&files[at].text).whole(at))
            .filter(|(key, lines)| key.contains("::") && lines.len() == 1)
            .map(|(key, _)| key)
            .collect();
        for key in cluster.doc.rules.keys().filter(|k| k.contains("::")) {
            // The cluster's spelling is the one its settings go by.
            match present.iter_mut().find(|k| k.eq_ignore_ascii_case(key)) {
                Some(same) => same.clone_from(key),
                None => present.push(key.clone()),
            }
        }
        let settings = describe_settings(&cluster.doc.mods, &pages, &present, |at, key| {
            json!({
                "value": value_of(&texts[at], at, key),
                "cluster": cluster.doc.rules.get(key), "own": map.doc.own.contains(key),
            })
        });
        Ok(json!({
            "unknown_mods": unknown_mods(&pages, &settings), "settings": settings,
            "files": files.iter().enumerate().map(|(at, f)| json!({
                "name": FILES[at], "text": f.text, "revision": mark(&f.text),
                "locked": f.locked, "waiting": f.waiting,
            })).collect::<Vec<_>>(),
            "running": self.map_running(map),
        }))
    }

    async fn presets(&self) -> Reply<Vec<(String, String, Preset)>> {
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT id,name,document FROM ark_presets ORDER BY name COLLATE NOCASE")
                .fetch_all(&self.jobs.db)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, doc)| (id, name, serde_json::from_str(&doc).unwrap_or_default()))
            .collect())
    }
}

/// A saved preset: for each file, its settings with all their lines.
type Preset = [Vec<(String, Vec<String>)>; 2];

fn mark(text: &str) -> String {
    sha512(text.as_bytes())[..16].to_owned()
}

fn form(count: &str, ids: &[u64]) -> Vec<(String, String)> {
    let mut fields = vec![(count.to_owned(), ids.len().to_string())];
    fields.extend(
        ids.iter()
            .enumerate()
            .map(|(n, id)| (format!("publishedfileids[{n}]"), id.to_string())),
    );
    fields
}

/// Steam's descriptions without their markup.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in text.chars() {
        match c {
            '[' => inside = true,
            ']' => inside = false,
            _ if inside => {}
            _ if c.is_whitespace() => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            _ => out.push(c),
        }
    }
    out.trim().chars().take(200).collect()
}

// ---- Routes, for administrators, with every change audited. ----

type Answer = Reply<Json<Value>>;

pub fn routes(router: Router<Games>) -> Router<Games> {
    router
        .route("/v1/games/ark/mods/search", get(search))
        .route(
            "/v1/games/ark/clusters/{id}/mods",
            get(show_mods).post(add_mods).put(order_mods),
        )
        .route("/v1/games/ark/clusters/{id}/mods/install", post(fetch_mods))
        .route(
            "/v1/games/ark/clusters/{id}/rules",
            get(show_rules).patch(edit_rules),
        )
        .route(
            "/v1/games/ark/maps/{id}/config",
            get(show_config).patch(edit_config),
        )
        .route("/v1/games/ark/maps/{id}/config/{name}", put(save_file))
        .route("/v1/games/ark/maps/{id}/config/{name}/lock", put(lock_file))
        .route("/v1/games/ark/import", post(import))
        .route("/v1/games/ark/presets", get(list_presets).post(save_preset))
        .route("/v1/games/ark/presets/{id}", delete(remove_preset))
        .route("/v1/games/ark/presets/{id}/apply", post(apply_preset))
}

async fn search(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Answer {
    games.identity.admin(&headers).await?;
    let words: String = query
        .get("q")
        .map(|q| q.trim().chars().take(100).collect())
        .unwrap_or_default();
    let items = games.search_workshop(GAME, &words).await?;
    Ok(Json(json!({"items": items})))
}

async fn show_mods(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    Ok(Json(games.describe_mods(&cluster).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    /// Numbers or addresses of mods and collections.
    text: String,
}

async fn add_mods(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Add>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    games.cluster(&id).await?;
    let found = games.resolve_mods(&input.text).await?;
    let mut over = false;
    let cluster = games
        .change_cluster(&id, |c| {
            for id in &found {
                if !c.doc.mods.contains(id) {
                    if c.doc.mods.len() >= MOST_MODS {
                        over = true;
                        break;
                    }
                    c.doc.mods.push(*id);
                }
            }
        })
        .await?;
    games
        .record(&actor, "ark.mods.add", &format!("{id}: {found:?}"))
        .await?;
    if over {
        return Err(Fault::conflict(format!(
            "A cluster takes up to {MOST_MODS} mods; the rest were left out"
        )));
    }
    Ok(Json(games.describe_mods(&cluster).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    revision: i64,
    /// The mods to keep, in the order the game loads them.
    mods: Vec<String>,
}

async fn order_mods(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Order>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    if cluster.revision != input.revision {
        return Err(Fault::conflict(
            "Someone changed the cluster meanwhile; load it again",
        ));
    }
    let mods: Option<Vec<u64>> = input.mods.iter().map(|m| m.parse().ok()).collect();
    let mods = mods
        .filter(|m| m.iter().all(|id| cluster.doc.mods.contains(id)))
        .filter(|m| m.iter().enumerate().all(|(n, id)| !m[..n].contains(id)))
        .ok_or_else(|| {
            Fault::invalid("Only the cluster's own mods can be ordered; add others first")
        })?;
    let cluster = games.change_cluster(&id, |c| c.doc.mods = mods).await?;
    games.record(&actor, "ark.mods.order", &id).await?;
    Ok(Json(games.describe_mods(&cluster).await?))
}

/// Downloads missing and newer mods now, instead of at the next start.
async fn fetch_mods(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    let mut machines: Vec<String> = games
        .ark_maps(Some(&id))
        .await?
        .into_iter()
        .map(|m| m.machine)
        .collect();
    machines.sort_unstable();
    machines.dedup();
    if machines.is_empty() {
        return Err(Fault::conflict(
            "Add a map to the cluster first; mods go to its machine",
        ));
    }
    games.record(&actor, "ark.mods.install", &id).await?;
    for machine in &machines {
        let (me, machine, cluster) = (games.clone(), machine.clone(), cluster.clone());
        tokio::spawn(async move {
            let result = me.ensure_mods(&machine, &cluster).await;
            me.note_mods(&machine, result.err().map(|f| f.message))
                .await;
        });
    }
    Ok((StatusCode::ACCEPTED, Json(json!({"machines": machines}))))
}

async fn show_rules(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    Ok(Json(games.describe_rules(&cluster).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulesEdit {
    /// Settings by key; null leaves the setting to each map again.
    values: Object<String, Value>,
}

/// Running maps get them at their next start, like every other change.
async fn edit_rules(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<RulesEdit>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    games.cluster(&id).await?;
    let values = read_values(&input.values)?;
    let cluster = games.change_rules(&id, &values, false).await?;
    games.record(&actor, "ark.cluster.rules", &id).await?;
    Ok(Json(games.describe_rules(&cluster).await?))
}

async fn show_config(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    Ok(Json(games.describe_config(&map).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigEdit {
    /// Settings by key; null goes back to the game's default.
    values: Object<String, Value>,
    /// For the whole cluster instead of this map alone.
    #[serde(default)]
    everywhere: bool,
}

async fn edit_config(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<ConfigEdit>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    let values = read_values(&input.values)?;
    let failed = if input.everywhere {
        games.put_everywhere(&map.cluster, values).await?
    } else {
        put_on(&games, std::slice::from_ref(&map), &values).await
    };
    games.record(&actor, "ark.config.edit", &id).await?;
    if let Some(reason) = failed.first() {
        return Err(Fault::conflict(format!("Not saved on {}", reason)));
    }
    Ok(Json(
        games.describe_config(&games.ark_map(&id).await?).await?,
    ))
}

/// Changes settings on several maps; says where that failed.
async fn put_on(
    games: &Games,
    maps: &[Map],
    values: &[(usize, String, Vec<String>)],
) -> Vec<String> {
    let mut failed = Vec::new();
    for map in maps {
        if let Err(fault) = games.change_config(map, values).await {
            failed.push(format!("{}: {}", map.name, fault.message));
        }
    }
    failed
}

fn file_index(name: &str) -> Reply<usize> {
    FILES
        .iter()
        .position(|f| *f == name)
        .ok_or_else(Fault::missing)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileEdit {
    revision: String,
    text: String,
}

async fn save_file(
    State(games): State<Games>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<FileEdit>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    let at = file_index(&name)?;
    {
        let _turn = games.configuring.lock().await;
        let now = games.read_config(&map).await?;
        if mark(&now[at].text) != input.revision {
            return Err(Fault::conflict("The file changed meanwhile; load it again"));
        }
        // Where the person changed one of the cluster's settings, the map gets its own.
        let cluster = games.cluster(&map.cluster).await?;
        let (old, new) = (Ini::parse(&now[at].text), Ini::parse(&input.text));
        let mut next = map.clone();
        for (key, rule) in &cluster.doc.rules {
            if ini::file_of(key) != Some(at) {
                continue;
            }
            let (section, name) = ini::place(at, key);
            let value = new.get(section, name);
            if value == old.get(section, name) {
                continue;
            }
            if value.is_some_and(|v| same(&v, rule)) {
                next.doc.own.remove(key);
            } else {
                next.doc.own.insert(key.clone());
            }
        }
        games.write_config(&map, at, &input.text).await?;
        games.note_config(&next, &cluster).await?;
    }
    games
        .record(&actor, "ark.config.file", &format!("{id}: {name}"))
        .await?;
    games.ark_changed(&id);
    Ok(Json(
        games.describe_config(&games.ark_map(&id).await?).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lock {
    locked: bool,
}

async fn lock_file(
    State(games): State<Games>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Lock>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    file_index(&name)?;
    {
        let _turn = games.configuring.lock().await;
        let call = ArkConfigFile::Lock {
            name: name.clone(),
            locked: input.locked,
        };
        games.config_call(&map, call, None).await?;
    }
    let what = if input.locked {
        "ark.config.lock"
    } else {
        "ark.config.unlock"
    };
    games.record(&actor, what, &format!("{id}: {name}")).await?;
    games.ark_changed(&id);
    Ok(Json(games.describe_config(&map).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadedFile {
    name: String,
    /// Base64, because the game also writes UTF-16.
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    files: Vec<UploadedFile>,
    map: Option<String>,
    /// Instead of one map: all maps of this cluster.
    cluster: Option<String>,
    /// Only says what is in the files.
    #[serde(default)]
    check: bool,
}

/// Takes over the settings in a person's own GameUserSettings.ini and Game.ini.
async fn import(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(input): Json<Import>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    if input.files.is_empty() || input.files.len() > 4 {
        return Err(Fault::invalid(
            "Choose GameUserSettings.ini, Game.ini or both",
        ));
    }
    let mut files = Vec::new();
    for file in input.files {
        let name: String = file
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        let data = STANDARD
            .decode(&file.data)
            .map_err(|_| Fault::invalid(format!("{name} didn't arrive whole")))?;
        files.push((name, data));
    }
    let upload = read_upload(&files)?;
    let settings: Vec<Value> = upload
        .values
        .iter()
        .filter_map(|(_, key, lines)| {
            let setting = ini::known(key)?.1;
            Some(json!({"key": key, "title": setting.title, "value": lines[0]}))
        })
        .collect();
    let mut answer = json!({
        "files": upload.files.iter().map(|(name, n)| json!({"name": name, "settings": n})).collect::<Vec<_>>(),
        "other": upload.values.len() - settings.len(), "settings": settings,
        "left_out": upload.left_out, "failed": [],
    });
    let failed = match (&input.map, &input.cluster) {
        (Some(id), None) => {
            let map = games.ark_map(id).await?;
            if input.check {
                return Ok(Json(answer));
            }
            put_on(&games, &[map], &upload.values).await
        }
        (None, Some(id)) => {
            games.cluster(id).await?;
            if input.check {
                return Ok(Json(answer));
            }
            games.put_everywhere(id, upload.values).await?
        }
        _ => return Err(Fault::invalid("Choose one map or one cluster")),
    };
    games
        .record(
            &actor,
            "ark.config.import",
            &format!("{:?} {:?}", input.map, input.cluster),
        )
        .await?;
    answer["failed"] = json!(failed);
    Ok(Json(answer))
}

async fn list_presets(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.identity.admin(&headers).await?;
    let mut items: Vec<Value> = READY
        .iter()
        .map(|(id, name, about, values)| {
            json!({"id": id, "name": name, "summary": about, "ready": true, "settings": values.len()})
        })
        .collect();
    items.extend(games.presets().await?.into_iter().map(|(id, name, doc)| {
        json!({"id": id, "name": name, "summary": null, "ready": false, "settings": doc[0].len() + doc[1].len()})
    }));
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetDraft {
    name: String,
    map_id: String,
}

async fn save_preset(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(input): Json<PresetDraft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(Fault::invalid(
            "Give the preset a name of up to 60 characters",
        ));
    }
    let map = games.ark_map(&input.map_id).await?;
    let files = games.read_config(&map).await?;
    let doc: Preset = [0, 1].map(|at| Ini::parse(&files[at].text).whole(at));
    if doc.iter().all(Vec::is_empty) {
        return Err(Fault::conflict("This map has no settings of its own yet"));
    }
    let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
    sqlx::query("INSERT INTO ark_presets(id,name,document) VALUES(?,?,?)")
        .bind(&id)
        .bind(name)
        .bind(serde_json::to_string(&doc).map_err(|_| Fault::internal())?)
        .execute(&games.jobs.db)
        .await?;
    games.record(&actor, "ark.preset.save", name).await?;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({"id": id, "name": name, "summary": null, "ready": false, "settings": doc[0].len() + doc[1].len()}),
        ),
    ))
}

async fn remove_preset(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    let gone = sqlx::query("DELETE FROM ark_presets WHERE id=?")
        .bind(&id)
        .execute(&games.jobs.db)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(Fault::missing());
    }
    games.record(&actor, "ark.preset.delete", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    #[serde(default)]
    maps: Vec<String>,
    /// Instead of single maps: the settings of this cluster.
    cluster: Option<String>,
}

async fn apply_preset(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Apply>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let values: Vec<(usize, String, Vec<String>)> = match READY.iter().find(|p| p.0 == id) {
        Some((_, _, _, values)) => values
            .iter()
            .filter_map(|(key, value)| {
                let lines = if value.is_empty() {
                    vec![]
                } else {
                    vec![(*value).to_owned()]
                };
                Some((ini::known(key)?.0, (*key).to_owned(), lines))
            })
            .collect(),
        None => {
            let (_, _, doc) = games
                .presets()
                .await?
                .into_iter()
                .find(|p| p.0 == id)
                .ok_or_else(Fault::missing)?;
            doc.into_iter()
                .enumerate()
                .flat_map(|(at, list)| list.into_iter().map(move |(key, lines)| (at, key, lines)))
                .collect()
        }
    };
    if input.cluster.is_none() && (input.maps.is_empty() || input.maps.len() > 100) {
        return Err(Fault::invalid("Choose the maps the preset goes on"));
    }
    let mut maps = Vec::new();
    for map in &input.maps {
        maps.push(games.ark_map(map).await?);
    }
    // All maps of a cluster mean the cluster.
    let mut whole = input.cluster.clone();
    if let (None, Some(first)) = (&whole, maps.first())
        && maps.len() > 1
        && games
            .ark_maps(Some(&first.cluster))
            .await?
            .iter()
            .all(|m| input.maps.contains(&m.id))
        && maps.iter().all(|m| m.cluster == first.cluster)
    {
        whole = Some(first.cluster.clone());
    }
    let failed = match &whole {
        Some(cluster) => {
            games.cluster(cluster).await?;
            maps = games.ark_maps(Some(cluster)).await?;
            games.put_everywhere(cluster, values).await?
        }
        None => put_on(&games, &maps, &values).await,
    };
    games
        .record(
            &actor,
            "ark.preset.apply",
            &format!("{id}: {:?} {:?}", input.maps, input.cluster),
        )
        .await?;
    Ok(Json(
        json!({"applied": maps.len() - failed.len(), "failed": failed}),
    ))
}

/// Installed mods and their Workshop time, in a machine's record.
pub type Installed = BTreeMap<u64, i64>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ids_in_what_is_pasted() {
        assert_eq!(
            mod_ids(
                "731604991, https://steamcommunity.com/sharedfiles/filedetails/?id=1404697612&searchtext=x\n731604991 junk 0"
            ),
            [731604991, 1404697612]
        );
        assert!(mod_ids("https://example.com/").is_empty());
    }

    #[test]
    fn reads_a_search_page() {
        let page = r#"<a href="https://steamcommunity.com/sharedfiles/filedetails/?id=12&searchtext=">x</a><a href="filedetails/?id=12"><a href="filedetails/?id=7">"#;
        assert_eq!(listed(page), [12, 7]);
    }

    #[test]
    fn descriptions_lose_their_markup() {
        assert_eq!(
            plain("[b]Building[/b]\r\n\r\n- Stackable"),
            "Building - Stackable"
        );
    }

    #[test]
    fn uploads_are_read_by_their_sections() {
        let wide: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain("[ServerSettings]\r\nxpmultiplier=1\r\nXPMultiplier=4\r\nServerPassword=x\r\nServerAdminPassword=y\r\nMine=5\r\nEmpty=\r\n[SessionSettings]\r\nSessionName=Z\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let game = b"[/Script/ShooterGame.ShooterGameMode]\nEggHatchSpeedMultiplier=9\nLevelExperienceRampOverrides=(a)\nLevelExperienceRampOverrides=(b)\n".to_vec();
        let upload = read_upload(&[("my old file.ini".into(), wide), ("x".into(), game)]).unwrap();
        let mut values = upload.values;
        values.sort();
        let row = |at: usize, key: &str, v: &[&str]| {
            (
                at,
                key.to_owned(),
                v.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            values,
            [
                row(0, "Mine", &["5"]),
                row(1, "EggHatchSpeedMultiplier", &["9"]),
                row(1, "LevelExperienceRampOverrides", &["(a)", "(b)"]),
                row(0, "XPMultiplier", &["4"]),
            ]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
        );
        assert_eq!(upload.left_out, ["ServerAdminPassword", "ServerPassword"]);
        assert!(read_upload(&[("a.txt".into(), b"hello".to_vec())]).is_err());
        assert!(read_upload(&[("a.png".into(), vec![0, 1, 2])]).is_err());
        assert!(read_upload(&[("e.ini".into(), b"[ServerSettings]\n".to_vec())]).is_err());
    }

    #[test]
    fn mods_get_pages_from_what_is_known() {
        let page = |id, title: &str, text: &str| ModPage {
            id,
            title: title.into(),
            named: ini::named(text),
        };
        let pages = [
            page(
                5,
                "Death Recovery",
                "[DeathRecovery]\nDelayTimer=15\nUseOnce=true",
            ),
            page(6, "Quiet", ""),
        ];
        let present = [
            "deathrecovery::delaytimer",
            "Loose::Thing",
            "StructuresPlus::NewOne",
        ]
        .map(String::from);
        let found = describe_settings(
            &[5, 6],
            &pages,
            &present,
            |_, key| json!({"value": present.iter().any(|p| p == key).then_some("7")}),
        );
        let of = |area: &str| -> Vec<String> {
            let rows = found.iter().filter(|s| s["area"] == area);
            rows.map(|s| {
                format!(
                    "{} {} {}",
                    s["key"].as_str().unwrap(),
                    s["kind"].as_str().unwrap(),
                    s["value"]
                )
            })
            .collect()
        };
        assert_eq!(
            of("Death Recovery"),
            [
                "deathrecovery::delaytimer number \"7\"",
                "DeathRecovery::UseOnce bool null"
            ]
        );
        assert_eq!(of("Loose"), ["Loose::Thing number \"7\""]);
        assert!(
            of("StructuresPlus").len() > 200
                && of("StructuresPlus").last().unwrap().contains("NewOne")
        );
        assert!(of("Dino Storage v2").is_empty() && of("Game").len() > 200);
        assert_eq!(unknown_mods(&pages, &found), ["Quiet"]);
    }

    #[test]
    fn older_lines_become_settings() {
        let line = |v: &[&str]| (0, v.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>());
        let mut doc = ClusterDoc::default();
        doc.rules.insert("AdminLogging".into(), "True".into());
        doc.extra.insert("AdminLogging".into(), line(&["False"]));
        doc.extra.insert("PreventDiseases".into(), line(&["True"]));
        doc.extra.insert("Mine".into(), line(&["1", "2"]));
        doc.extra.insert(
            "[DinoStorage2]".into(),
            line(&["SoulTrapDelay=0.25", "NewOne=5", "ExcludeTag="]),
        );
        doc.extra.insert("[Other]".into(), line(&["A=1"]));
        adopt(&mut doc);
        let rules: Vec<_> = doc.rules.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(
            rules,
            [
                "AdminLogging=True",
                "DinoStorage2::ExcludeTag=",
                "DinoStorage2::NewOne=5",
                "DinoStorage2::SoulTrapDelay=0.25",
                "Other::A=1",
                "PreventDiseases=True"
            ]
        );
        assert_eq!(doc.extra.keys().collect::<Vec<_>>(), ["Mine"]);
        // Again it changes nothing, and a map gets them in their own section.
        let before = doc.rules.clone();
        adopt(&mut doc);
        assert_eq!(doc.rules, before);
        let text = settle(&doc, &MapDoc::default(), 0, "");
        assert!(
            text.contains("[DinoStorage2]\nExcludeTag=\nNewOne=5\nSoulTrapDelay=0.25"),
            "{text}"
        );
        assert_eq!(settle(&doc, &MapDoc::default(), 0, &text), text);
        assert_eq!(settle(&doc, &MapDoc::default(), 1, ""), "");
    }

    #[test]
    fn cluster_settings_reach_a_map_unless_it_has_its_own() {
        let mut cluster = ClusterDoc::default();
        let mut map = MapDoc::default();
        let start = "[ServerSettings]\nXPMultiplier=1.000000\nMine=5\n";
        assert_eq!(settle(&cluster, &map, 0, start), start);
        cluster.rules.insert("XPMultiplier".into(), "3".into());
        let text = settle(&cluster, &map, 0, start);
        assert!(text.contains("XPMultiplier=3") && text.contains("Mine=5"));
        // The other file and the game's way to write the number stay as they are.
        assert_eq!(settle(&cluster, &map, 1, ""), "");
        let written = "[ServerSettings]\nXPMultiplier=3.000000\n";
        assert_eq!(settle(&cluster, &map, 0, written), written);
        // A value of its own stays, and without one it follows the cluster again.
        let value = |v: &[&str]| {
            vec![(
                0,
                "XPMultiplier".to_owned(),
                v.iter().map(|v| (*v).to_owned()).collect(),
            )]
        };
        note_own(&cluster, &mut map, &value(&["5"]));
        assert!(map.own.contains("XPMultiplier"));
        assert_eq!(settle(&cluster, &map, 0, start), start);
        note_own(&cluster, &mut map, &value(&[]));
        assert!(map.own.is_empty());
        note_own(&cluster, &mut map, &value(&["3.0"]));
        assert!(map.own.is_empty());
        // Given up by the cluster, it leaves the maps that had it from there.
        map.applied.insert("XPMultiplier".into());
        cluster.rules.clear();
        assert_eq!(
            settle(&cluster, &map, 0, written).trim(),
            "[ServerSettings]"
        );
    }
}
