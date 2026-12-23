//! All of a server's files, and worlds on their way in and out.

use crate::{
    Game, Games,
    web::{Saved, Scratch, disk},
};
use jadro_containers::contract::{Call, FileCall, valid_path};
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What an uploaded world may have when unpacked.
const EXPANDED: u64 = 24 << 30;
const ENTRIES: usize = 300_000;
/// Where a world waits until it is complete. Backups leave this folder out.
const ARRIVING: &str = ".jadro/tmp/world";
const SIDES: [&str; 2] = ["_nether", "_the_end"];

/// Whether a path is the server's to show and change; Jadro's own folder isn't.
pub fn open_path(path: &str) -> bool {
    valid_path(path) && path.split('/').next() != Some(".jadro")
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |p| p.0)
}

/// A folder's name that a world can have.
fn world_name(name: &str) -> bool {
    (1..=64).contains(&name.chars().count())
        && open_path(name)
        && name.trim() == name
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
        && !SIDES.iter().any(|s| name.ends_with(s))
}

/// The nearest name a world can have.
fn tidy(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
        .take(64)
        .collect();
    let kept = kept.trim_matches(['.', ' ']);
    if world_name(kept) {
        kept.to_owned()
    } else {
        "world".into()
    }
}

/// Minecraft's version as numbers; None for snapshots.
fn numbers(version: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts.map(|mut p| {
        while p.last() == Some(&0) {
            p.pop();
        }
        p
    })
}

/// The version that last saved a world, from its level.dat without compression.
fn saved_by(data: &[u8]) -> Option<String> {
    struct Nbt<'a>(&'a [u8]);
    impl<'a> Nbt<'a> {
        fn take(&mut self, count: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(count)?;
            self.0 = rest;
            Some(head)
        }
        fn short(&mut self) -> Option<usize> {
            Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?).into())
        }
        fn long(&mut self) -> Option<usize> {
            i32::from_be_bytes(self.take(4)?.try_into().ok()?)
                .try_into()
                .ok()
        }
        fn text(&mut self) -> Option<String> {
            let count = self.short()?;
            Some(String::from_utf8_lossy(self.take(count)?).into_owned())
        }
        /// Goes over a value; inside `Data` and `Version` it looks for `Name`.
        fn value(&mut self, kind: u8, wanted: &[&str], depth: u8) -> Option<Option<String>> {
            if depth > 64 {
                return None;
            }
            let size = match kind {
                1 => 1,
                2 => 2,
                3 | 5 => 4,
                4 | 6 => 8,
                7 => self.long()?,
                8 => {
                    let text = self.text()?;
                    return Some(wanted.is_empty().then_some(text));
                }
                9 => {
                    let kind = self.take(1)?[0];
                    let count = self.long()?;
                    // A list of nothing may claim any length.
                    for _ in 0..if kind == 0 { 0 } else { count } {
                        self.value(kind, &["\0"], depth + 1)?;
                    }
                    0
                }
                10 => loop {
                    let kind = self.take(1)?[0];
                    if kind == 0 {
                        return Some(None);
                    }
                    let name = self.text()?;
                    let inner = match wanted {
                        [first, rest @ ..] if *first == name => rest,
                        _ => &["\0"][..],
                    };
                    if let Some(found) = self.value(kind, inner, depth + 1)? {
                        return Some(Some(found));
                    }
                },
                11 => self.long()?.checked_mul(4)?,
                12 => self.long()?.checked_mul(8)?,
                _ => return None,
            };
            self.take(size)?;
            Some(None)
        }
    }
    let mut nbt = Nbt(data);
    let kind = nbt.take(1)?[0];
    nbt.text()?;
    nbt.value(kind, &["Data", "Version", "Name"], 0)?
}

/// A world in an archive: what is in front of its files, and its own name.
#[derive(Debug, PartialEq)]
struct Found {
    root: String,
    name: String,
}

