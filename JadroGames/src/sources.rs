//! Modrinth and CurseForge, seen as the same thing.

use crate::{
    software::loaders,
    web::{Remote, Web, encode},
};
use chrono::DateTime;
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

const MODRINTH: &str = "https://api.modrinth.com/v2";
const SHORT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub id: String,
    pub source: String,
    pub name: String,
    pub icon: Option<String>,
    pub page: Option<String>,
    pub client_side: String,
    pub server_side: String,
}

/// One version of a project, with its file.
#[derive(Clone, Debug, Default)]
pub struct Candidate {
    pub id: String,
    pub project: String,
    pub name: String,
    pub channel: String,
    pub games: Vec<String>,
    pub loaders: Vec<String>,
    pub published_at: Option<i64>,
    /// Project, version if it must be that one, and `required`, `optional` or `incompatible`.
    pub needs: Vec<(String, Option<String>, String)>,
    pub file_name: String,
    pub size: u64,
    /// None when the author doesn't let other apps download it.
    pub file: Option<Remote>,
    pub client_only: bool,
}

/// What a server runs, to find what fits it.
#[derive(Clone, Debug)]
pub struct Fit {
    pub kind: String,
    pub game: String,
}

impl Candidate {
    pub fn fits(&self, fit: &Fit) -> bool {
        self.games.contains(&fit.game)
            && self
                .loaders
                .iter()
                .any(|l| loaders(&fit.kind).contains(&l.as_str()))
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}
fn list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(text)
        .collect()
}
fn time(value: &Value) -> Option<i64> {
    Some(
        DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp(),
    )
}
fn known(source: &str) -> Reply<bool> {
    match source {
        "modrinth" => Ok(true),
        "curseforge" => Ok(false),
        _ => Err(Fault::invalid("Choose Modrinth or CurseForge")),
    }
}
fn number(id: &str) -> Reply<u64> {
    id.parse().map_err(|_| Fault::missing())
}

fn modrinth_version(v: &Value) -> Option<Candidate> {
    let files = v["files"].as_array()?;
    let file = files
        .iter()
        .find(|f| f["primary"] == true)
        .or(files.first())?;
    let needs = v["dependencies"].as_array().into_iter().flatten();
    Some(Candidate {
        id: text(&v["id"])?,
        project: text(&v["project_id"])?,
        name: text(&v["version_number"])?,
        channel: text(&v["version_type"])?,
        games: list(&v["game_versions"]),
        loaders: list(&v["loaders"]),
        published_at: time(&v["date_published"]),
        needs: needs
            .filter_map(|d| {
                Some((
                    text(&d["project_id"])?,
                    text(&d["version_id"]),
                    text(&d["dependency_type"])?,
                ))
            })
            .collect(),
        file_name: text(&file["filename"])?,
        size: file["size"].as_u64().unwrap_or(0),
        file: Some(Remote {
            url: text(&file["url"])?,
            sha1: text(&file["hashes"]["sha1"]),
            sha512: Some(text(&file["hashes"]["sha512"])?),
            ..Default::default()
        }),
        client_only: false,
    })
}

fn curseforge_file(v: &Value) -> Option<Candidate> {
    let tags = list(&v["gameVersions"]);
    let hash = |kind: u64| {
        let hashes = v["hashes"].as_array()?;
        text(&hashes.iter().find(|h| h["algo"] == kind)?["value"])
    };
    let sha1 = hash(1);
    let needs = v["dependencies"].as_array().into_iter().flatten();
    Some(Candidate {
        id: v["id"].as_u64()?.to_string(),
        project: v["modId"].as_u64()?.to_string(),
        name: text(&v["displayName"])?,
        channel: match v["releaseType"].as_u64() {
            Some(2) => "beta",
            Some(3) => "alpha",
            _ => "release",
        }
        .into(),
        loaders: [
            "Forge", "Fabric", "NeoForge", "Quilt", "Bukkit", "Spigot", "Paper",
        ]
        .iter()
        .filter(|l| tags.iter().any(|t| t == *l))
        .map(|l| l.to_lowercase())
        .collect(),
        client_only: tags.iter().any(|t| t == "Client") && !tags.iter().any(|t| t == "Server"),
        games: tags
            .into_iter()
            .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
            .collect(),
        published_at: time(&v["fileDate"]),
        needs: needs
            .filter_map(|d| {
                let kind = match d["relationType"].as_u64()? {
                    3 => "required",
                    5 => "incompatible",
                    _ => "optional",
                };
                Some((d["modId"].as_u64()?.to_string(), None, kind.into()))
            })
            .collect(),
        file_name: text(&v["fileName"])?,
        size: v["fileLength"].as_u64().unwrap_or(0),
        // Without a hash there is nothing to check it against, so it isn't downloaded.
        file: text(&v["downloadUrl"])
            .filter(|_| sha1.is_some())
            .map(|url| Remote {
                url: url.replace(' ', "%20"),
                sha1,
                ..Default::default()
            }),
    })
}

