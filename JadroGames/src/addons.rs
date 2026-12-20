//! Mods and plugins: what is installed, and changing it.

use crate::{
    Game, Games,
    content::properties,
    software::{loaders, name as software_name},
    sources::{Candidate, Fit, Project},
    transfer::Content,
    web::{Remote, Saved, Scratch},
};
use jadro_containers::contract::{FileCall, valid_path};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    io::Read,
    path::Path,
    time::Duration,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Addon {
    pub name: String,
    pub version: String,
    pub version_id: Option<String>,
    pub source: String,
    pub project: Option<String>,
    pub enabled: bool,
    pub pinned: bool,
    pub from_pack: bool,
    pub client_side: String,
    pub page: Option<String>,
    pub icon: Option<String>,
    pub sha1: String,
    pub sha512: String,
    pub url: Option<String>,
    pub size: u64,
    pub problems: Vec<String>,
}

/// ID, path without `.disabled`, and the rest.
pub type Stored = (String, String, Addon);

#[derive(Clone, Default, Deserialize)]
pub struct Choice {
    pub source: Option<String>,
    pub project: Option<String>,
    pub version: Option<String>,
    pub upload: Option<String>,
}
impl Choice {
    pub fn parts(&self) -> Reply<(&str, &str, &str)> {
        match (&self.source, &self.project, &self.version) {
            (Some(source), Some(project), Some(version)) => Ok((source, project, version)),
            _ => Err(Fault::invalid("Choose a version")),
        }
    }
}

#[derive(Clone)]
pub struct Step {
    pub candidate: Candidate,
    pub project: Project,
    pub chosen: bool,
}

pub fn on_disk(path: &str, enabled: bool) -> String {
    if enabled {
        path.to_owned()
    } else {
        format!("{path}.disabled")
    }
}

/// A file name from a site or a pack, as a file of the server's mod folder.
pub fn jar_name(name: &str) -> Reply<&str> {
    let fits =
        valid_path(name) && !name.contains('/') && !name.starts_with('.') && name.len() <= 200;
    if fits && name.to_ascii_lowercase().ends_with(".jar") {
        Ok(name)
    } else {
        Err(Fault::invalid(format!(
            "“{}” isn't a mod file",
            name.escape_debug()
        )))
    }
}

impl Addon {
    pub fn from_version(candidate: &Candidate, project: &Project, saved: &Saved) -> Self {
        Self {
            name: project.name.clone(),
            version: candidate.name.clone(),
            version_id: Some(candidate.id.clone()),
            source: project.source.clone(),
            project: Some(project.id.clone()),
            enabled: true,
            client_side: project.client_side.clone(),
            page: project.page.clone(),
            icon: project.icon.clone(),
            sha1: saved.sha1.clone(),
            sha512: saved.sha512.clone(),
            url: candidate.file.as_ref().map(|f| f.url.clone()),
            size: saved.size,
            ..Default::default()
        }
    }
    /// A file of the person's own.
    pub fn from_file(file: &str, saved: &Saved, jar: Jar) -> Self {
        let stem = file.strip_suffix(".jar").unwrap_or(file);
        Self {
            name: jar.name.unwrap_or_else(|| stem.into()),
            version: jar.version.unwrap_or_else(|| "unknown".into()),
            source: "file".into(),
            enabled: true,
            client_side: "unknown".into(),
            sha1: saved.sha1.clone(),
            sha512: saved.sha512.clone(),
            size: saved.size,
            ..Default::default()
        }
    }
}

/// What a jar says about itself.
#[derive(Debug, Default)]
pub struct Jar {
    pub name: Option<String>,
    pub version: Option<String>,
    pub loaders: Vec<&'static str>,
}

