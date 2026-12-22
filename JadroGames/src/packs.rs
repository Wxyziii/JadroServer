//! Modpacks: reading their archives, installing, and the owner's changes on top.

use crate::{
    Game, Games,
    addons::{Addon, Choice, Jar, Step, on_disk, still_fits},
    content::KEPT,
    software,
    transfer::Content,
    web::{Remote, Saved, Scratch, disk},
};
use jadro_containers::contract::valid_path;
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const EXPANDED: u64 = 4 << 30;
const ENTRIES: usize = 50_000;
/// The only places the format lets a pack download from.
const PACK_HOSTS: [&str; 4] = [
    "https://cdn.modrinth.com/",
    "https://github.com/",
    "https://raw.githubusercontent.com/",
    "https://gitlab.com/",
];

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Pack {
    pub name: String,
    pub version: String,
    pub version_id: Option<String>,
    pub source: String,
    pub project: Option<String>,
    pub page: Option<String>,
    pub icon: Option<String>,
    pub files: Vec<PackFile>,
    /// Files the pack brings that aren't mods.
    pub overrides: BTreeSet<String>,
    /// Those the owner changed.
    pub edited: BTreeSet<String>,
    /// What couldn't be installed or kept, for the person to read.
    pub problems: Vec<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct PackFile {
    pub path: String,
    pub name: String,
    pub version: String,
    pub version_id: Option<String>,
    pub project: Option<String>,
    /// None for a file inside the archive.
    pub url: Option<String>,
    pub sha1: String,
    pub sha512: String,
    pub size: u64,
    pub client_side: String,
    pub server: bool,
}
impl PackFile {
    fn is_mod(&self) -> bool {
        self.server && self.path.starts_with("mods/") && self.path.ends_with(".jar")
    }
    /// Whether an installed addon is this file or another version of it.
    fn is(&self, source: &str, path: &str, addon: &Addon) -> bool {
        match (&self.project, &addon.project) {
            (Some(a), Some(b)) => a == b && (addon.source == source || addon.source == "modrinth"),
            _ => self.path == path,
        }
    }
}

struct Change {
    kind: &'static str,
    name: String,
    from: Option<String>,
    to: Option<String>,
    /// What it is about: a path.
    path: String,
}
impl Change {
    fn id(&self) -> String {
        let hash = sha2::Sha256::digest(format!("{}:{}", self.kind, self.path));
        hex::encode(&hash[..8])
    }
}

/// A pack's archive, read and unpacked into a scratch folder.
#[derive(Default)]
struct Archive {
    name: String,
    version: String,
    game: String,
    kind: String,
    loader: Option<String>,
    files: Vec<PackFile>,
    /// CurseForge names files only by ID.
    curseforge: Vec<(String, String)>,
    /// Path in the server's folder, and where it was unpacked to.
    inside: BTreeMap<String, PathBuf>,
    /// What was left out, for the person to read.
    notes: Vec<String>,
    /// The pack's own server lets players fly, which many of its mods do.
    flight: bool,
}

fn unsafe_pack() -> Fault {
    Fault::invalid("The modpack contains paths that aren't allowed")
}

/// What a ready-made server is made of. Such archives have no index: they are a server's folder,
/// with its loader's libraries or the scripts that start it.
#[derive(Debug, PartialEq)]
struct Ready {
    /// The folder around it, when the archive has one, with its slash.
    folder: String,
    kind: &'static str,
    game: String,
    loader: String,
}

/// The run of digits, dots and letters a version is made of, from the start of `text`.
fn version_at(text: &str) -> &str {
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || ".-_+".contains(c)))
        .unwrap_or(text.len());
    text[..end].trim_end_matches(['.', '-'])
}

/// NeoForge's versions say which Minecraft they are for: 21.1.90 is for 1.21.1.
fn neoforge_game(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    let (major, minor) = (parts.next()?, parts.next()?);
    let number = |part: &str| part.parse::<u32>().ok();
    match (number(major)?, number(minor)?) {
        (major @ 20..=25, 0) => Some(format!("1.{major}")),
        (major @ 20..=25, minor) => Some(format!("1.{major}.{minor}")),
        _ => None,
    }
}