fn curseforge_loader(kind: &str) -> Option<u8> {
    match kind {
        "forge" => Some(1),
        "fabric" => Some(4),
        "neoforge" => Some(6),
        _ => None,
    }
}

impl Web {
    pub async fn search(
        &self,
        source: &str,
        kind: &str,
        fit: &Fit,
        query: &str,
        offset: u64,
        limit: u64,
    ) -> Reply<Value> {
        let limit = limit.clamp(1, 50);
        if !matches!(kind, "mod" | "plugin" | "modpack") {
            return Err(Fault::invalid("Search for mods, plugins or modpacks"));
        }
        if known(source)? {
            let mut facets = vec![vec![format!("project_type:{kind}")]];
            if kind != "modpack" {
                facets.push(
                    loaders(&fit.kind)
                        .iter()
                        .map(|l| format!("categories:{l}"))
                        .collect(),
                );
                facets.push(vec![format!("versions:{}", fit.game)]);
            }
            if kind != "plugin" {
                facets.push(vec![
                    "server_side:required".into(),
                    "server_side:optional".into(),
                ]);
            }
            let url = format!(
                "{MODRINTH}/search?query={}&offset={offset}&limit={limit}&facets={}",
                encode(query),
                encode(&json!(facets).to_string())
            );
            let found = self.json(&url, SHORT).await?;
            let hits = found["hits"].as_array().into_iter().flatten();
            let items: Vec<_> = hits.map(|h| json!({
                "id":h["project_id"],"source":"modrinth","name":h["title"],"summary":h["description"],
                "author":h["author"],"downloads":h["downloads"],"updated_at":time(&h["date_modified"]),
                "categories":h["display_categories"],"license":h["license"],"client_side":h["client_side"],
                "page_url":format!("https://modrinth.com/{kind}/{}", h["slug"].as_str().unwrap_or_default()),
                "icon":self.icon(h["icon_url"].as_str()),"distribution":true})).collect();
            let total = found["total_hits"].as_u64().unwrap_or(0);
            let after = offset + items.len() as u64;
            let next = (!items.is_empty() && after < total).then_some(after);
            return Ok(json!({"items":items,"total":total,"next_offset":next}));
        }
        let class = match kind {
            "mod" => 6,
            "plugin" => 5,
            _ => 4471,
        };
        let mut path = format!(
            "/mods/search?gameId=432&classId={class}&sortField=2&sortOrder=desc&index={offset}&pageSize={limit}&searchFilter={}",
            encode(query)
        );
        if kind != "modpack" {
            path += &format!("&gameVersion={}", encode(&fit.game));
            if let Some(loader) = curseforge_loader(&fit.kind) {
                path += &format!("&modLoaderType={loader}");
            }
        }
        let found = self.curseforge(&path, None).await?;
        let hits = found["data"].as_array().into_iter().flatten();
        let items: Vec<_> = hits.map(|h| json!({
            "id":h["id"].to_string(),"source":"curseforge","name":h["name"],"summary":h["summary"],
            "author":h["authors"][0]["name"],"downloads":h["downloadCount"].as_f64().map(|d| d as u64),
            "updated_at":time(&h["dateModified"]),
            "categories":h["categories"].as_array().map(|c| c.iter().map(|c| c["name"].clone()).collect::<Vec<_>>()),
            "license":null,"client_side":"unknown","page_url":h["links"]["websiteUrl"],
            "icon":self.icon(h["logo"]["thumbnailUrl"].as_str()),
            // Missing means the author never turned it off.
            "distribution":h["allowModDistribution"] != false})).collect();
        // The site refuses to page beyond 10,000 results.
        let total = found["pagination"]["totalCount"]
            .as_u64()
            .unwrap_or(0)
            .min(10_000);
        let after = offset + items.len() as u64;
        let next = (!items.is_empty() && after < total).then_some(after);
        Ok(json!({"items":items,"total":total,"next_offset":next}))
    }

    /// Newest first. Without `fit`, every version, as for modpacks.
    pub async fn versions(
        &self,
        source: &str,
        project: &str,
        fit: Option<&Fit>,
    ) -> Reply<Vec<Candidate>> {
        if known(source)? {
            let mut url = format!(
                "{MODRINTH}/project/{}/version?include_changelog=false",
                encode(project)
            );
            if let Some(fit) = fit {
                let (loaders, games) = (json!(loaders(&fit.kind)), json!([fit.game]));
                url += &format!(
                    "&loaders={}&game_versions={}",
                    encode(&loaders.to_string()),
                    encode(&games.to_string())
                );
            }
            let found = self.json(&url, SHORT).await?;
            let found = found.as_array().into_iter().flatten();
            return Ok(found.filter_map(modrinth_version).collect());
        }
        let mut path = format!("/mods/{}/files?pageSize=50", number(project)?);
        if let Some(fit) = fit {
            path += &format!("&gameVersion={}", encode(&fit.game));
            if let Some(loader) = curseforge_loader(&fit.kind) {
                path += &format!("&modLoaderType={loader}");
            }
        }
        let found = self.curseforge(&path, None).await?;
        let found = found["data"].as_array().into_iter().flatten();
        Ok(found.filter_map(curseforge_file).collect())
    }