pub fn inspect(file: &Path) -> Reply<Jar> {
    let broken = || Fault::invalid("This isn't a mod or plugin. The file can't be opened");
    let file = std::fs::File::open(file).map_err(|_| broken())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| broken())?;
    let mut read = |name: &str| -> Option<String> {
        let mut text = Vec::new();
        zip.by_name(name)
            .ok()?
            .take(1 << 20)
            .read_to_end(&mut text)
            .ok()?;
        Some(String::from_utf8_lossy(&text).into_owned())
    };
    let mut jar = Jar::default();
    let mut note = |loader, name: Option<String>, version: Option<String>| {
        let plain =
            |t: String| (!t.contains("${") && !t.is_empty()).then(|| t.chars().take(100).collect());
        jar.loaders.push(loader);
        jar.name = jar.name.take().or(name.and_then(plain));
        jar.version = jar.version.take().or(version.and_then(plain));
    };
    if let Some(text) = read("fabric.mod.json") {
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        let get = |key: &str| value[key].as_str().map(str::to_owned);
        note("fabric", get("name").or(get("id")), get("version"));
    }
    // Both formats have one `key: value` or `key = value` a line at their top level.
    let look = |text: &str, key: &str| {
        let values = properties(text).into_iter();
        let mut values = values.filter(|(k, _)| k.trim() == key);
        let value = values.next()?.1;
        let value = value.split(" #").next()?.trim().trim_matches(['"', '\'']);
        Some(value.to_owned())
    };
    for (file, loader) in [
        ("META-INF/neoforge.mods.toml", "neoforge"),
        ("META-INF/mods.toml", "forge"),
    ] {
        if let Some(text) = read(file) {
            let version = look(&text, "version").filter(|v| !v.contains("${"));
            let version =
                version.or_else(|| look(&read("META-INF/MANIFEST.MF")?, "Implementation-Version"));
            note(loader, look(&text, "displayName"), version);
        }
    }
    for file in ["paper-plugin.yml", "plugin.yml"] {
        if let Some(text) = read(file) {
            note("paper", look(&text, "name"), look(&text, "version"));
        }
    }
    Ok(jar)
}