/// Finds the loader in the names of an archive's files and in its short text files at the top.
fn ready_server(names: &[String], texts: &[(String, String)]) -> Option<Ready> {
    let folder = names
        .iter()
        .filter_map(|name| name.find("mods/").map(|at| &name[..at]))
        .filter(|folder| folder.is_empty() || folder.ends_with('/'))
        .min_by_key(|folder| folder.len())?
        .to_owned();
    if folder.matches('/').count() > 1 {
        return None;
    }
    let ready = |kind, game: &str, loader: &str| {
        (!game.is_empty() && !loader.is_empty()).then(|| Ready {
            folder: folder.clone(),
            kind,
            game: game.into(),
            loader: loader.into(),
        })
    };
    let own = names.iter().filter_map(|n| n.strip_prefix(&folder));
    let mut lines: Vec<&str> = own.filter(|n| !n.starts_with("mods/")).collect();
    let game_file = lines.iter().find_map(|line| {
        line.strip_prefix("libraries/net/minecraft/server/")
            .map(version_at)
            .filter(|v| v.starts_with("1.") && !v.contains('-'))
    });
    for (name, text) in texts {
        if name.strip_prefix(&folder).is_some_and(|n| !n.contains('/')) {
            lines.extend(text.lines());
        }
    }
    // Paths of the loader's own files, and the names of its installers.
    for line in &lines {
        for mark in ["net/minecraftforge/forge/", "forge-"] {
            for (at, _) in line.match_indices(mark) {
                if mark == "forge-" && line[..at].ends_with(|c: char| c.is_alphanumeric()) {
                    continue;
                }
                let found = version_at(&line[at + mark.len()..]);
                let mut parts = found.split('-');
                if let (Some(game), Some(loader)) = (parts.next(), parts.next())
                    && game.starts_with("1.")
                    && loader.starts_with(|c: char| c.is_ascii_digit())
                {
                    return ready("forge", game, loader);
                }
            }
        }
        for mark in ["net/neoforged/neoforge/", "neoforge-"] {
            if let Some(at) = line.find(mark) {
                let found = version_at(&line[at + mark.len()..]);
                let found = found
                    .trim_end_matches(".jar")
                    .trim_end_matches("-installer");
                if let Some(game) = neoforge_game(found) {
                    return ready("neoforge", &game, found);
                }
            }
        }
        if let (Some(at), Some(game)) = (line.find("net/fabricmc/fabric-loader/"), game_file) {
            let found = version_at(&line[at + "net/fabricmc/fabric-loader/".len()..]);
            return ready("fabric", game, found);
        }
    }
    // Settings of the scripts many packs come with: NAME=value.
    let value = |keys: &[&str]| {
        lines.iter().find_map(|line| {
            let line = line.trim().trim_start_matches("export ");
            let line = line.trim_start_matches("set ").trim_start_matches('"');
            let (key, value) = line.split_once('=')?;
            keys.contains(&key.trim().to_ascii_uppercase().as_str())
                .then(|| version_at(value.trim().trim_matches(['"', '\''])))
                .filter(|v| !v.is_empty())
        })
    };
    let game = value(&["MINECRAFT_VERSION", "MC_VERSION", "MCVER"]).or(game_file);
    if let Some(version) = value(&["NEOFORGE_VERSION"]) {
        return ready("neoforge", &neoforge_game(version)?, version);
    }
    let loader = value(&[
        "MODLOADER_VERSION",
        "LOADER_VERSION",
        "FORGE_VERSION",
        "FABRIC_LOADER_VERSION",
    ])?;
    let kind = match value(&["MODLOADER", "MOD_LOADER"])
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("forge") => "forge",
        Some("neoforge") => "neoforge",
        Some("fabric") => "fabric",
        None if value(&["FORGE_VERSION"]).is_some() => "forge",
        None if value(&["FABRIC_LOADER_VERSION"]).is_some() => "fabric",
        _ => return None,
    };
    let loader = loader
        .rsplit_once('-')
        .map_or(loader, |(_, version)| version);
    ready(kind, game?, loader)
}

/// What a ready-made server brings that Jadro has its own of: the loader, the scripts that start
/// it, and lists of people.
fn not_ours(path: &str) -> bool {
    let folder = path.split('/').next().unwrap_or(path);
    if path.contains('/') {
        return matches!(
            folder,
            "libraries" | "logs" | "crash-reports" | "versions" | ".fabric" | "backups"
        );
    }
    let end = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        end.as_str(),
        "jar" | "sh" | "bat" | "ps1" | "cmd" | "exe" | "log"
    ) || matches!(
        path,
        "user_jvm_args.txt"
            | "variables.txt"
            | "ops.json"
            | "whitelist.json"
            | "banned-players.json"
            | "banned-ips.json"
            | "usercache.json"
    )
}