    /// Exact versions by ID.
    pub async fn exact(&self, source: &str, ids: &[String]) -> Reply<Vec<Candidate>> {
        let mut out = Vec::new();
        let modrinth = known(source)?;
        for ids in ids.chunks(100) {
            if modrinth {
                let url = format!(
                    "{MODRINTH}/versions?ids={}",
                    encode(&json!(ids).to_string())
                );
                let found = self.json(&url, SHORT).await?;
                out.extend(
                    found
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(modrinth_version),
                );
            } else {
                let ids: Vec<u64> = ids.iter().map(|id| number(id)).collect::<Reply<_>>()?;
                let found = self
                    .curseforge("/mods/files", Some(&json!({"fileIds":ids})))
                    .await?;
                let found = found["data"].as_array().into_iter().flatten();
                out.extend(found.filter_map(curseforge_file));
            }
        }
        Ok(out)
    }

    pub async fn version(&self, source: &str, project: &str, id: &str) -> Reply<Candidate> {
        let found = self.exact(source, &[id.to_owned()]).await?;
        let found = found
            .into_iter()
            .find(|v| v.id == id)
            .ok_or_else(Fault::missing)?;
        // The same project under its other name would otherwise be installed twice.
        if found.project != project {
            return Err(Fault::invalid("This version belongs to another project"));
        }
        Ok(found)
    }

    pub async fn projects(&self, source: &str, ids: &[String]) -> Reply<HashMap<String, Project>> {
        let mut out = HashMap::new();
        let modrinth = known(source)?;
        for ids in ids.chunks(100) {
            let found = if modrinth {
                let url = format!(
                    "{MODRINTH}/projects?ids={}",
                    encode(&json!(ids).to_string())
                );
                self.json(&url, SHORT).await?
            } else {
                let ids: Vec<u64> = ids.iter().map(|id| number(id)).collect::<Reply<_>>()?;
                self.curseforge("/mods", Some(&json!({"modIds":ids})))
                    .await?["data"]
                    .take()
            };
            for p in found.as_array().into_iter().flatten() {
                let side = |key: &str| text(&p[key]).unwrap_or_else(|| "unknown".into());
                let project = if modrinth {
                    Project {
                        id: side("id"),
                        name: side("title"),
                        icon: text(&p["icon_url"]),
                        page: Some(format!(
                            "https://modrinth.com/{}/{}",
                            side("project_type"),
                            side("slug")
                        )),
                        client_side: side("client_side"),
                        server_side: side("server_side"),
                        source: source.into(),
                    }
                } else {
                    Project {
                        id: p["id"].to_string(),
                        name: side("name"),
                        icon: text(&p["logo"]["thumbnailUrl"]),
                        page: text(&p["links"]["websiteUrl"]),
                        client_side: "unknown".into(),
                        server_side: "unknown".into(),
                        source: source.into(),
                    }
                };
                out.insert(project.id.clone(), project);
            }
        }
        Ok(out)
    }

    /// Finds Modrinth versions by the SHA-512 of their files.
    pub async fn recognize(&self, hashes: &[String]) -> Reply<HashMap<String, Candidate>> {
        if hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let body = json!({"hashes":hashes,"algorithm":"sha512"});
        let found = self
            .post(&format!("{MODRINTH}/version_files"), &body)
            .await?;
        let found = found.as_object().into_iter().flatten();
        Ok(found
            .filter_map(|(hash, v)| Some((hash.clone(), modrinth_version(v)?)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curseforge_files_become_candidates() {
        // Shaped like the documented API answer; no request was made for it.
        let file = json!({"id":5,"modId":7,"displayName":"Mod 1.2","releaseType":2,"fileName":"mod 1.2.jar",
            "fileLength":10,"fileDate":"2026-01-01T00:00:00Z","downloadUrl":"https://edge.forgecdn.net/files/5/mod 1.2.jar",
            "hashes":[{"value":"aa","algo":1},{"value":"bb","algo":2}],
            "gameVersions":["1.21.1","NeoForge","Client"],
            "dependencies":[{"modId":9,"relationType":3},{"modId":8,"relationType":2}]});
        let found = curseforge_file(&file).unwrap();
        assert!(found.client_only && found.channel == "beta");
        assert!(found.fits(&Fit {
            kind: "neoforge".into(),
            game: "1.21.1".into()
        }));
        assert!(!found.fits(&Fit {
            kind: "fabric".into(),
            game: "1.21.1".into()
        }));
        assert_eq!(found.needs[0], ("9".into(), None, "required".into()));
        assert_eq!(found.file.as_ref().unwrap().sha1.as_deref(), Some("aa"));
        assert!(!found.file.unwrap().url.contains(' '));
        for key in ["downloadUrl", "hashes"] {
            let mut blocked = file.clone();
            blocked[key] = Value::Null;
            assert!(curseforge_file(&blocked).unwrap().file.is_none());
        }
    }
}