impl Games {
    pub(crate) async fn stored_addons(&self, game: &str) -> Reply<Vec<Stored>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id,path,document FROM game_addons WHERE game_id=? ORDER BY path",
        )
        .bind(game)
        .fetch_all(&self.jobs.db)
        .await?;
        rows.into_iter()
            .map(|(id, path, text)| {
                let addon = serde_json::from_str(&text).map_err(|_| Fault::internal())?;
                Ok((id, path, addon))
            })
            .collect()
    }
    pub(crate) async fn store_addon(&self, game: &str, path: &str, addon: &Addon) -> Reply<()> {
        let document = serde_json::to_string(addon).map_err(|_| Fault::internal())?;
        sqlx::query(
            "INSERT INTO game_addons(id,game_id,path,document) VALUES(?,?,?,?)
             ON CONFLICT(game_id,path) DO UPDATE SET document=excluded.document",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(game)
        .bind(path)
        .bind(document)
        .execute(&self.jobs.db)
        .await?;
        Ok(())
    }
    pub(crate) async fn forget_addon(&self, game: &str, path: &str) -> Reply<()> {
        sqlx::query("DELETE FROM game_addons WHERE game_id=? AND path=?")
            .bind(game)
            .bind(path)
            .execute(&self.jobs.db)
            .await?;
        Ok(())
    }

    /// Compares the records with the folder, so files that came another way are shown too.
    pub(crate) async fn sync_addons(&self, game: &Game) -> Reply<Vec<Stored>> {
        let stored = self.stored_addons(&game.id).await?;
        let Some(folder) = game.addon_folder().filter(|_| !game.doc.image.is_empty()) else {
            return Ok(stored);
        };
        let mut disk = HashMap::new();
        for entry in self.list(game, folder, 1).await? {
            let enabled = entry.path.ends_with(".jar");
            let path = entry.path.strip_suffix(".disabled").unwrap_or(&entry.path);
            if !entry.folder && path.ends_with(".jar") {
                disk.insert(path.to_owned(), (enabled, entry.size));
            }
        }
        let mut changed = false;
        for (_, path, addon) in &stored {
            match disk.remove(path) {
                None => {
                    changed = true;
                    self.forget_addon(&game.id, path).await?;
                }
                Some((enabled, size)) if size != addon.size => {
                    // Another file under the same name: look at it as a new one.
                    changed = true;
                    self.forget_addon(&game.id, path).await?;
                    disk.insert(path.clone(), (enabled, size));
                }
                Some((enabled, _)) if enabled != addon.enabled => {
                    changed = true;
                    let addon = Addon {
                        enabled,
                        ..addon.clone()
                    };
                    self.store_addon(&game.id, path, &addon).await?;
                }
                Some(_) => {}
            }
        }
        if !disk.is_empty() {
            changed = true;
            let call = FileCall::Sha512 {
                path: folder.into(),
            };
            let data = self.files(game, call).await?;
            let text = String::from_utf8_lossy(&data);
            let hashes: HashMap<String, String> = text
                .split('\0')
                .filter_map(|row| row.split_once("  ./"))
                .map(|(hash, name)| {
                    (
                        format!(
                            "{folder}/{}",
                            name.strip_suffix(".disabled").unwrap_or(name)
                        ),
                        hash.to_owned(),
                    )
                })
                .collect();
            let wanted: Vec<_> = disk.keys().filter_map(|p| hashes.get(p).cloned()).collect();
            // Unknown files are still shown when Modrinth can't be reached.
            let known = self.web.recognize(&wanted).await.unwrap_or_default();
            let ids: Vec<_> = known.values().map(|v| v.project.clone()).collect();
            let projects = self
                .web
                .projects("modrinth", &ids)
                .await
                .unwrap_or_default();
            for (path, (enabled, size)) in disk {
                let Some(hash) = hashes.get(&path) else {
                    continue;
                };
                let saved = Saved {
                    path: Default::default(),
                    size,
                    sha1: String::new(),
                    sha512: hash.clone(),
                };
                let found = known
                    .get(hash)
                    .and_then(|v| Some((v, projects.get(&v.project)?)));
                let mut addon = match found {
                    Some((version, project)) => {
                        let mut addon = Addon::from_version(version, project, &saved);
                        let sha1 = version.file.as_ref().and_then(|f| f.sha1.clone());
                        addon.sha1 = sha1.unwrap_or_default();
                        addon
                    }
                    None => {
                        let name = path.rsplit('/').next().unwrap_or(&path);
                        Addon::from_file(name, &saved, Jar::default())
                    }
                };
                addon.enabled = enabled;
                self.store_addon(&game.id, &path, &addon).await?;
            }
        }
        if changed {
            self.stored_addons(&game.id).await
        } else {
            Ok(stored)
        }
    }

    /// The newest fitting version of each addon that isn't the installed one.
    pub(crate) async fn updates(
        &self,
        game: &Game,
        addons: &[Stored],
    ) -> HashMap<String, (String, String)> {
        let mut out = HashMap::new();
        let fit = game.fit();
        let hashes: Vec<_> = addons
            .iter()
            .filter(|a| a.2.source == "modrinth")
            .map(|a| &a.2.sha512)
            .collect();
        if !hashes.is_empty() {
            let body = json!({"hashes":hashes,"algorithm":"sha512","loaders":loaders(&fit.kind),
                "game_versions":[fit.game]});
            let url = "https://api.modrinth.com/v2/version_files/update";
            let found = self
                .web
                .post_kept(url, &body, Duration::from_secs(900))
                .await
                .unwrap_or_default();
            for (_, path, addon) in addons {
                let version = &found[&addon.sha512];
                if let (Some(id), Some(name)) =
                    (version["id"].as_str(), version["version_number"].as_str())
                    && addon.version_id.as_deref() != Some(id)
                {
                    out.insert(path.clone(), (id.to_owned(), name.to_owned()));
                }
            }
        }
        let ids: Vec<u64> = addons
            .iter()
            .filter(|a| a.2.source == "curseforge")
            .filter_map(|a| a.2.project.as_ref()?.parse().ok())
            .collect();
        if !ids.is_empty() {
            let found = self
                .web
                .curseforge("/mods", Some(&json!({"modIds":ids})))
                .await
                .unwrap_or_default();
            let loader = match fit.kind.as_str() {
                "forge" => 1,
                "fabric" => 4,
                "neoforge" => 6,
                _ => 0,
            };
            for (_, path, addon) in addons.iter().filter(|a| a.2.source == "curseforge") {
                let mut mods = found["data"].as_array().into_iter().flatten();
                let Some(project) = mods.find(|m| Some(m["id"].to_string()) == addon.project)
                else {
                    continue;
                };
                let files = project["latestFilesIndexes"]
                    .as_array()
                    .into_iter()
                    .flatten();
                let newest = files
                    .filter(|f| f["gameVersion"] == fit.game.as_str())
                    .filter(|f| loader == 0 || f["modLoader"] == loader)
                    .max_by_key(|f| f["fileId"].as_u64());
                if let Some(file) = newest
                    && Some(file["fileId"].to_string()) != addon.version_id
                {
                    let name = file["filename"].as_str().unwrap_or("newer").to_owned();
                    out.insert(path.clone(), (file["fileId"].to_string(), name));
                }
            }
        }
        out
    }

    pub(crate) async fn addons(&self, game: &Game) -> Reply<Vec<Value>> {
        // While something is being installed the folder and the records may differ.
        let addons = if self.doing(&game.id).is_some() {
            self.stored_addons(&game.id).await?
        } else {
            self.sync_addons(game).await?
        };
        let updates = self.updates(game, &addons).await;
        let kind = if game.addon_folder() == Some("plugins") {
            "plugin"
        } else {
            "mod"
        };
        let mut items: Vec<_> = addons
            .into_iter()
            .map(|(id, path, a)| {
                json!({"id":id,"name":a.name,"version":a.version,"enabled":a.enabled,"source":a.source,
                    "project":a.project,"kind":kind,"file_name":path.rsplit('/').next(),
                    "update_available":updates.get(&path).map(|u| &u.1),"pinned":a.pinned,
                    "from_pack":a.from_pack,"client_side":a.client_side,"page_url":a.page,
                    "icon":self.web.icon(a.icon.as_deref()),"problems":a.problems})
            })
            .collect();
        items.sort_by_key(|a| a["name"].as_str().unwrap_or_default().to_lowercase());
        Ok(items)
    }

    pub(crate) async fn search_addons(
        &self,
        game: &Game,
        source: &str,
        kind: &str,
        query: &str,
        offset: u64,
        limit: u64,
    ) -> Reply<Value> {
        let fits = match kind {
            "mod" => game.addon_folder() == Some("mods"),
            "plugin" => game.addon_folder() == Some("plugins"),
            _ => true,
        };
        if !fits {
            return Err(Fault::conflict(format!(
                "{} servers don't take these",
                software_name(&game.doc.kind)
            )));
        }
        let mut found = self
            .web
            .search(source, kind, &game.fit(), query, offset, limit)
            .await?;
        let have: HashMap<String, String> = self
            .stored_addons(&game.id)
            .await?
            .into_iter()
            .filter(|a| a.2.source == source)
            .filter_map(|a| Some((a.2.project?, a.2.version)))
            .collect();
        for item in found["items"].as_array_mut().into_iter().flatten() {
            let installed = item["id"].as_str().and_then(|id| have.get(id));
            item["installed"] = json!(installed);
        }
        Ok(found)
    }

    pub(crate) async fn addon_versions(
        &self,
        game: &Game,
        source: &str,
        project: &str,
        kind: &str,
    ) -> Reply<Vec<Value>> {
        let fit = game.fit();
        let mods = kind != "modpack";
        let versions = self
            .web
            .versions(source, project, mods.then_some(&fit))
            .await?;
        let mut ids: Vec<_> = versions
            .iter()
            .flat_map(|v| v.needs.iter().map(|n| n.0.clone()))
            .collect();
        ids.sort();
        ids.dedup();
        let names = self.web.projects(source, &ids).await?;
        Ok(versions
            .iter()
            .map(|v| {
                let needs: Vec<_> = v.needs.iter().filter(|_| mods).filter_map(|(id, _, kind)| {
                    Some(json!({"name":names.get(id)?.name,"type":kind}))
                }).collect();
                let fits = if mods { v.fits(&fit) } else { v.loaders.iter().any(|l| matches!(l.as_str(), "fabric" | "forge" | "neoforge")) };
                json!({"id":v.id,"name":v.name,"channel":v.channel,"game_versions":v.games,"loaders":v.loaders,
                    "size_bytes":v.size,"published_at":v.published_at,"dependencies":needs,"compatible":fits})
            })
            .collect())
    }

    /// What installing a version brings along, and what stands in its way. Changes nothing.
    pub(crate) async fn resolve(
        &self,
        game: &Game,
        choice: &Choice,
    ) -> Reply<(Vec<Step>, Vec<String>)> {
        let (source, project, version) = choice.parts()?;
        let fit = game.fit();
        let installed = self.stored_addons(&game.id).await?;
        let have = |id: &str| {
            installed
                .iter()
                .any(|a| a.2.source == source && a.2.project.as_deref() == Some(id))
        };
        let chosen = self.web.version(source, project, version).await?;
        let mut problems = Vec::new();
        let mut found = vec![(chosen, true)];
        let mut seen = BTreeSet::from([project.to_owned()]);
        let mut next = 0;
        while next < found.len() {
            for (id, exact, kind) in found[next].0.needs.clone() {
                if kind == "incompatible" && have(&id) {
                    let names = self
                        .web
                        .projects(source, &[id.clone(), found[next].0.project.clone()])
                        .await?;
                    let name = |id: &str| {
                        names
                            .get(id)
                            .map_or("a mod", |p| p.name.as_str())
                            .to_owned()
                    };
                    problems.push(format!(
                        "{} doesn't work together with {}",
                        name(&found[next].0.project),
                        name(&id)
                    ));
                }
                if kind != "required" || have(&id) || !seen.insert(id.clone()) {
                    continue;
                }
                if found.len() >= 100 {
                    return Err(Fault::conflict("This needs too many other mods"));
                }
                let exact = match exact {
                    Some(exact) => self
                        .web
                        .exact(source, &[exact])
                        .await?
                        .pop()
                        .filter(|v| v.fits(&fit)),
                    None => None,
                };
                let candidate = match exact {
                    Some(candidate) => Some(candidate),
                    None => {
                        let list = self.web.versions(source, &id, Some(&fit)).await?;
                        let release = list
                            .iter()
                            .position(|v| v.channel == "release")
                            .unwrap_or(0);
                        list.into_iter().nth(release)
                    }
                };
                match candidate {
                    Some(candidate) => found.push((candidate, false)),
                    None => {
                        let names = self.web.projects(source, std::slice::from_ref(&id)).await?;
                        let name = names
                            .get(&id)
                            .map_or("another mod", |p| p.name.as_str())
                            .to_owned();
                        problems.push(format!(
                            "It needs {name}, which has no version for this server"
                        ));
                    }
                }
            }
            next += 1;
        }
        let ids: Vec<_> = found.iter().map(|v| v.0.project.clone()).collect();
        let projects = self.web.projects(source, &ids).await?;
        let mut steps = Vec::new();
        for (candidate, chosen) in found {
            let project = projects
                .get(&candidate.project)
                .cloned()
                .ok_or_else(Fault::missing)?;
            if !candidate.fits(&fit) {
                problems.push(format!(
                    "{} {} isn't for {} {}",
                    project.name,
                    candidate.name,
                    software_name(&fit.kind),
                    fit.game
                ));
            }
            if project.server_side == "unsupported" || candidate.client_only {
                problems.push(format!("{} only works on players' computers", project.name));
            }
            if candidate.file.is_none() {
                problems.push(format!("{}'s author doesn't let other apps download it. Download it from its page, then upload it here", project.name));
            }
            steps.push(Step {
                candidate,
                project,
                chosen,
            });
        }
        Ok((steps, problems))
    }

    pub(crate) async fn plan(&self, game: &Game, choice: &Choice) -> Reply<Value> {
        if let Some(upload) = &choice.upload {
            let (path, addon) = self
                .read_upload(game, upload)
                .await
                .map(|(p, a, _)| (p, a))?;
            let _ = path;
            return Ok(
                json!({"install":[{"name":addon.name,"version":addon.version,"reason":"chosen"}],
                "problems":addon.problems,"restart_required":true}),
            );
        }
        let (steps, problems) = self.resolve(game, choice).await?;
        let install: Vec<_> = steps
            .iter()
            .map(|s| {
                json!({"name":s.project.name,"version":s.candidate.name,
            "reason":if s.chosen { "chosen" } else { "dependency" }})
            })
            .collect();
        Ok(json!({"install":install,"problems":problems,"restart_required":true}))
    }

    async fn read_upload(&self, game: &Game, upload: &str) -> Reply<(String, Addon, Saved)> {
        let folder = game.addon_folder().ok_or_else(|| {
            Fault::conflict(format!(
                "{} servers don't take mods or plugins",
                software_name(&game.doc.kind)
            ))
        })?;
        let (name, saved) = self.uploaded(&game.id, upload).await?;
        let name = jar_name(&name)?.to_owned();
        let file = saved.path.clone();
        let jar = tokio::task::spawn_blocking(move || inspect(&file))
            .await
            .map_err(|_| Fault::internal())??;
        let takes = loaders(&game.doc.kind);
        if jar.loaders.is_empty() {
            return Err(Fault::invalid("This isn't a mod or plugin for Minecraft"));
        }
        if !jar.loaders.iter().any(|l| takes.contains(l)) {
            return Err(Fault::invalid(format!(
                "This is for {}. The server runs {}",
                software_name(jar.loaders[0]),
                software_name(&game.doc.kind)
            )));
        }
        // The same file from a site is better known there, with updates.
        let known = self
            .web
            .recognize(std::slice::from_ref(&saved.sha512))
            .await
            .unwrap_or_default();
        let mut addon = Addon::from_file(&name, &saved, jar);
        if let Some(version) = known.get(&saved.sha512) {
            let ids = [version.project.clone()];
            if let Some(project) = self
                .web
                .projects("modrinth", &ids)
                .await
                .unwrap_or_default()
                .get(&ids[0])
            {
                addon = Addon::from_version(version, project, &saved);
            }
        }
        Ok((format!("{folder}/{name}"), addon, saved))
    }

    pub(crate) async fn add(&self, game: &Game, choice: &Choice) -> Reply<()> {
        self.sync_addons(game).await?;
        if let Some(upload) = &choice.upload {
            let (path, addon, saved) = self.read_upload(game, upload).await?;
            let scratch = Scratch::new(&self.root)?;
            self.place(game, &scratch, vec![(path, addon, saved)])
                .await?;
            self.drop_upload(upload).await;
            return Ok(());
        }
        let (steps, problems) = self.resolve(game, choice).await?;
        if let Some(problem) = problems.first() {
            return Err(Fault::conflict(problem));
        }
        self.install_steps(game, steps).await
    }

    pub(crate) async fn drop_upload(&self, id: &str) {
        self.uploads.lock().await.remove(id);
        let _ = tokio::fs::remove_file(self.root.join("uploads").join(id)).await;
    }

    pub(crate) async fn install_steps(&self, game: &Game, steps: Vec<Step>) -> Reply<()> {
        if steps.is_empty() {
            return Ok(());
        }
        let folder = game
            .addon_folder()
            .ok_or_else(|| Fault::conflict("This server doesn't take mods"))?;
        let remotes: Vec<Remote> = steps
            .iter()
            .map(|s| {
                s.candidate.file.clone().ok_or_else(|| {
                    Fault::conflict(format!(
                        "{} can't be downloaded by other apps",
                        s.project.name
                    ))
                })
            })
            .collect::<Reply<_>>()?;
        let scratch = Scratch::new(&self.root)?;
        let saved = self.download_all(&scratch, remotes).await?;
        let mut files = Vec::new();
        for (step, saved) in steps.iter().zip(saved) {
            let path = format!("{folder}/{}", jar_name(&step.candidate.file_name)?);
            files.push((
                path,
                Addon::from_version(&step.candidate, &step.project, &saved),
                saved,
            ));
        }
        self.place(game, &scratch, files).await
    }

    /// Puts files in place. Each replaces an older version of the same project, and keeps whether
    /// that was turned off, pinned or part of the pack.
    pub(crate) async fn place(
        &self,
        game: &Game,
        scratch: &Scratch,
        files: Vec<(String, Addon, Saved)>,
    ) -> Reply<()> {
        let stored = self.stored_addons(&game.id).await?;
        let (mut contents, mut rows, mut old) = (Vec::new(), Vec::new(), Vec::new());
        for (path, mut addon, saved) in files {
            let before = stored.iter().filter(|(_, p, a)| {
                *p == path
                    || (addon.project.is_some()
                        && a.project == addon.project
                        && a.source == addon.source)
            });
            for (_, was, a) in before {
                addon.enabled = a.enabled;
                addon.pinned = a.pinned;
                addon.from_pack |= a.from_pack;
                old.push((was.clone(), a.enabled));
            }
            contents.push((on_disk(&path, addon.enabled), Content::File(saved.path)));
            rows.push((path, addon));
        }
        let kept: BTreeSet<_> = contents.iter().map(|c| c.0.clone()).collect();
        self.unpack(game, &scratch.0, contents).await?;
        let gone = old
            .iter()
            .map(|(p, enabled)| on_disk(p, *enabled))
            .filter(|p| !kept.contains(p));
        self.remove(game, gone.collect()).await?;
        for (path, _) in &old {
            if !rows.iter().any(|r| r.0 == *path) {
                self.forget_addon(&game.id, path).await?;
            }
        }
        for (path, addon) in &rows {
            self.store_addon(&game.id, path, addon).await?;
        }
        Ok(())
    }

    pub(crate) async fn addon(&self, game: &Game, id: &str) -> Reply<Stored> {
        let all = self.stored_addons(&game.id).await?;
        all.into_iter()
            .find(|a| a.0 == id)
            .ok_or_else(Fault::missing)
    }

    pub(crate) async fn enable_addon(
        &self,
        game: &Game,
        (_, path, mut addon): Stored,
        enabled: bool,
    ) -> Reply<()> {
        if addon.enabled != enabled {
            self.rename(
                game,
                &on_disk(&path, addon.enabled),
                &on_disk(&path, enabled),
            )
            .await?;
            addon.enabled = enabled;
            addon.problems.clear();
            self.store_addon(&game.id, &path, &addon).await?;
        }
        Ok(())
    }

    pub(crate) async fn move_addon(
        &self,
        game: &Game,
        (_, _, addon): Stored,
        version: &str,
    ) -> Reply<()> {
        let project = addon.project.ok_or_else(|| {
            Fault::conflict("This is your own file. Upload the other version instead")
        })?;
        let choice = Choice {
            source: Some(addon.source),
            project: Some(project),
            version: Some(version.into()),
            upload: None,
        };
        self.add(game, &choice).await
    }

    pub(crate) async fn delete_addon(&self, game: &Game, (_, path, addon): Stored) -> Reply<()> {
        self.remove(game, vec![on_disk(&path, addon.enabled)])
            .await?;
        self.forget_addon(&game.id, &path).await
    }

    pub(crate) async fn update_addons(&self, game: &Game) -> Reply<Value> {
        let addons = self.sync_addons(game).await?;
        let updates = self.updates(game, &addons).await;
        let mut steps: Vec<Step> = Vec::new();
        let mut skipped = Vec::new();
        for (_, path, addon) in &addons {
            let (Some((version, _)), Some(project)) = (updates.get(path), &addon.project) else {
                continue;
            };
            if addon.pinned {
                continue;
            }
            let choice = Choice {
                source: Some(addon.source.clone()),
                project: Some(project.clone()),
                version: Some(version.clone()),
                upload: None,
            };
            // One that can't be updated doesn't hold up the others.
            match self.resolve(game, &choice).await {
                Ok((found, problems)) if problems.is_empty() => {
                    for step in found {
                        match steps
                            .iter_mut()
                            .find(|s| s.candidate.project == step.candidate.project)
                        {
                            Some(known) if step.chosen => *known = step,
                            Some(_) => {}
                            None => steps.push(step),
                        }
                    }
                }
                Ok((_, problems)) => skipped.push(problems[0].clone()),
                Err(fault) => skipped.push(format!("{}: {}", addon.name, fault.message)),
            }
        }
        let count = steps.iter().filter(|s| s.chosen).count();
        self.install_steps(game, steps).await?;
        Ok(json!({"updated":count,"skipped":skipped}))
    }
}