/// Finds the one world among an archive's names.
fn find_world<'a>(names: impl Iterator<Item = &'a str>, file: &str) -> Reply<Found> {
    let all: BTreeSet<&str> = names
        .filter(|n| !n.starts_with("__MACOSX/"))
        .filter_map(|n| {
            n.strip_suffix("level.dat")
                .filter(|r| r.is_empty() || r.ends_with('/'))
        })
        .collect();
    let mut roots: Vec<&str> = all
        .iter()
        .filter(|root| {
            // The other dimensions of a world lie beside it.
            let name = root.trim_end_matches('/');
            !SIDES.iter().any(|s| {
                name.strip_suffix(s)
                    .is_some_and(|base| all.contains(format!("{base}/").as_str()))
            })
        })
        .copied()
        .collect();
    let depth = |r: &str| r.matches('/').count();
    let least = roots.iter().map(|r| depth(r)).min();
    roots.retain(|r| Some(depth(r)) == least);
    let name = |root: &str| {
        root.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_owned()
    };
    match roots[..] {
        [] => Err(Fault::invalid(
            "There is no Minecraft world in this file. A world is a folder with level.dat in it",
        )),
        [""] => Ok(Found {
            root: String::new(),
            name: tidy(file.rsplit_once('.').map_or(file, |f| f.0)),
        }),
        [root] => Ok(Found {
            root: root.into(),
            name: tidy(&name(root)),
        }),
        _ => Err(Fault::invalid(format!(
            "This file has several worlds: {}. Upload one at a time",
            roots
                .iter()
                .take(6)
                .map(|r| name(r))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Where a file of the archive belongs, or None to leave it out. `beside` keeps the Nether and the
/// End in folders of their own, as Paper has them; the others have them inside the world.
fn belongs(path: &str, root: &str, name: &str, beside: bool) -> Option<String> {
    let last = path.rsplit('/').next()?;
    if last.is_empty() || last == "session.lock" || last == ".DS_Store" {
        return None;
    }
    if let Some(inside) = path.strip_prefix(root) {
        return Some(format!("{name}/{inside}"));
    }
    let base = root.strip_suffix('/')?;
    for (side, folder) in SIDES.iter().zip(["DIM-1/", "DIM1/"]) {
        if let Some(inside) = path.strip_prefix(&format!("{base}{side}/")) {
            return if beside {
                Some(format!("{name}{side}/{inside}"))
            } else {
                inside
                    .starts_with(folder)
                    .then(|| format!("{name}/{inside}"))
            };
        }
    }
    None
}

/// Counts what is read.
struct Counted<R>(R, u64);
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.0.read(buffer)?;
        self.1 += count as u64;
        Ok(count)
    }
}

type Zip = zip::ZipArchive<std::fs::File>;

fn broken() -> Fault {
    Fault::invalid("The ZIP file can't be read. It may be damaged or incomplete")
}

fn open_zip(file: &Path) -> Reply<Zip> {
    let zip = zip::ZipArchive::new(std::fs::File::open(file).map_err(disk)?);
    let zip = zip.map_err(|_| broken())?;
    if zip.len() > ENTRIES {
        return Err(Fault::invalid("The ZIP file has too many files"));
    }
    Ok(zip)
}

/// Turns the chosen files of a ZIP into the tar the machine takes.
fn retar(zip: &mut Zip, target: &Path, place: impl Fn(&str) -> Option<String>) -> Reply<u64> {
    let unsafe_path = || Fault::invalid("The ZIP file has paths that aren't allowed");
    let mut tar = tar::Builder::new(std::fs::File::create(target).map_err(disk)?);
    let (mut left, mut count) = (EXPANDED, 0);
    let mut seen = BTreeSet::new();
    let changed = now();
    for number in 0..zip.len() {
        let mut entry = zip.by_index(number).map_err(|_| broken())?;
        let name = entry.name().to_owned();
        if entry.is_dir() || name.starts_with("__MACOSX/") {
            continue;
        }
        let Some(path) = place(&name) else {
            continue;
        };
        let link = entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000);
        if link || !valid_path(&name) || !valid_path(&path) || !seen.insert(path.clone()) {
            return Err(unsafe_path());
        }
        let size = entry.size();
        left = left
            .checked_sub(size)
            .ok_or_else(|| Fault::new(413, "The files are too large when unpacked"))?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_mtime(changed);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(size);
        // Reading one byte more than announced shows an archive that lies about it.
        let mut data = Counted((&mut entry).take(size + 1), 0);
        tar.append_data(&mut header, &path, &mut data)
            .map_err(|_| broken())?;
        if data.1 != size {
            return Err(broken());
        }
        count += 1;
    }
    tar.into_inner().and_then(|f| f.sync_all()).map_err(disk)?;
    Ok(count)
}

/// Turns the machine's tar into a ZIP for people.
fn rezip(from: &Path, to: &Path, strip: &str) -> Reply<()> {
    let work = || -> std::io::Result<()> {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(to)?);
        let mut tar = tar::Archive::new(std::fs::File::open(from)?);
        for entry in tar.entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
            let path = path.strip_prefix(strip).unwrap_or(&path);
            // A lock says that a game has the world open.
            if path.is_empty() || path.ends_with("session.lock") {
                continue;
            }
            // These are compressed already.
            let packed = [".mca", ".mcc", ".jar", ".zip", ".gz", ".png", ".dat"]
                .iter()
                .any(|e| path.ends_with(e));
            let options = zip::write::SimpleFileOptions::default()
                .large_file(entry.size() >= u64::from(u32::MAX))
                .compression_method(if packed {
                    zip::CompressionMethod::Stored
                } else {
                    zip::CompressionMethod::Deflated
                });
            if kind.is_dir() {
                zip.add_directory(path, options)?;
            } else if kind.is_file() {
                zip.start_file(path, options)?;
                std::io::copy(&mut entry, &mut zip)?;
            }
        }
        zip.finish()?.flush()
    };
    work().map_err(disk)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Fault::internal())?
}

