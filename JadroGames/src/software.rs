//! Which server software exists, and where its official download is.

use crate::web::{Remote, Web};
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{cmp::Ordering, time::Duration};

const HOUR: Duration = Duration::from_secs(3600);

pub struct Build {
    pub java: u16,
    /// The mod loader's own version.
    pub loader: Option<String>,
    pub file: Remote,
    /// The file is an installer rather than the server.
    pub installer: bool,
    /// Java options before `-jar`.
    pub options: Vec<String>,
}

pub fn name(kind: &str) -> &str {
    match kind {
        "vanilla" => "Vanilla",
        "paper" => "Paper",
        "purpur" => "Purpur",
        "fabric" => "Fabric",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        other => other,
    }
}
pub fn takes_mods(kind: &str) -> bool {
    matches!(kind, "fabric" | "forge" | "neoforge")
}
pub fn takes_plugins(kind: &str) -> bool {
    matches!(kind, "paper" | "purpur")
}
/// Loaders whose files a server of this kind runs.
pub fn loaders(kind: &str) -> &'static [&'static str] {
    match kind {
        "fabric" => &["fabric"],
        "forge" => &["forge"],
        "neoforge" => &["neoforge"],
        "paper" => &["paper", "spigot", "bukkit"],
        "purpur" => &["purpur", "paper", "spigot", "bukkit"],
        _ => &[],
    }
}

/// Orders versions by their numbers; a pre-release comes before its release.
pub fn compare(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| -> (Vec<u32>, bool) {
        let plain = v.split(['-', '+']).next().unwrap_or(v);
        let mut numbers: Vec<u32> = plain.split('.').map(|p| p.parse().unwrap_or(0)).collect();
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        (numbers, plain.len() == v.len())
    };
    parts(a).cmp(&parts(b))
}
fn at_least(version: &str, other: &str) -> bool {
    compare(version, other) != Ordering::Less
}

fn strings(value: &Value) -> Vec<String> {
    let list = value.as_array().into_iter().flatten();
    list.filter_map(|v| v.as_str().map(str::to_owned)).collect()
}

/// The game version a NeoForge version is for.
fn neoforge_game(version: &str) -> Option<String> {
    let mut parts = version.split(['.', '-']);
    let (major, minor) = (
        parts.next()?.parse::<u32>().ok()?,
        parts.next()?.parse::<u32>().ok()?,
    );
    let (game, patch) = if major >= 26 {
        (
            format!("{major}.{minor}"),
            parts.next()?.parse::<u32>().ok()?,
        )
    } else {
        (format!("1.{major}"), minor)
    };
    Some(if patch == 0 {
        game
    } else {
        format!("{game}.{patch}")
    })
}

impl Web {
    async fn mojang(&self) -> Reply<Vec<(String, bool, String)>> {
        let url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
        let list = self.json(url, HOUR).await?;
        let versions = list["versions"].as_array().into_iter().flatten();
        Ok(versions
            .filter_map(|v| {
                let text = |key: &str| v[key].as_str().map(str::to_owned);
                Some((text("id")?, v["type"] == "release", text("url")?))
            })
            .collect())
    }

    async fn neoforge(&self) -> Reply<Vec<(String, String)>> {
        let url = "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
        let list = self.json(url, HOUR).await?;
        // Snapshot builds carry a "+"; the list is oldest first.
        let versions = strings(&list["versions"]).into_iter().rev();
        Ok(versions
            .filter(|v| !v.contains('+'))
            .filter_map(|v| Some((neoforge_game(&v)?, v)))
            .collect())
    }

    async fn forge(&self) -> Reply<Vec<(String, String)>> {
        let url = "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
        let list = self.json(url, HOUR).await?;
        let mut versions = std::collections::BTreeMap::new();
        for (key, value) in list["promos"].as_object().into_iter().flatten() {
            let (Some((game, channel)), Some(version)) = (key.rsplit_once('-'), value.as_str())
            else {
                continue;
            };
            if channel == "recommended" || !versions.contains_key(game) {
                versions.insert(game.to_owned(), version.to_owned());
            }
        }
        Ok(versions.into_iter().collect())
    }