fn read_archive(file: &Path, scratch: &Path) -> Reply<Archive> {
    let broken = |_| Fault::invalid("The modpack can't be opened");
    let data = std::fs::File::open(file).map_err(disk)?;
    let mut zip = zip::ZipArchive::new(data).map_err(broken)?;
    if zip.len() > ENTRIES {
        return Err(Fault::invalid("The modpack has too many files"));
    }
    let mut index = |name: &str| -> Option<Value> {
        let mut text = Vec::new();
        zip.by_name(name)
            .ok()?
            .take(32 << 20)
            .read_to_end(&mut text)
            .ok()?;
        serde_json::from_slice(&text).ok()
    };
    let mut out = Archive::default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let (mut ready, mut worlds) = (false, Vec::<String>::new());
    let prefixes: Vec<String> = if let Some(pack) = index("modrinth.index.json") {
        out.name = text(&pack["name"]);
        out.version = text(&pack["versionId"]);
        let needs = &pack["dependencies"];
        out.game = text(&needs["minecraft"]);
        for (key, kind) in [
            ("fabric-loader", "fabric"),
            ("neoforge", "neoforge"),
            ("forge", "forge"),
            ("quilt-loader", "quilt"),
        ] {
            if let Some(version) = needs[key].as_str() {
                out.kind = kind.into();
                out.loader = Some(version.into());
            }
        }
        for f in pack["files"].as_array().into_iter().flatten() {
            let path = text(&f["path"]);
            if path.is_empty() || !valid_path(&path) {
                return Err(unsafe_pack());
            }
            let mut urls = f["downloads"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let url = urls.find(|u| PACK_HOSTS.iter().any(|h| u.starts_with(h)));
            let url = url.ok_or_else(|| {
                Fault::invalid(format!(
                    "The modpack downloads “{path}” from a site that isn't allowed"
                ))
            })?;
            let sha512 = f["hashes"]["sha512"]
                .as_str()
                .ok_or_else(|| Fault::invalid("The modpack has files without a checksum"))?;
            // https://cdn.modrinth.com/data/<project>/versions/<version>/<file>
            let parts: Vec<_> = url
                .strip_prefix(PACK_HOSTS[0])
                .map(|u| u.split('/').collect())
                .unwrap_or_default();
            let (project, version) = match parts[..] {
                ["data", project, "versions", version, _] => {
                    (Some(project.to_owned()), Some(version.to_owned()))
                }
                _ => (None, None),
            };
            let name = path
                .rsplit('/')
                .next()
                .unwrap_or(&path)
                .trim_end_matches(".jar")
                .to_owned();
            out.files.push(PackFile {
                name,
                version: "unknown".into(),
                version_id: version,
                project,
                url: Some(url.into()),
                sha1: text(&f["hashes"]["sha1"]),
                sha512: sha512.into(),
                size: f["fileSize"].as_u64().unwrap_or(0),
                client_side: f["env"]["client"].as_str().unwrap_or("unknown").into(),
                server: f["env"]["server"] != "unsupported",
                path,
            });
        }
        vec!["overrides/".into(), "server-overrides/".into()]
    } else if let Some(pack) =
        index("manifest.json").filter(|p| p["manifestType"] == "minecraftModpack")
    {
        out.name = text(&pack["name"]);
        out.version = text(&pack["version"]);
        out.game = text(&pack["minecraft"]["version"]);
        let loaders = pack["minecraft"]["modLoaders"]
            .as_array()
            .into_iter()
            .flatten();
        let primary = loaders
            .max_by_key(|l| l["primary"] == true)
            .and_then(|l| l["id"].as_str());
        if let Some((kind, version)) = primary.and_then(|id| id.split_once('-')) {
            out.kind = kind.into();
            out.loader = Some(version.into());
        }
        for f in pack["files"].as_array().into_iter().flatten() {
            out.curseforge
                .push((f["projectID"].to_string(), f["fileID"].to_string()));
        }
        vec![format!(
            "{}/",
            pack["overrides"].as_str().unwrap_or("overrides")
        )]
    } else {
        let names: Vec<String> = zip.file_names().map(str::to_owned).collect();
        let mut texts = Vec::new();
        for name in &names {
            let end = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if name.matches('/').count() < 2
                && [
                    "sh",
                    "bat",
                    "ps1",
                    "txt",
                    "cfg",
                    "conf",
                    "env",
                    "properties",
                ]
                .contains(&end.as_str())
                && texts.len() < 40
            {
                let mut text = Vec::new();
                if let Ok(entry) = zip.by_name(name)
                    && entry.take(256 << 10).read_to_end(&mut text).is_ok()
                {
                    texts.push((name.clone(), String::from_utf8_lossy(&text).into_owned()));
                }
            }
        }
        let found = ready_server(&names, &texts).ok_or_else(|| {
            Fault::invalid(
                "Jadro can't tell which Minecraft and mod loader this file is for. Use the modpack's own file from Modrinth or CurseForge, or its server pack",
            )
        })?;
        out.flight = texts.iter().any(|(name, text)| {
            name.strip_prefix(&found.folder) == Some("server.properties")
                && crate::content::properties(text)
                    .contains(&("allow-flight".into(), "true".into()))
        });
        out.kind = found.kind.into();
        out.game = found.game;
        out.loader = Some(found.loader);
        // A world in the pack never replaces the server's.
        worlds = names
            .iter()
            .filter_map(|n| n.strip_prefix(&found.folder)?.strip_suffix("level.dat"))
            .filter(|folder| folder.matches('/').count() == 1)
            .map(str::to_owned)
            .collect();
        for world in &worlds {
            out.notes.push(format!(
                "The pack brings the world “{}”, which was left out. Add it under Worlds if you want to play it",
                world.trim_end_matches('/')
            ));
        }
        ready = true;
        vec![found.folder]
    };
    if out.kind == "quilt" {
        return Err(Fault::invalid("Modpacks for Quilt aren't supported yet"));
    }
    if !software::takes_mods(&out.kind) || out.game.is_empty() {
        return Err(Fault::invalid(
            "The modpack doesn't say which Minecraft and loader it needs",
        ));
    }
    let mut left = EXPANDED;
    // The folders are applied in their order, so a server's own file wins.
    for prefix in &prefixes {
        for number in 0..zip.len() {
            let mut entry = zip.by_index(number).map_err(broken)?;
            let name = entry.name().to_owned();
            let Some(path) = name.strip_prefix(prefix.as_str()).map(str::to_owned) else {
                continue;
            };
            if entry.is_dir() {
                continue;
            }
            if ready && (not_ours(&path) || worlds.iter().any(|w| path.starts_with(w.as_str()))) {
                continue;
            }
            let link = entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000);
            if path.is_empty() || !valid_path(&path) || link {
                return Err(unsafe_pack());
            }
            // The owner agreed to the EULA, not the pack's author; ports and the server's own
            // settings aren't the pack's either.
            if matches!(
                path.as_str(),
                "eula.txt" | "server.properties" | "server.jar"
            ) || path.starts_with(".jadro")
            {
                continue;
            }
            let target = scratch.join(format!("inside-{}", uuid::Uuid::new_v4()));
            let mut file = std::fs::File::create(&target).map_err(disk)?;
            // Counts what really comes out, whatever the archive claims.
            let size = std::io::copy(&mut (&mut entry).take(left + 1), &mut file)
                .map_err(|_| broken(zip::result::ZipError::FileNotFound))?;
            left = left
                .checked_sub(size)
                .ok_or_else(|| Fault::invalid("The modpack is too large when unpacked"))?;
            out.inside.insert(path, target);
        }
    }
    Ok(out)
}

fn digests(file: &Path) -> std::io::Result<Saved> {
    let mut data = Vec::new();
    std::fs::File::open(file)?.read_to_end(&mut data)?;
    Ok(Saved {
        path: file.to_owned(),
        size: data.len() as u64,
        sha1: hex::encode(sha1::Sha1::digest(&data)),
        sha512: hex::encode(sha2::Sha512::digest(&data)),
    })
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Fault::internal())?
}

impl Games {
    pub(crate) fn pack_file(&self, id: &str) -> PathBuf {
        self.root.join("packs").join(id)
    }

    /// How the server differs from its pack.
    fn differences(&self, pack: &Pack, addons: &[crate::addons::Stored]) -> Vec<Change> {
        let mut out = Vec::new();
        let files: Vec<_> = pack.files.iter().filter(|f| f.is_mod()).collect();
        for (_, path, addon) in addons {
            if !addon.from_pack && !files.iter().any(|f| f.is(&pack.source, path, addon)) {
                out.push(Change {
                    kind: "added",
                    name: addon.name.clone(),
                    from: None,
                    to: None,
                    path: path.clone(),
                });
            }
        }
        for file in files {
            let change = |kind, name: &str, from, to| Change {
                kind,
                name: name.into(),
                from,
                to,
                path: file.path.clone(),
            };
            match addons
                .iter()
                .find(|(_, path, a)| file.is(&pack.source, path, a))
            {
                None => out.push(change("removed", &file.name, None, None)),
                Some((_, _, a)) => {
                    if a.sha512 != file.sha512 {
                        out.push(change(
                            "version",
                            &a.name,
                            Some(file.version.clone()),
                            Some(a.version.clone()),
                        ));
                    }
                    if !a.enabled {
                        out.push(change("disabled", &a.name, None, None));
                    }
                }
            }
        }
        for path in &pack.edited {
            out.push(Change {
                kind: "config",
                name: path.clone(),
                from: None,
                to: None,
                path: path.clone(),
            });
        }
        out
    }