fn hash(file: &Path) -> Reply<String> {
    use sha2::Digest;
    let mut hash = sha2::Sha512::new();
    let mut data = std::fs::File::open(file).map_err(disk)?;
    std::io::copy(&mut data, &mut hash).map_err(disk)?;
    Ok(hex::encode(hash.finalize()))
}

/// Something to send to a person: the file, its name, and its folder, which goes with it.
pub type Ready = (Scratch, PathBuf, String);

impl Games {
    /// Changes in a world that is being played would be lost or damage it.
    pub(crate) fn may_change(&self, game: &Game, path: &str) -> Reply<()> {
        if path.is_empty() || !open_path(path) {
            return Err(Fault::missing());
        }
        if !self.running(game) {
            return Ok(());
        }
        if game.steam().is_some() {
            let used = if game.is_zomboid() {
                crate::zomboid::played(path)
            } else if game.is_terraria() {
                crate::terraria::played(&game.doc.world, path)
            } else if game.is_unturned() {
                crate::unturned::played(&game.doc.world, path)
            } else {
                crate::valheim::played(&game.doc.world, path)
            };
            if used {
                return Err(Fault::conflict(
                    "The server uses this world while it runs. Stop it first",
                ));
            }
            return Ok(());
        }
        let top = path.split('/').next().unwrap_or(path);
        let world = game.doc.world.split('/').next().unwrap_or_default();
        let theirs = top == world || SIDES.iter().any(|s| top.strip_suffix(s) == Some(world));
        if theirs || path == "server.properties" || path == "server.jar" {
            return Err(Fault::conflict(format!(
                "The server uses “{top}” while it runs. Stop it first"
            )));
        }
        Ok(())
    }

    pub(crate) async fn folder(&self, game: &Game, path: &str) -> Reply<Vec<Value>> {
        if !open_path(path) {
            return Err(Fault::missing());
        }
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let mut all = self.list(game, path, 1).await?;
        all.sort_by_cached_key(|e| (!e.folder, e.path.to_lowercase(), e.path.clone()));
        Ok(all
            .into_iter()
            .filter(|e| open_path(&e.path))
            .map(|e| {
                let name = e.path.rsplit('/').next().unwrap_or(&e.path);
                json!({"path":e.path,"name":name,"folder":e.folder,"modified_at":e.modified,
                    "size_bytes":(!e.folder).then_some(e.size),
                    "editable":!e.folder && e.size <= crate::configs::LARGEST && crate::configs::editable(&e.path)})
            })
            .collect())
    }