    /// Versions of one kind of server, newest first, with whether each is a release.
    pub async fn games(&self, kind: &str) -> Reply<Vec<(String, bool)>> {
        let releases = self.mojang().await?;
        let mut list: Vec<(String, bool)> = match kind {
            // Older ones have a known hole in their logging that Mojang fixed by hand only.
            "vanilla" => {
                let newest = releases
                    .first()
                    .filter(|v| !v.1)
                    .map(|v| (v.0.clone(), false));
                let mut list: Vec<_> = releases
                    .iter()
                    .filter(|v| v.1 && at_least(&v.0, "1.17"))
                    .map(|v| (v.0.clone(), true))
                    .collect();
                list.splice(0..0, newest);
                return Ok(list);
            }
            "paper" => {
                let url = "https://fill.papermc.io/v3/projects/paper";
                let families = self.json(url, HOUR).await?;
                let families = families["versions"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                families
                    .values()
                    .flat_map(strings)
                    .map(|v| (v, true))
                    .collect()
            }
            "purpur" => {
                let list = self
                    .json("https://api.purpurmc.org/v2/purpur", HOUR)
                    .await?;
                strings(&list["versions"])
                    .into_iter()
                    .map(|v| (v, true))
                    .collect()
            }
            "fabric" => {
                let url = "https://meta.fabricmc.net/v2/versions/game";
                let list = self.json(url, HOUR).await?;
                let list = list.as_array().into_iter().flatten();
                list.filter(|v| v["stable"] == true)
                    .filter_map(|v| Some((v["version"].as_str()?.to_owned(), true)))
                    .collect()
            }
            "forge" => {
                let list = self.forge().await?.into_iter();
                list.filter(|v| at_least(&v.0, "1.12.2"))
                    .map(|v| (v.0, true))
                    .collect()
            }
            "neoforge" => {
                let mut list: Vec<(String, bool)> = Vec::new();
                for (game, version) in self.neoforge().await? {
                    let stable = !version.contains('-');
                    match list.iter_mut().find(|v| v.0 == game) {
                        Some(entry) => entry.1 |= stable,
                        None => list.push((game, stable)),
                    }
                }
                list
            }
            _ => return Err(Fault::invalid("Choose a server type from the list")),
        };
        // Only what Mojang released, so nothing here needs a version it doesn't have.
        list.retain(|v| releases.iter().any(|r| r.1 && r.0 == v.0));
        list.sort_by(|a, b| compare(&b.0, &a.0));
        list.dedup_by(|a, b| a.0 == b.0);
        Ok(list)
    }

    /// What can be made now. A source that doesn't answer is left out.
    pub async fn types(&self) -> Vec<Value> {
        let kinds = ["vanilla", "paper", "purpur", "fabric", "forge", "neoforge"];
        let [a, b, c, d, e, f] = kinds.map(|kind| self.games(kind));
        let (a, b, c, d, e, f) = tokio::join!(a, b, c, d, e, f);
        let found = kinds.into_iter().zip([a, b, c, d, e, f]);
        found
            .filter_map(|(kind, versions)| {
                let versions = versions.ok()?.into_iter();
                let versions: Vec<_> = versions
                    .map(|(id, stable)| json!({"id":id,"stable":stable}))
                    .collect();
                Some(
                    json!({"id":kind,"name":name(kind),"edition":"java","versions":versions,
                    "mods":takes_mods(kind),"plugins":takes_plugins(kind)}),
                )
            })
            .collect()
    }

    /// Finds the official download. `loader` asks for an exact loader version, as a modpack does.
    pub async fn build(&self, kind: &str, game: &str, loader: Option<&str>) -> Reply<Build> {
        let unknown =
            || Fault::invalid(format!("{} doesn't exist for Minecraft {game}", name(kind)));
        let releases = self.mojang().await?;
        let mojang = releases.iter().find(|v| v.0 == game).ok_or_else(unknown)?;
        let details = self.json(&mojang.2, HOUR).await?;
        let java = match details["javaVersion"]["majorVersion"].as_u64().unwrap_or(8) {
            0..=8 => 8,
            9..=17 => 17,
            18..=21 => 21,
            _ => 25,
        };
        let mut build = Build {
            java,
            loader: None,
            file: Remote::default(),
            installer: false,
            options: Vec::new(),
        };
        if !at_least(game, "1.18.1") {
            build
                .options
                .push("-Dlog4j2.formatMsgNoLookups=true".into());
        }
        match kind {
            "vanilla" => {
                let server = &details["downloads"]["server"];
                build.file.url = server["url"].as_str().ok_or_else(unknown)?.into();
                build.file.sha1 = Some(server["sha1"].as_str().ok_or_else(unknown)?.into());
            }
            "paper" => {
                let url = format!(
                    "https://fill.papermc.io/v3/projects/paper/versions/{game}/builds/latest"
                );
                let latest = self.json(&url, Duration::from_secs(300)).await?;
                let file = &latest["downloads"]["server:default"];
                build.file.url = file["url"].as_str().ok_or_else(unknown)?.into();
                build.file.sha256 = Some(
                    file["checksums"]["sha256"]
                        .as_str()
                        .ok_or_else(unknown)?
                        .into(),
                );
                build.options.extend([
                    "-Dterminal.jline=false".into(),
                    "-Dterminal.ansi=false".into(),
                ]);
            }
            "purpur" => {
                let url = format!("https://api.purpurmc.org/v2/purpur/{game}/latest");
                let latest = self.json(&url, Duration::from_secs(300)).await?;
                let number = latest["build"].as_str().ok_or_else(unknown)?;
                build.file.url =
                    format!("https://api.purpurmc.org/v2/purpur/{game}/{number}/download");
                build.file.md5 = Some(latest["md5"].as_str().ok_or_else(unknown)?.into());
                build.options.extend([
                    "-Dterminal.jline=false".into(),
                    "-Dterminal.ansi=false".into(),
                ]);
            }
            "fabric" => {
                let stable = |list: &Value, key: &str| -> Option<String> {
                    let list = list.as_array()?;
                    let version =
                        |v: &Value| v.pointer(key).and_then(Value::as_str).map(str::to_owned);
                    list.iter()
                        .find(|v| v["stable"] == true || v["loader"]["stable"] == true)
                        .or(list.first())
                        .and_then(version)
                };
                let url = format!("https://meta.fabricmc.net/v2/versions/loader/{game}");
                let list = self.json(&url, HOUR).await?;
                let version = match loader {
                    Some(version) => version.to_owned(),
                    None => stable(&list, "/loader/version").ok_or_else(unknown)?,
                };
                let list = self
                    .json("https://meta.fabricmc.net/v2/versions/installer", HOUR)
                    .await?;
                let installer = stable(&list, "/version").ok_or_else(unknown)?;
                // Fabric publishes no checksum for this file; it is built for each request.
                build.file.url = format!(
                    "https://meta.fabricmc.net/v2/versions/loader/{game}/{}/{installer}/server/jar",
                    crate::web::encode(&version)
                );
                build.loader = Some(version);
            }
            "forge" | "neoforge" => {
                let list = if kind == "forge" {
                    self.forge().await?
                } else {
                    self.neoforge().await?
                };
                let version = match loader {
                    Some(version) => version.to_owned(),
                    None => {
                        let mut fits = list.into_iter().filter(|v| v.0 == game).map(|v| v.1);
                        let newest = fits.next().ok_or_else(unknown)?;
                        if newest.contains('-') {
                            fits.find(|v| !v.contains('-')).unwrap_or(newest)
                        } else {
                            newest
                        }
                    }
                };
                if !version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                {
                    return Err(unknown());
                }
                build.file.url = if kind == "forge" {
                    format!(
                        "https://maven.minecraftforge.net/net/minecraftforge/forge/{game}-{version}/forge-{game}-{version}-installer.jar"
                    )
                } else {
                    format!(
                        "https://maven.neoforged.net/releases/net/neoforged/neoforge/{version}/neoforge-{version}-installer.jar"
                    )
                };
                let sha1 = self
                    .text(&format!("{}.sha1", build.file.url))
                    .await
                    .map_err(|fault| {
                        if fault.status == 404 {
                            unknown()
                        } else {
                            fault
                        }
                    })?;
                build.file.sha1 = Some(sha1.chars().take(40).collect());
                build.loader = Some(version);
                build.installer = true;
            }
            _ => return Err(Fault::invalid("Choose a server type from the list")),
        }
        Ok(build)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_ordered_and_matched() {
        assert_eq!(compare("1.21.11", "1.21.9"), Ordering::Greater);
        assert_eq!(compare("26.1", "1.21.11"), Ordering::Greater);
        assert_eq!(compare("26.4-rc-1", "26.4"), Ordering::Less);
        assert_eq!(compare("1.21", "1.21.0"), Ordering::Equal);
        for (neo, game) in [
            ("21.1.77", "1.21.1"),
            ("21.0.10", "1.21"),
            ("26.4.1.3-beta", "26.4.1"),
            ("26.4.0.34-beta", "26.4"),
        ] {
            assert_eq!(neoforge_game(neo).as_deref(), Some(game));
        }
    }
}