    pub(crate) async fn modpack(&self, game: &Game) -> Reply<Value> {
        let pack = game.doc.pack.as_ref().ok_or_else(Fault::missing)?;
        let addons = self.stored_addons(&game.id).await?;
        let mut update = None;
        if let (Some(project), Some(current)) = (&pack.project, &pack.version_id)
            && let Ok(versions) = self.web.versions(&pack.source, project, None).await
        {
            // Packs often publish a version for each Minecraft version. Moving to another one
            // is the owner's decision, in the list of versions.
            let fit = game.fit();
            let newer = versions.into_iter().take_while(|v| v.id != *current);
            update = newer
                .filter(|v| v.channel == "release" && v.fits(&fit))
                .map(|v| (v.name, v.id))
                .next();
        }
        let changes: Vec<_> = self
            .differences(pack, &addons)
            .iter()
            .map(|c| json!({"id":c.id(),"kind":c.kind,"name":c.name,"from":c.from,"to":c.to}))
            .collect();
        Ok(
            json!({"name":pack.name,"version":pack.version,"source":pack.source,"project":pack.project,
            "game_version":game.doc.version,"loader":software::name(&game.doc.kind),"mods":addons.len(),
            "update_available":update.as_ref().map(|u| &u.0),"update_version":update.as_ref().map(|u| &u.1),
            "page_url":pack.page,"icon":self.web.icon(pack.icon.as_deref()),"changes":changes,
            "problems":pack.problems}),
        )
    }