    /// What is there under this name, if anything.
    pub(crate) async fn entry(
        &self,
        game: &Game,
        path: &str,
    ) -> Reply<Option<crate::transfer::Entry>> {
        let all = self.list(game, parent(path), 1).await?;
        Ok(all.into_iter().find(|e| e.path == path))
    }

    pub(crate) async fn make_folder(&self, game: &Game, path: &str) -> Reply<()> {
        self.may_change(game, path)?;
        let _busy = self.claim(&game.id, "saving")?;
        if self.entry(game, path).await?.is_some() {
            return Err(Fault::conflict("There is something with this name already"));
        }
        let scratch = Scratch::new(&self.root)?;
        let (bundle, folder) = (scratch.0.join("folder.tar"), path.to_owned());
        let target = bundle.clone();
        blocking(move || {
            let mut tar = tar::Builder::new(std::fs::File::create(&target).map_err(disk)?);
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_mtime(now());
            header.set_size(0);
            header.set_entry_type(tar::EntryType::Directory);
            tar.append_data(&mut header, folder, std::io::empty())
                .map_err(disk)?;
            tar.into_inner().map(drop).map_err(disk)
        })
        .await?;
        self.send_tar(game, &bundle).await
    }

    pub(crate) async fn move_file(&self, game: &Game, from: &str, to: &str) -> Reply<()> {
        self.may_change(game, from)?;
        self.may_change(game, to)?;
        if to.starts_with(&format!("{from}/")) {
            return Err(Fault::invalid("A folder can't go inside itself"));
        }
        let _busy = self.claim(&game.id, "saving")?;
        if self.entry(game, to).await?.is_some() {
            return Err(Fault::conflict("There is something with this name already"));
        }
        self.rename(game, from, to).await
    }

    pub(crate) async fn delete_files(&self, game: &Game, paths: Vec<String>) -> Reply<()> {
        if paths.is_empty() || paths.len() > 500 {
            return Err(Fault::invalid("Choose what to delete"));
        }
        for path in &paths {
            self.may_change(game, path)?;
        }
        let _busy = self.claim(&game.id, "saving")?;
        self.remove(game, paths).await
    }

    /// Puts a finished upload where the person wants it.
    pub(crate) async fn place_upload(
        &self,
        game: &Game,
        upload: &str,
        path: &str,
        replace: bool,
    ) -> Reply<()> {
        self.may_change(game, path)?;
        let (_, saved) = self.uploaded(&game.id, upload).await?;
        let _busy = self.claim(&game.id, "saving")?;
        match self.entry(game, path).await? {
            Some(e) if e.folder => {
                return Err(Fault::conflict("There is a folder with this name already"));
            }
            Some(_) if !replace => {
                return Err(Fault::conflict("There is a file with this name already"));
            }
            _ => {}
        }
        let call = FileCall::Write {
            path: path.into(),
            sha512: saved.sha512,
        };
        self.send_file(game, call, &saved.path).await?;
        self.drop_upload(upload).await;
        if path == "server.properties" {
            self.reread(game).await?;
        }
        Ok(())
    }