/// Whether a version is for this server, for changes that are applied again.
pub fn still_fits(candidate: &Candidate, fit: &Fit) -> bool {
    candidate.fits(fit) && candidate.file.is_some() && !candidate.client_only
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn jar(files: &[(&str, &str)]) -> Reply<Jar> {
        let path = std::env::temp_dir().join(format!("jadro-{}.jar", uuid::Uuid::new_v4()));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let found = inspect(&path);
        std::fs::remove_file(path).unwrap();
        found
    }

    #[test]
    fn jars_say_what_they_are() {
        let found = jar(&[(
            "fabric.mod.json",
            r#"{"id":"a","name":"A Mod","version":"1.2"}"#,
        )])
        .unwrap();
        assert_eq!(
            (found.name.as_deref(), found.version.as_deref()),
            (Some("A Mod"), Some("1.2"))
        );
        let toml =
            "[[mods]]\nmodId=\"b\"\nversion=\"${file.jarVersion}\" #x\ndisplayName=\"B Mod\"\n";
        let manifest = "Manifest-Version: 1.0\nImplementation-Version: 3.4\n";
        let found = jar(&[
            ("META-INF/neoforge.mods.toml", toml),
            ("META-INF/MANIFEST.MF", manifest),
        ])
        .unwrap();
        assert_eq!(
            (found.name.as_deref(), found.version.as_deref()),
            (Some("B Mod"), Some("3.4"))
        );
        assert_eq!(found.loaders, ["neoforge"]);
        let found = jar(&[("plugin.yml", "name: P\nversion: '5'\nmain: x.Y\n")]).unwrap();
        assert_eq!(
            (found.name.as_deref(), found.version.as_deref()),
            (Some("P"), Some("5"))
        );
        assert!(jar(&[("readme.txt", "x")]).unwrap().loaders.is_empty());
    }

    #[test]
    fn file_names_stay_in_the_folder() {
        for bad in ["../a.jar", "a/b.jar", ".a.jar", "a.zip", "a\n.jar", ""] {
            assert!(jar_name(bad).is_err(), "{bad:?}");
        }
        assert!(jar_name("Create 1.21+x.jar").is_ok());
    }
}