    /// Names and versions of the files a pack lists, from the site they come from.
    async fn name_files(&self, files: &mut [PackFile]) {
        let ids = |pick: &dyn Fn(&PackFile) -> Option<String>| {
            files
                .iter()
                .filter_map(pick)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let (projects, versions) = (ids(&|f| f.project.clone()), ids(&|f| f.version_id.clone()));
        // A pack still works without them; only the names are plainer.
        let projects = self
            .web
            .projects("modrinth", &projects)
            .await
            .unwrap_or_default();
        let versions = self
            .web
            .exact("modrinth", &versions)
            .await
            .unwrap_or_default();
        for file in files {
            if let Some(project) = file.project.as_ref().and_then(|id| projects.get(id)) {
                file.name = project.name.clone();
            }
            if let Some(version) = versions
                .iter()
                .find(|v| Some(&v.id) == file.version_id.as_ref())
            {
                file.version = version.name.clone();
            }
        }
    }

    pub(crate) async fn install_pack(&self, id: &str, choice: &Choice, keep: bool) -> Reply<()> {
        let mut game = self.find(id).await?;
        if self.running(&game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        let scratch = Scratch::new(&self.root)?;
        let mut pack = Pack::default();
        let file = if let Some(upload) = &choice.upload {
            let (name, saved) = self.uploaded(id, upload).await?;
            pack.source = "file".into();
            pack.name = name
                .rsplit_once('.')
                .map_or(name.clone(), |n| n.0.to_owned());
            saved.path
        } else {
            let (source, project, version) = choice.parts()?;
            let candidate = self.web.version(source, project, version).await?;
            let projects = self.web.projects(source, &[project.to_owned()]).await?;
            let project = projects.get(project).ok_or_else(Fault::missing)?;
            let remote = candidate.file.ok_or_else(|| {
                Fault::conflict("The author doesn't let other apps download this modpack. Download it from its page, then upload it here")
            })?;
            pack.source = source.into();
            pack.name = project.name.clone();
            pack.version = candidate.name;
            pack.version_id = Some(candidate.id);
            pack.project = Some(project.id.clone());
            pack.page = project.page.clone();
            pack.icon = project.icon.clone();
            self.web
                .download(&remote, &scratch.0.join("pack"))
                .await?
                .path
        };
        let (from, to) = (file.clone(), scratch.0.clone());
        let mut archive = blocking(move || read_archive(&from, &to)).await?;
        if pack.source == "file" {
            if !archive.name.is_empty() {
                pack.name = archive.name.chars().take(100).collect();
            }
            pack.version = archive.version.chars().take(100).collect();
        }
        if game.doc.installed
            && software::compare(&archive.game, &game.doc.version).is_lt()
            && !self.worlds(&game).await?.is_empty()
        {
            return Err(Fault::conflict(format!(
                "This modpack is for Minecraft {}, which can't open this server's world. Make a new server for it",
                archive.game
            )));
        }
        pack.problems.append(&mut archive.notes);
        self.add_curseforge(&mut archive, &mut pack).await?;
        self.name_files(&mut archive.files).await;

        // What the owner changed, before anything moves.
        let before = if game.doc.image.is_empty() {
            Vec::new()
        } else {
            self.sync_addons(&game).await?
        };
        let old = game.doc.pack.clone().unwrap_or_default();
        let changes = if keep {
            self.differences(&old, &before)
        } else {
            Vec::new()
        };
        let same = |file: &PackFile, path: &str| {
            file.path == path
                || old
                    .files
                    .iter()
                    .any(|o| o.path == path && o.project.is_some() && o.project == file.project)
        };
        let changed = |kind: &str, file: &PackFile| {
            changes
                .iter()
                .any(|c| c.kind == kind && same(file, &c.path))
        };

        // Everything is downloaded and checked before the server is touched.
        let wanted: Vec<PackFile> = archive
            .files
            .iter()
            .filter(|f| f.server && f.url.is_some() && !(f.is_mod() && changed("removed", f)))
            .cloned()
            .collect();
        let remotes = wanted
            .iter()
            .map(|f| Remote {
                url: f.url.clone().unwrap_or_default(),
                sha1: Some(f.sha1.clone()).filter(|h| !h.is_empty()),
                sha512: Some(f.sha512.clone()).filter(|h| !h.is_empty()),
                ..Default::default()
            })
            .collect();
        let saved = self.download_all(&scratch, remotes).await?;
        if !game.doc.image.is_empty() {
            self.back_up(&game, "modpack").await?;
        }

        let previous = game.doc.clone();
        if !game.doc.installed
            || (&game.doc.kind, &game.doc.version, &game.doc.loader)
                != (&archive.kind, &archive.game, &archive.loader)
        {
            self.change(id, |g| {
                g.doc.kind = archive.kind.clone();
                g.doc.version = archive.game.clone();
                g.doc.loader = archive.loader.clone();
            })
            .await?;
            match self.install(id).await {
                Ok(next) => game = next,
                Err(fault) => {
                    self.change(id, |g| {
                        g.doc.kind = previous.kind;
                        g.doc.version = previous.version;
                        g.doc.loader = previous.loader;
                        g.doc.installed = false;
                    })
                    .await?;
                    return Err(fault);
                }
            }
        }

        // The old pack's files make way; the owner's own stay if asked to.
        let gone: Vec<_> = before
            .iter()
            .filter(|(_, path, a)| {
                !keep || a.from_pack || old.files.iter().any(|f| f.is(&old.source, path, a))
            })
            .collect();
        self.remove(
            &game,
            gone.iter()
                .map(|(_, path, a)| on_disk(path, a.enabled))
                .collect(),
        )
        .await?;
        for (_, path, _) in &gone {
            self.forget_addon(id, path).await?;
        }

        let mut contents = Vec::new();
        let mut rows = Vec::new();
        for (file, mut saved) in wanted.into_iter().zip(saved) {
            let enabled = !(file.is_mod() && changed("disabled", &file));
            let path = saved.path.clone();
            if file.is_mod() {
                if let Some(listed) = archive.files.iter_mut().find(|f| f.path == file.path) {
                    listed.sha512 = saved.sha512.clone();
                    listed.sha1 = saved.sha1.clone();
                }
                saved.path = PathBuf::new();
                rows.push((
                    file.path.clone(),
                    Addon {
                        name: file.name,
                        version: file.version,
                        version_id: file.version_id,
                        source: if file.project.is_none() {
                            "file".into()
                        } else if pack.source == "curseforge" {
                            "curseforge".into()
                        } else {
                            "modrinth".into()
                        },
                        page: file
                            .project
                            .as_ref()
                            .filter(|_| pack.source != "curseforge")
                            .map(|p| format!("https://modrinth.com/mod/{p}")),
                        project: file.project,
                        enabled,
                        from_pack: true,
                        client_side: file.client_side,
                        sha1: saved.sha1,
                        sha512: saved.sha512,
                        url: file.url,
                        size: saved.size,
                        ..Default::default()
                    },
                ));
            }
            contents.push((on_disk(&file.path, enabled), Content::File(path)));
        }
        for (path, file) in std::mem::take(&mut archive.inside) {
            if path.starts_with("mods/") && path.ends_with(".jar") && !path[5..].contains('/') {
                let name = path[5..].to_owned();
                let (saved, jar) = blocking(move || {
                    let jar = crate::addons::inspect(&file).unwrap_or_else(|_| Jar::default());
                    Ok((digests(&file).map_err(disk)?, jar))
                })
                .await?;
                let mut addon = Addon::from_file(&name, &saved, jar);
                let file = PackFile {
                    path: path.clone(),
                    name: addon.name.clone(),
                    version: addon.version.clone(),
                    sha1: saved.sha1.clone(),
                    sha512: saved.sha512.clone(),
                    size: saved.size,
                    client_side: "unknown".into(),
                    server: true,
                    ..Default::default()
                };
                if !changed("removed", &file) {
                    addon.enabled = !changed("disabled", &file);
                    addon.from_pack = true;
                    contents.push((on_disk(&path, addon.enabled), Content::File(saved.path)));
                    rows.push((path, addon));
                }
                archive.files.push(file);
            } else {
                pack.overrides.insert(path.clone());
                if keep && old.edited.contains(&path) {
                    pack.edited.insert(path);
                } else {
                    contents.push((path, Content::File(file)));
                }
            }
        }
        self.unpack(&game, &scratch.0, contents).await?;
        for (path, addon) in &rows {
            self.store_addon(id, path, addon).await?;
        }
        pack.files = archive.files;
        self.reapply(&game, &mut pack, &old, &before, &changes)
            .await?;
        tokio::fs::copy(&file, self.pack_file(id))
            .await
            .map_err(disk)?;
        self.change(id, |g| {
            g.doc.pack = Some(pack);
            if archive.flight {
                g.doc.pending.insert("allow-flight".into(), "true".into());
            }
        })
        .await?;
        if let Some(upload) = &choice.upload {
            self.drop_upload(upload).await;
        }
        Ok(())
    }

    /// Looks up the files a CurseForge pack names. What can't be had is reported by name.
    async fn add_curseforge(&self, archive: &mut Archive, pack: &mut Pack) -> Reply<()> {
        if archive.curseforge.is_empty() {
            return Ok(());
        }
        let (projects, files): (Vec<_>, Vec<_>) = archive.curseforge.iter().cloned().unzip();
        let found = self.web.exact("curseforge", &files).await?;
        let names = self.web.projects("curseforge", &projects).await?;
        for (project, id) in &archive.curseforge {
            let name = names
                .get(project)
                .map_or_else(|| format!("Project {project}"), |p| p.name.clone());
            let Some(version) = found.iter().find(|v| v.id == *id) else {
                pack.problems
                    .push(format!("{name} isn't on CurseForge any more"));
                continue;
            };
            let Some(remote) = &version.file else {
                pack.problems.push(format!("{name}: its author doesn't let other apps download it. Download {} from its page, then upload it here", version.file_name));
                continue;
            };
            let Ok(file) = crate::addons::jar_name(&version.file_name) else {
                // Resource packs and the like are for players only.
                continue;
            };
            archive.files.push(PackFile {
                path: format!("mods/{file}"),
                name,
                version: version.name.clone(),
                version_id: Some(id.clone()),
                project: Some(project.clone()),
                url: Some(remote.url.clone()),
                sha1: remote.sha1.clone().unwrap_or_default(),
                sha512: String::new(),
                size: version.size,
                client_side: "unknown".into(),
                server: !version.client_only,
            });
        }
        // Both tables use the same IDs, so a pack's own page stays on its site.
        pack.source = "curseforge".into();
        Ok(())
    }

    /// The owner's other versions and own mods, on the pack that is there now.
    async fn reapply(
        &self,
        game: &Game,
        pack: &mut Pack,
        old: &Pack,
        before: &[crate::addons::Stored],
        changes: &[Change],
    ) -> Reply<()> {
        let fit = game.fit();
        let mut steps = Vec::new();
        for (id, path, addon) in before {
            let own = changes.iter().any(|c| c.kind == "added" && c.path == *path);
            let file = old.files.iter().find(|f| f.is(&old.source, path, addon));
            let version = file.is_some_and(|f| {
                changes
                    .iter()
                    .any(|c| c.kind == "version" && c.path == f.path)
            });
            if !own && !version {
                continue;
            }
            let now = pack
                .files
                .iter()
                .find(|f| f.is_mod() && f.is(&pack.source, path, addon));
            if own && now.is_some() {
                // The pack brings it itself now.
                if now.is_some_and(|f| f.path != *path) {
                    self.delete_addon(game, (id.clone(), path.clone(), addon.clone()))
                        .await?;
                }
                continue;
            }
            let (Some(project), Some(current)) = (&addon.project, &addon.version_id) else {
                if version {
                    pack.problems.push(format!(
                        "{}: the pack's version is used again. Upload yours once more to change it",
                        addon.name
                    ));
                }
                continue;
            };
            let exact = self.web.version(&addon.source, project, current).await.ok();
            let mut next = exact.filter(|v| still_fits(v, &fit));
            if own && next.is_some() {
                continue;
            }
            if next.is_none() && (own || now.is_none()) {
                let versions = self
                    .web
                    .versions(&addon.source, project, Some(&fit))
                    .await
                    .unwrap_or_default();
                next = versions.into_iter().find(|v| still_fits(v, &fit));
            }
            match next {
                Some(candidate) => {
                    let ids = [project.clone()];
                    let mut projects = self.web.projects(&addon.source, &ids).await?;
                    if let Some(project) = projects.remove(&ids[0]) {
                        steps.push(Step {
                            candidate,
                            project,
                            chosen: true,
                        });
                    }
                }
                None if own => {
                    let problem = format!(
                        "There is no version for {} {}, so it was turned off",
                        software::name(&fit.kind),
                        fit.game
                    );
                    pack.problems.push(format!("{}: {problem}", addon.name));
                    self.enable_addon(game, (id.clone(), path.clone(), addon.clone()), false)
                        .await?;
                    let addon = Addon {
                        enabled: false,
                        problems: vec![problem],
                        ..addon.clone()
                    };
                    self.store_addon(&game.id, path, &addon).await?;
                }
                None => pack.problems.push(format!(
                    "{}: your version isn't for {} {}, so the pack's is used",
                    addon.name,
                    software::name(&fit.kind),
                    fit.game
                )),
            }
        }
        self.install_steps(game, steps).await
    }

    pub(crate) async fn detach_pack(&self, game: &Game) -> Reply<()> {
        game.doc.pack.as_ref().ok_or_else(Fault::missing)?;
        for (_, path, addon) in self.stored_addons(&game.id).await? {
            self.store_addon(
                &game.id,
                &path,
                &Addon {
                    from_pack: false,
                    ..addon
                },
            )
            .await?;
        }
        self.change(&game.id, |g| g.doc.pack = None).await?;
        let _ = tokio::fs::remove_file(self.pack_file(&game.id)).await;
        Ok(())
    }

    /// Takes one file out of the pack's stored archive.
    async fn archived(&self, game: &Game, path: &str, to: PathBuf) -> Reply<Saved> {
        let (archive, path) = (self.pack_file(&game.id), path.to_owned());
        blocking(move || {
            let missing = || Fault::new(404, "The modpack's file isn't there any more");
            let mut zip =
                zip::ZipArchive::new(std::fs::File::open(archive).map_err(|_| missing())?)
                    .map_err(|_| missing())?;
            let names = [
                format!("server-overrides/{path}"),
                format!("overrides/{path}"),
            ];
            let name = names
                .iter()
                .find(|n| zip.index_for_name(n).is_some())
                .ok_or_else(missing)?;
            let mut file = std::fs::File::create(&to).map_err(disk)?;
            std::io::copy(
                &mut zip.by_name(name).map_err(|_| missing())?.take(EXPANDED),
                &mut file,
            )
            .map_err(disk)?;
            digests(&to).map_err(disk)
        })
        .await
    }

    /// Goes back to what the pack has.
    pub(crate) async fn undo_change(&self, game: &Game, id: &str) -> Reply<()> {
        let pack = game.doc.pack.as_ref().ok_or_else(Fault::missing)?;
        let addons = self.sync_addons(game).await?;
        let changes = self.differences(pack, &addons);
        let change = changes
            .iter()
            .find(|c| c.id() == id)
            .ok_or_else(Fault::missing)?;
        let scratch = Scratch::new(&self.root)?;
        if change.kind == "config" {
            let saved = self
                .archived(game, &change.path, scratch.0.join("file"))
                .await?;
            self.unpack(
                game,
                &scratch.0,
                vec![(change.path.clone(), Content::File(saved.path))],
            )
            .await?;
            let path = change.path.clone();
            self.change(&game.id, |g| {
                if let Some(pack) = &mut g.doc.pack {
                    pack.edited.remove(&path);
                }
            })
            .await?;
            return Ok(());
        }
        if change.kind == "added" {
            let addon = addons
                .into_iter()
                .find(|a| a.1 == change.path)
                .ok_or_else(Fault::missing)?;
            return self.delete_addon(game, addon).await;
        }
        let file = pack
            .files
            .iter()
            .find(|f| f.path == change.path)
            .ok_or_else(Fault::missing)?;
        let addon = addons
            .into_iter()
            .find(|(_, path, a)| file.is(&pack.source, path, a));
        if change.kind == "disabled" {
            return self
                .enable_addon(game, addon.ok_or_else(Fault::missing)?, true)
                .await;
        }
        let saved = match &file.url {
            Some(url) => {
                let remote = Remote {
                    url: url.clone(),
                    sha512: Some(file.sha512.clone()),
                    ..Default::default()
                };
                self.web.download(&remote, &scratch.0.join("file")).await?
            }
            None => {
                self.archived(game, &file.path, scratch.0.join("file"))
                    .await?
            }
        };
        let own = addon.as_ref().map(|a| a.2.clone());
        let next = Addon {
            name: file.name.clone(),
            version: file.version.clone(),
            version_id: file.version_id.clone(),
            source: match (&file.project, pack.source.as_str()) {
                (None, _) => "file",
                (_, "curseforge") => "curseforge",
                _ => "modrinth",
            }
            .into(),
            project: file.project.clone(),
            enabled: true,
            from_pack: true,
            client_side: file.client_side.clone(),
            page: own.as_ref().and_then(|a| a.page.clone()),
            icon: own.and_then(|a| a.icon),
            sha1: saved.sha1.clone(),
            sha512: saved.sha512.clone(),
            url: file.url.clone(),
            size: saved.size,
            ..Default::default()
        };
        self.place(game, &scratch, vec![(file.path.clone(), next, saved)])
            .await
    }

    /// A `.mrpack` of what players need.
    pub(crate) async fn export_pack(&self, game: &Game) -> Reply<(Scratch, PathBuf, String)> {
        let addons = self.sync_addons(game).await?;
        if game.addon_folder() != Some("mods") {
            return Err(Fault::conflict(
                "Only servers with mods have something for players to install",
            ));
        }
        let addons: Vec<_> = addons
            .into_iter()
            .filter(|a| a.2.enabled && a.2.client_side != "unsupported")
            .collect();
        let pack = game.doc.pack.clone().unwrap_or_default();
        let blocked: Vec<_> = addons
            .iter()
            .filter(|a| a.2.source == "curseforge")
            .map(|a| a.2.name.clone())
            .collect();
        if !blocked.is_empty() {
            return Err(Fault::conflict(format!(
                "These come from CurseForge and can't be in the file: {}",
                blocked.join(", ")
            )));
        }
        let scratch = Scratch::new(&self.root)?;
        let mut files = Vec::new();
        let mut inside: Vec<(String, Content)> = Vec::new();
        let side = |known: &str| {
            if matches!(known, "required" | "optional") {
                known.to_owned()
            } else {
                "required".into()
            }
        };
        for (_, path, a) in &addons {
            match &a.url {
                Some(url) if a.source == "modrinth" => files.push(json!({"path":path,"hashes":{"sha1":a.sha1,"sha512":a.sha512},
                    "env":{"client":side(&a.client_side),"server":"required"},"downloads":[url],"fileSize":a.size})),
                _ => {
                    let data = self.read_large(game, path, &scratch).await?;
                    inside.push((format!("overrides/{path}"), Content::File(data)));
                }
            }
        }
        // What the pack has for players only was never on the server.
        for f in pack
            .files
            .iter()
            .filter(|f| !f.server && f.client_side != "unsupported")
        {
            files.push(json!({"path":f.path,"hashes":{"sha1":f.sha1,"sha512":f.sha512},
                "env":{"client":side(&f.client_side),"server":"unsupported"},"downloads":[f.url],"fileSize":f.size}));
        }
        for path in &pack.edited {
            if let Some(data) = self.read(game, path).await? {
                // Players don't get the server's passwords.
                let text = crate::content::mask(&String::from_utf8_lossy(&data));
                if !text.contains(KEPT) {
                    inside.push((format!("overrides/{path}"), Content::Text(data)));
                }
            }
        }
        let loader = match game.doc.kind.as_str() {
            "fabric" => "fabric-loader",
            other => other,
        };
        let index = json!({"formatVersion":1,"game":"minecraft","versionId":format!("{}", game.revision),
            "name":game.name,"files":files,"dependencies":{"minecraft":game.doc.version, loader:game.doc.loader}});
        let target = scratch.0.join("export.mrpack");
        let (out, archive) = (target.clone(), self.pack_file(&game.id));
        let has_pack = game.doc.pack.is_some();
        blocking(move || {
            let write = || -> zip::result::ZipResult<()> {
                let mut zip = zip::ZipWriter::new(std::fs::File::create(&out)?);
                let options = zip::write::SimpleFileOptions::default().large_file(true);
                zip.start_file("modrinth.index.json", options)?;
                zip.write_all(index.to_string().as_bytes())?;
                let mut done = BTreeSet::new();
                for (path, content) in inside {
                    zip.start_file(&path, options)?;
                    match content {
                        Content::File(file) => {
                            std::io::copy(&mut std::fs::File::open(file)?, &mut zip)?;
                        }
                        Content::Text(data) => zip.write_all(&data)?,
                    }
                    done.insert(path);
                }
                if has_pack && let Ok(file) = std::fs::File::open(archive) {
                    let mut old = zip::ZipArchive::new(file)?;
                    for number in 0..old.len() {
                        let entry = old.by_index_raw(number)?;
                        let name = entry.name().to_owned();
                        let part = name
                            .strip_prefix("overrides/")
                            .or(name.strip_prefix("client-overrides/"));
                        // Mods from the folder were added above, as they are on the server now.
                        let a_mod = part.is_some_and(|p| p.starts_with("mods/"));
                        if part.is_some_and(valid_path)
                            && !a_mod
                            && !entry.is_dir()
                            && !done.contains(&name)
                        {
                            zip.raw_copy_file(entry)?;
                        }
                    }
                }
                zip.finish()?;
                Ok(())
            };
            write().map_err(|_| Fault::new(507, "The server can't store the file"))
        })
        .await?;
        let name: String = game
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        Ok((scratch, target, format!("{name}.mrpack")))
    }

    async fn read_large(&self, game: &Game, path: &str, scratch: &Scratch) -> Reply<PathBuf> {
        let data = self.read(game, path).await?.ok_or_else(Fault::missing)?;
        let target = scratch.0.join(format!("own-{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&target, data).await.map_err(disk)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(files: &[(&str, &str)]) -> Reply<Archive> {
        let folder = std::env::temp_dir().join(format!("jadro-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("pack");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, text) in files {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(*name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let found = read_archive(&path, &folder);
        for file in found.iter().flat_map(|a| a.inside.values()) {
            assert!(file.starts_with(&folder));
        }
        std::fs::remove_dir_all(folder).unwrap();
        found
    }
    fn index(path: &str, url: &str) -> String {
        json!({"name":"P","versionId":"1","dependencies":{"minecraft":"1.21.1","fabric-loader":"0.16.0"},
            "files":[{"path":path,"hashes":{"sha1":"a","sha512":"b"},"downloads":[url],"fileSize":1,
                "env":{"client":"required","server":"unsupported"}}]}).to_string()
    }
    const URL: &str = "https://cdn.modrinth.com/data/proj/versions/vers/a.jar";

    #[test]
    fn packs_are_read_and_server_files_win() {
        let text = index("mods/a.jar", URL);
        let found = archive(&[
            ("modrinth.index.json", &text),
            ("overrides/config/a.toml", "1"),
            ("server-overrides/config/b.toml", "2"),
            ("overrides/eula.txt", "eula=true"),
            ("readme", "x"),
        ])
        .unwrap();
        assert_eq!(
            (found.kind.as_str(), found.game.as_str()),
            ("fabric", "1.21.1")
        );
        assert_eq!(found.files[0].project.as_deref(), Some("proj"));
        assert!(!found.files[0].server);
        assert_eq!(
            found.inside.keys().collect::<Vec<_>>(),
            ["config/a.toml", "config/b.toml"]
        );
    }

    #[test]
    fn a_ready_made_server_is_read_without_its_own_loader() {
        let forge = "libraries/net/minecraftforge/forge/1.20.1-47.4.4/unix_args.txt";
        let run = format!("java @user_jvm_args.txt @{forge} \"$@\"");
        let found = archive(&[
            ("run.sh", &run),
            ("user_jvm_args.txt", "# -Xmx4G"),
            (forge, "x"),
            (
                "server.properties",
                "online-mode=false\nallow-flight=true\n",
            ),
            ("mods/A mod (1.20+).jar", "x"),
            ("config/a.toml", "1"),
            ("world/level.dat", "x"),
            ("world/region/r.0.0.mca", "x"),
        ])
        .unwrap();
        assert_eq!(
            (
                found.kind.as_str(),
                found.game.as_str(),
                found.loader.as_deref()
            ),
            ("forge", "1.20.1", Some("47.4.4"))
        );
        assert_eq!(
            found.inside.keys().collect::<Vec<_>>(),
            ["config/a.toml", "mods/A mod (1.20+).jar"]
        );
        assert_eq!(found.notes.len(), 1);
        assert!(found.flight);
        // A folder around everything, and only the installer or a script's settings to go by.
        for (files, expected) in [
            (
                vec![
                    ("Pack 1.0/forge-1.19.2-43.3.0-installer.jar", "x"),
                    ("Pack 1.0/mods/a.jar", "x"),
                ],
                ("forge", "1.19.2", "43.3.0"),
            ),
            (
                vec![("neoforge-21.1.90-installer.jar", "x"), ("mods/a.jar", "x")],
                ("neoforge", "1.21.1", "21.1.90"),
            ),
            (
                vec![
                    (
                        "variables.txt",
                        "MINECRAFT_VERSION=1.20.1\nMODLOADER=Fabric\nMODLOADER_VERSION=0.15.11\n",
                    ),
                    ("mods/a.jar", "x"),
                ],
                ("fabric", "1.20.1", "0.15.11"),
            ),
            (
                vec![
                    ("startserver.sh", "#!/bin/sh\nNEOFORGE_VERSION=21.1.172\n"),
                    ("mods/a.jar", "x"),
                ],
                ("neoforge", "1.21.1", "21.1.172"),
            ),
        ] {
            let found = archive(&files).unwrap();
            assert_eq!(
                (
                    found.kind.as_str(),
                    found.game.as_str(),
                    found.loader.as_deref().unwrap()
                ),
                expected
            );
            assert_eq!(found.inside.keys().collect::<Vec<_>>(), ["mods/a.jar"]);
        }
        // A mod's own name says nothing about the server.
        assert!(archive(&[("mods/thing-forge-1.20.1-2.0.jar", "x")]).is_err());
        assert!(archive(&[("run.sh", &run), ("mods/../../x.jar", "x")]).is_err());
    }

    #[test]
    fn hostile_packs_are_refused() {
        let good = index("mods/a.jar", URL);
        for (name, text) in [
            ("modrinth.index.json", index("../../etc/cron.d/x", URL)),
            ("modrinth.index.json", index("/etc/passwd", URL)),
            (
                "modrinth.index.json",
                index("mods/a.jar", "https://evil.test/a.jar"),
            ),
            (
                "modrinth.index.json",
                index("mods/a.jar", "http://127.0.0.1/a.jar"),
            ),
        ] {
            assert!(archive(&[(name, &text)]).is_err(), "{text}");
        }
        for path in [
            "overrides/../../x",
            "overrides//etc/x",
            "overrides/a\\..\\b",
        ] {
            assert!(
                archive(&[("modrinth.index.json", &good), (path, "x")]).is_err(),
                "{path}"
            );
        }
        assert!(archive(&[("readme", "x")]).is_err());
        let curse = json!({"manifestType":"minecraftModpack","name":"C","version":"2","overrides":"overrides",
            "minecraft":{"version":"1.20.1","modLoaders":[{"id":"forge-47.2.0","primary":true}]},
            "files":[{"projectID":1,"fileID":2,"required":true}]}).to_string();
        let found = archive(&[("manifest.json", &curse)]).unwrap();
        assert_eq!(
            (found.kind.as_str(), found.loader.as_deref()),
            ("forge", Some("47.2.0"))
        );
        assert_eq!(found.curseforge, [("1".into(), "2".into())]);
    }
}