    /// Unpacks an uploaded ZIP into a folder; files with the same names are replaced.
    pub(crate) async fn unpack_upload(
        &self,
        game: &Game,
        upload: &str,
        folder: &str,
    ) -> Reply<Value> {
        if !open_path(folder) {
            return Err(Fault::missing());
        }
        let (_, saved) = self.uploaded(&game.id, upload).await?;
        let scratch = Scratch::new(&self.root)?;
        let bundle = scratch.0.join("files.tar");
        let front = if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        };
        let (target, zip) = (bundle.clone(), saved.path.clone());
        let mut tops = BTreeSet::new();
        let names: Vec<String> = {
            let zip = zip.clone();
            blocking(move || Ok(open_zip(&zip)?.file_names().map(str::to_owned).collect())).await?
        };
        for name in names.iter().filter(|n| !n.starts_with("__MACOSX/")) {
            let path = format!("{front}{}", name.trim_end_matches('/'));
            if !open_path(&path) {
                return Err(Fault::invalid("The ZIP file has paths that aren't allowed"));
            }
            // One check for each folder at the top is enough.
            if tops.insert(path.split('/').next().unwrap_or_default().to_owned())
                || path == "server.properties"
            {
                self.may_change(game, &path)?;
            }
        }
        let count = blocking(move || {
            retar(&mut open_zip(&zip)?, &target, |name| {
                (!name.ends_with(".DS_Store")).then(|| format!("{front}{name}"))
            })
        })
        .await?;
        self.send_tar(game, &bundle).await?;
        self.drop_upload(upload).await;
        self.reread(game).await?;
        Ok(json!({"files": count}))
    }

    /// Settings Jadro shows come from server.properties.
    async fn reread(&self, game: &Game) -> Reply<()> {
        if let Some(data) = self.read(game, "server.properties").await? {
            let text = String::from_utf8_lossy(&data);
            let values = crate::content::properties(&text).into_iter().collect();
            self.change(&game.id, |g| crate::configs::remember(g, &values))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn send_file(&self, game: &Game, call: FileCall, file: &Path) -> Reply<()> {
        let mut session = self
            .hub
            .open(&game.machine, &self.about(game, call))
            .await?;
        let mut file = tokio::fs::File::open(file).await.map_err(disk)?;
        let mut buffer = vec![0; jadro_link::CHUNK];
        loop {
            let count = file.read(&mut buffer).await.map_err(disk)?;
            if count == 0 {
                break;
            }
            session.send(&buffer[..count]).await?;
        }
        session.finish().await?;
        session.collect(1024).await.map(drop)
    }

    async fn send_tar(&self, game: &Game, bundle: &Path) -> Reply<()> {
        let file = bundle.to_owned();
        let sha512 = blocking(move || hash(&file)).await?;
        self.send_file(game, FileCall::Unpack { sha512 }, bundle)
            .await
    }

    fn about(&self, game: &Game, file: FileCall) -> Call {
        Call::GameFiles {
            id: game.id.clone(),
            image: game.doc.image.clone(),
            file,
        }
    }

    async fn fetch(&self, game: &Game, call: FileCall, target: &Path) -> Reply<()> {
        let mut session = self
            .hub
            .open(&game.machine, &self.about(game, call))
            .await?;
        session.finish().await?;
        let mut file = tokio::fs::File::create(target).await.map_err(disk)?;
        let mut size = 0;
        while let Some(data) = session.next().await? {
            size += data.len() as u64;
            if size > EXPANDED {
                return Err(Fault::new(413, "This is too large to download"));
            }
            file.write_all(&data).await.map_err(disk)?;
        }
        file.flush().await.map_err(disk)
    }

    /// A file as it is, or a folder as a ZIP.
    pub(crate) async fn take(&self, game: &Game, path: &str) -> Reply<Ready> {
        if path.is_empty() || !open_path(path) || game.doc.image.is_empty() {
            return Err(Fault::missing());
        }
        let entry = self.entry(game, path).await?.ok_or_else(Fault::missing)?;
        let name = path.rsplit('/').next().unwrap_or(path);
        if entry.folder {
            let front = parent(path);
            let front = if front.is_empty() {
                String::new()
            } else {
                format!("{front}/")
            };
            return self.zipped(game, vec![path.into()], front, name).await;
        }
        let scratch = Scratch::new(&self.root)?;
        let target = scratch.0.join("file");
        self.fetch(game, FileCall::Read { path: path.into() }, &target)
            .await?;
        Ok((scratch, target, name.into()))
    }

    pub(crate) async fn zipped(
        &self,
        game: &Game,
        paths: Vec<String>,
        strip: String,
        name: &str,
    ) -> Reply<Ready> {
        let scratch = Scratch::new(&self.root)?;
        let (tar, out) = (scratch.0.join("files.tar"), scratch.0.join("files.zip"));
        self.fetch(game, FileCall::Pack { paths }, &tar).await?;
        let target = out.clone();
        blocking(move || {
            rezip(&tar, &target, &strip)?;
            std::fs::remove_file(&tar).map_err(disk)
        })
        .await?;
        Ok((scratch, out, format!("{name}.zip")))
    }

    /// A world with its other dimensions, as a ZIP. A running server saves first and waits.
    pub(crate) async fn take_world(&self, game: &Game, name: &str) -> Reply<Ready> {
        if game.is_valheim() {
            return self.take_valheim_world(game, name).await;
        }
        if game.is_zomboid() {
            return self.take_zomboid_world(game).await;
        }
        if game.is_terraria() {
            return self.take_terraria_world(game, name).await;
        }
        if game.is_unturned() {
            return self.take_unturned_world(game, name).await;
        }
        if !world_folder(name) || self.entry(game, name).await?.is_none_or(|e| !e.folder) {
            return Err(Fault::missing());
        }
        let _busy = self.claim(&game.id, "backing up")?;
        let paths = std::iter::once(name.to_owned())
            .chain(SIDES.iter().map(|s| format!("{name}{s}")))
            .collect();
        if !self.running(game) || name != game.doc.world {
            return self.zipped(game, paths, String::new(), name).await;
        }
        let made = async {
            self.quiet(game).await?;
            self.zipped(game, paths, String::new(), name).await
        }
        .await;
        // Whatever happened, the server must write again.
        self.loud(game).await?;
        made
    }

    /// Looks at an uploaded world without changing anything.
    pub(crate) async fn check_world(&self, game: &Game, upload: &str) -> Reply<Value> {
        let (file, saved) = self.uploaded(&game.id, upload).await?;
        let (found, version) = read_world(file, saved).await?;
        let taken = self.entry(game, &found.name).await?.is_some();
        let newer = version
            .as_deref()
            .is_some_and(|v| newer(v, &game.doc.version));
        Ok(json!({"name":found.name,"version":version,"exists":taken,"newer":newer}))
    }

    /// Puts an uploaded world on the server. The caller has claimed the server.
    pub(crate) async fn bring_world(&self, game: &Game, order: &WorldOrder) -> Reply<Value> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        let (file, saved) = self.uploaded(&game.id, &order.upload).await?;
        let path = saved.path.clone();
        let (found, version) = read_world(file, saved).await?;
        if let Some(version) = version.filter(|v| newer(v, &game.doc.version)) {
            return Err(Fault::conflict(format!(
                "This world was last played in Minecraft {version}, and the server runs {}. Minecraft can't open newer worlds. Change the server's version first",
                game.doc.version
            )));
        }
        let name = match order.name.as_deref().map(str::trim) {
            None | Some("") => found.name.clone(),
            Some(name) if world_name(name) => name.to_owned(),
            _ => {
                return Err(Fault::invalid(
                    "A world's name can have letters, digits, spaces, - and _",
                ));
            }
        };
        let there = self.list(game, "", 2).await?;
        let taken = there.iter().any(|e| e.path == name);
        if taken
            && !there.iter().any(|e| e.path == format!("{name}/level.dat"))
            && name != game.doc.world
        {
            return Err(Fault::conflict(format!(
                "“{name}” is a folder of the server. Choose another name"
            )));
        }
        if taken && !order.replace {
            return Err(Fault::conflict(format!(
                "There is a world called “{name}” already"
            )));
        }
        let scratch = Scratch::new(&self.root)?;
        let bundle = scratch.0.join("world.tar");
        let beside = crate::software::takes_plugins(&game.doc.kind);
        let (target, root, own) = (bundle.clone(), found.root, name.clone());
        blocking(move || {
            retar(&mut open_zip(&path)?, &target, |file| {
                belongs(file, &root, &own, beside).map(|p| format!("{ARRIVING}/{p}"))
            })
        })
        .await?;
        if taken {
            self.back_up(game, "world").await?;
        }
        self.remove(game, vec![ARRIVING.into()]).await?;
        let arrived = async {
            self.send_tar(game, &bundle).await?;
            let mut old = vec![name.clone()];
            old.extend(SIDES.iter().map(|s| format!("{name}{s}")));
            self.remove(game, old).await?;
            let folders = self.list(game, ARRIVING, 1).await?;
            for folder in folders {
                let end = folder
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                self.rename(game, &folder.path, &end).await?;
            }
            Ok(())
        }
        .await;
        self.remove(game, vec![ARRIVING.into()]).await?;
        arrived.map_err(|fault: Fault| {
            if taken {
                Fault::new(
                    fault.status.as_u16(),
                    format!(
                        "{}. The newest backup has the state from before",
                        fault.message.trim_end_matches('.')
                    ),
                )
            } else {
                fault
            }
        })?;
        self.drop_upload(&order.upload).await;
        if order.play {
            self.activate(game, &name).await?;
        }
        Ok(json!({"name": name}))
    }

    pub(crate) async fn delete_world(&self, game: &Game, name: &str) -> Reply<()> {
        if game.is_valheim() {
            return self.delete_valheim_world(game, name).await;
        }
        if game.is_terraria() {
            return self.delete_terraria_world(game, name).await;
        }
        if game.is_unturned() {
            return self.delete_unturned_world(game, name).await;
        }
        if game.is_zomboid() {
            return Err(Fault::missing());
        }
        if !world_folder(name)
            || self
                .entry(game, &format!("{name}/level.dat"))
                .await?
                .is_none()
        {
            return Err(Fault::missing());
        }
        if name == game.doc.world {
            return Err(Fault::conflict(
                "The server plays this world. Switch to another one first",
            ));
        }
        let _busy = self.claim(&game.id, "saving")?;
        let mut paths = vec![name.to_owned()];
        paths.extend(SIDES.iter().map(|s| format!("{name}{s}")));
        self.remove(game, paths).await
    }
}

/// Worlds that are there already may have any name.
fn world_folder(name: &str) -> bool {
    !name.is_empty() && open_path(name)
}

fn newer(world: &str, server: &str) -> bool {
    matches!((numbers(world), numbers(server)), (Some(w), Some(s)) if w > s)
}

async fn read_world(file: String, saved: Saved) -> Reply<(Found, Option<String>)> {
    blocking(move || {
        let mut zip = open_zip(&saved.path)?;
        let found = find_world(zip.file_names(), &file)?;
        let mut data = Vec::new();
        zip.by_name(&format!("{}level.dat", found.root))
            .map_err(|_| broken())?
            .take(16 << 20)
            .read_to_end(&mut data)
            .map_err(|_| broken())?;
        let mut plain = Vec::new();
        let version = flate2::read::GzDecoder::new(&data[..])
            .take(64 << 20)
            .read_to_end(&mut plain)
            .ok()
            .and_then(|_| saved_by(&plain));
        Ok((found, version))
    })
    .await
}

#[derive(serde::Deserialize)]
pub struct WorldOrder {
    pub upload: String,
    pub name: Option<String>,
    #[serde(default)]
    pub replace: bool,
    /// Play it from the next start on.
    #[serde(default)]
    pub play: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let path = std::env::temp_dir().join(format!("jadro-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        path
    }
    fn zip_of(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn one_world_is_found() {
        let find = |names: &[&str]| find_world(names.iter().copied(), "My Save.zip");
        let found = |root: &str, name: &str| Found {
            root: root.into(),
            name: name.into(),
        };
        assert_eq!(
            find(&["level.dat", "region/r.0.0.mca"]).unwrap(),
            found("", "My Save")
        );
        assert_eq!(
            find(&["a/New World!/level.dat", "a/x"]).unwrap(),
            found("a/New World!/", "New World")
        );
        let paper = [
            "w/level.dat",
            "w_nether/level.dat",
            "w_the_end/level.dat",
            "__MACOSX/q/level.dat",
        ];
        assert_eq!(find(&paper).unwrap(), found("w/", "w"));
        assert_eq!(
            find(&["w/level.dat", "w/backup/old/level.dat"]).unwrap(),
            found("w/", "w")
        );
        assert!(
            find(&["a/level.dat", "b/level.dat"])
                .unwrap_err()
                .message
                .contains("a, b")
        );
        assert!(find(&["readme.txt", "mylevel.dat"]).is_err());
    }

    #[test]
    fn dimensions_go_where_the_server_looks() {
        let at = |path, beside| belongs(path, "s/w/", "New", beside);
        assert_eq!(at("s/w/region/a.mca", false).unwrap(), "New/region/a.mca");
        assert_eq!(
            at("s/w_nether/DIM-1/region/a.mca", true).unwrap(),
            "New_nether/DIM-1/region/a.mca"
        );
        assert_eq!(
            at("s/w_nether/DIM-1/region/a.mca", false).unwrap(),
            "New/DIM-1/region/a.mca"
        );
        assert_eq!(at("s/w_the_end/DIM1/a", false).unwrap(), "New/DIM1/a");
        for left in [
            "s/w_nether/level.dat",
            "s/other",
            "s/w/session.lock",
            "s/w/.DS_Store",
            "s/w/region/",
        ] {
            assert_eq!(at(left, false), None, "{left}");
        }
    }

    #[test]
    fn versions_are_read_and_compared() {
        let text = |t: &str| [&(t.len() as u16).to_be_bytes()[..], t.as_bytes()].concat();
        let mut data = vec![10];
        data.extend(text(""));
        data.push(10);
        data.extend(text("Data"));
        // A list, an array and a Name elsewhere come first.
        data.extend([9]);
        data.extend(text("L"));
        data.extend([8, 0, 0, 0, 1]);
        data.extend(text("x"));
        data.push(11);
        data.extend(text("A"));
        data.extend([0, 0, 0, 1, 0, 0, 0, 9]);
        data.push(8);
        data.extend(text("Name"));
        data.extend(text("wrong"));
        data.push(10);
        data.extend(text("Version"));
        data.push(8);
        data.extend(text("Name"));
        data.extend(text("1.21.4"));
        data.extend([0, 0, 0]);
        assert_eq!(saved_by(&data).unwrap(), "1.21.4");
        for cut in 0..data.len() {
            let _ = saved_by(&data[..cut]);
        }
        assert!(newer("1.21.4", "1.20.1") && newer("26.1", "1.21.11") && newer("1.21.1", "1.21"));
        assert!(!newer("1.20", "1.20.0") && !newer("25w14a", "1.20") && !newer("1.9", "1.10"));
    }

    #[test]
    fn archives_become_tar_and_back() {
        let root = folder();
        let (zip, tar, back) = (root.join("a.zip"), root.join("a.tar"), root.join("b.zip"));
        zip_of(
            &zip,
            &[
                ("w/level.dat", b"L"),
                ("w/data/x.txt", b"hello"),
                ("other", b"no"),
            ],
        );
        let place = |n: &str| belongs(n, "w/", "N", false);
        assert_eq!(retar(&mut open_zip(&zip).unwrap(), &tar, place).unwrap(), 2);
        rezip(&tar, &back, "").unwrap();
        let mut found = open_zip(&back).unwrap();
        let mut names: Vec<_> = found.file_names().map(str::to_owned).collect();
        names.sort();
        assert_eq!(names, ["N/data/x.txt", "N/level.dat"]);
        let mut text = String::new();
        found
            .by_name("N/data/x.txt")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "hello");
        for bad in ["w/../../etc/x", "w//x", "w/a\\b"] {
            zip_of(&zip, &[("w/level.dat", b"L"), (bad, b"x")]);
            assert!(
                retar(&mut open_zip(&zip).unwrap(), &tar, place).is_err(),
                "{bad}"
            );
        }
        std::fs::write(&zip, b"not a zip").unwrap();
        assert!(open_zip(&zip).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn jadros_own_folder_stays_closed() {
        assert!(open_path("") && open_path("config/a.toml") && open_path("x/.jadro"));
        assert!(!open_path(".jadro") && !open_path(".jadro/previous/x") && !open_path("../x"));
        assert!(
            world_name("My World-2")
                && !world_name("w_nether")
                && !world_name("a/b")
                && !world_name(".x")
        );
    }
}
