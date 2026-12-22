//! Requests to the game and mod sites: known hosts only, bounded, and every file checked.

use jadro_link::{Fault, Reply};
use reqwest::{Client, Method, RequestBuilder, Url, redirect::Policy};
use serde_json::Value;
use sha2::Digest;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

const HOSTS: [&str; 29] = [
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launcher.mojang.com",
    "api.mojang.com",
    "fill.papermc.io",
    "fill-data.papermc.io",
    "api.purpurmc.org",
    "meta.fabricmc.net",
    "files.minecraftforge.net",
    "maven.minecraftforge.net",
    "maven.neoforged.net",
    "api.modrinth.com",
    "cdn.modrinth.com",
    "api.curseforge.com",
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
    "media.forgecdn.net",
    "github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "gitlab.com",
    "maven.fabricmc.net",
    "maven.creeperhost.net",
    "api.steampowered.com",
    "api.tailscale.com",
    "api.playit.gg",
    "steamcommunity.com",
    "images.steamusercontent.com",
];
pub const LARGEST: u64 = 2 << 30;
const JSON: u64 = 32 << 20;

fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.host_str().is_some_and(|host| HOSTS.contains(&host))
}

/// CurseForge's own hosts. Its API and its file downloads both ask for the key.
fn takes_key(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    allowed(url) && (host == "api.curseforge.com" || host.ends_with(".forgecdn.net"))
}

#[derive(Clone, Debug, Default)]
pub struct Remote {
    pub url: String,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub sha512: Option<String>,
    pub md5: Option<String>,
}

/// A checked file in the temporary folder.
#[derive(Clone, Debug)]
pub struct Saved {
    pub path: PathBuf,
    pub size: u64,
    pub sha1: String,
    pub sha512: String,
}

pub struct Web {
    client: Client,
    /// Follows redirects only where the CurseForge key may go.
    with_key: Client,
    answers: Mutex<HashMap<String, (Instant, Value)>>,
    icons: Mutex<HashMap<String, String>>,
    /// Sites that just didn't answer, so nobody waits for them again and again.
    silent: Mutex<HashMap<String, Instant>>,
    key_file: PathBuf,
}

impl Web {
    pub fn new(root: &Path) -> anyhow::Result<Self> {
        let client = |reachable: fn(&Url) -> bool| {
            let redirects = Policy::custom(move |attempt| {
                if attempt.previous().len() > 5 || !reachable(attempt.url()) {
                    attempt.error("the download leads to an unknown site")
                } else {
                    attempt.follow()
                }
            });
            Client::builder()
                .user_agent("JadroServer/0.1 (self-hosted game servers)")
                .https_only(true)
                .redirect(redirects)
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(30))
                .build()
        };
        Ok(Self {
            client: client(allowed)?,
            with_key: client(takes_key)?,
            answers: Mutex::default(),
            icons: Mutex::default(),
            silent: Mutex::default(),
            key_file: root.join("curseforge.key"),
        })
    }

    fn request(&self, method: Method, url: &str) -> Reply<(String, RequestBuilder)> {
        let url = Url::parse(url).map_err(|_| Fault::invalid("The address is invalid"))?;
        if !allowed(&url) {
            return Err(Fault::invalid("Files can only come from the known sites"));
        }
        let host = url.host_str().unwrap_or_default().to_owned();
        let client = if takes_key(&url) {
            &self.with_key
        } else {
            &self.client
        };
        Ok((host, client.request(method, url)))
    }

    async fn fetch(&self, host: &str, request: RequestBuilder, limit: u64) -> Reply<Vec<u8>> {
        let silent = || Fault::new(502, format!("{host} doesn't answer"));
        {
            let mut hosts = self.silent.lock().unwrap_or_else(|e| e.into_inner());
            hosts.retain(|_, at| at.elapsed() < Duration::from_secs(20));
            if hosts.contains_key(host) {
                return Err(silent());
            }
        }
        let mut response = request.send().await.map_err(|_| {
            let mut hosts = self.silent.lock().unwrap_or_else(|e| e.into_inner());
            hosts.insert(host.to_owned(), Instant::now());
            silent()
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status.as_u16() {
                404 => Fault::missing(),
                401 | 403 if host == "api.curseforge.com" => {
                    Fault::conflict("CurseForge rejected the key")
                }
                429 => Fault::new(
                    503,
                    format!("{host} wants fewer requests. Try again shortly"),
                ),
                _ => Fault::new(502, format!("{host} answered with an error ({status})")),
            });
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| silent())? {
            if (data.len() + chunk.len()) as u64 > limit {
                return Err(Fault::new(502, format!("{host}'s answer is too large")));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    /// A public JSON answer, remembered for `keep`.
    pub async fn json(&self, url: &str, keep: Duration) -> Reply<Value> {
        let known = |answers: &HashMap<String, (Instant, Value)>| {
            answers
                .get(url)
                .filter(|(at, _)| at.elapsed() < keep)
                .map(|(_, value)| value.clone())
        };
        if let Some(value) = known(&self.answers.lock().unwrap_or_else(|e| e.into_inner())) {
            return Ok(value);
        }
        let (host, request) = self.request(Method::GET, url)?;
        let data = match self.fetch(&host, request, JSON).await {
            Ok(data) => data,
            // An older answer is better than none while a site is down.
            Err(fault) if fault.status.is_server_error() => {
                let answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
                return answers.get(url).map(|a| a.1.clone()).ok_or(fault);
            }
            Err(fault) => return Err(fault),
        };
        let value: Value = serde_json::from_slice(&data)
            .map_err(|_| Fault::new(502, format!("{host}'s answer is invalid")))?;
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        if answers.len() > 400 {
            answers.clear();
        }
        answers.insert(url.to_owned(), (Instant::now(), value.clone()));
        Ok(value)
    }

    pub async fn text(&self, url: &str) -> Reply<String> {
        let (host, request) = self.request(Method::GET, url)?;
        let data = self.fetch(&host, request, 64 * 1024).await?;
        Ok(String::from_utf8_lossy(&data).trim().to_owned())
    }

    /// A web page, for a site without an open API.
    pub async fn page(&self, url: &str, limit: u64) -> Reply<String> {
        let (host, request) = self.request(Method::GET, url)?;
        let data = self.fetch(&host, request, limit).await?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    /// Posts a form and remembers the JSON answer for a few minutes.
    pub async fn form(&self, url: &str, fields: &[(String, String)]) -> Reply<Value> {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let name = format!("{url} {}", hex::encode(sha2::Sha256::digest(&body)));
        let known = {
            let answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
            answers
                .get(&name)
                .filter(|a| a.0.elapsed() < Duration::from_secs(300))
                .map(|a| a.1.clone())
        };
        if let Some(value) = known {
            return Ok(value);
        }
        let (host, request) = self.request(Method::POST, url)?;
        let request = request
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        let data = self.fetch(&host, request, JSON).await?;
        let value: Value = serde_json::from_slice(&data)
            .map_err(|_| Fault::new(502, format!("{host}'s answer is invalid")))?;
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        if answers.len() > 400 {
            answers.clear();
        }
        answers.insert(name, (Instant::now(), value.clone()));
        Ok(value)
    }

    pub async fn post(&self, url: &str, body: &Value) -> Reply<Value> {
        let (host, request) = self.request(Method::POST, url)?;
        let data = self.fetch(&host, request.json(body), JSON).await?;
        serde_json::from_slice(&data)
            .map_err(|_| Fault::new(502, format!("{host}'s answer is invalid")))
    }

    /// As `post`, remembering the answer for `keep`.
    pub async fn post_kept(&self, url: &str, body: &Value, keep: Duration) -> Reply<Value> {
        let name = format!(
            "{url} {}",
            hex::encode(sha2::Sha256::digest(body.to_string()))
        );
        let known = {
            let answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
            answers
                .get(&name)
                .filter(|a| a.0.elapsed() < keep)
                .map(|a| a.1.clone())
        };
        if let Some(value) = known {
            return Ok(value);
        }
        let value = self.post(url, body).await?;
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers.insert(name, (Instant::now(), value.clone()));
        Ok(value)
    }

    /// CurseForge's terms don't allow keeping answers, so nothing here is remembered.
    pub async fn curseforge(&self, path: &str, body: Option<&Value>) -> Reply<Value> {
        let key = self
            .key()
            .await
            .ok_or_else(|| Fault::conflict("CurseForge needs a key"))?;
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let url = format!("https://api.curseforge.com/v1{path}");
        let (host, mut request) = self.request(method, &url)?;
        request = request.header("x-api-key", key);
        if let Some(body) = body {
            request = request.json(body);
        }
        let data = self.fetch(&host, request, JSON).await?;
        serde_json::from_slice(&data).map_err(|_| Fault::new(502, "CurseForge's answer is invalid"))
    }

    pub async fn key(&self) -> Option<String> {
        let key = tokio::fs::read_to_string(&self.key_file).await.ok()?;
        (!key.is_empty()).then_some(key)
    }

    /// Written with access for this service only, and never returned.
    pub async fn set_key(&self, key: &str) -> Reply<()> {
        if key.is_empty() {
            return match tokio::fs::remove_file(&self.key_file).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(Fault::internal())
                }
                _ => Ok(()),
            };
        }
        keep_secret(&self.key_file, key.as_bytes()).await
    }

    /// One call to playit.gg. Its own refusals are the inner error; the key is never logged.
    pub async fn playit(
        &self,
        path: &str,
        key: Option<&str>,
        body: &Value,
    ) -> Reply<Result<Value, Value>> {
        let silent = || Fault::new(502, "playit.gg doesn't answer");
        let mut request = self.playit_request(path)?.json(body);
        if let Some(key) = key {
            request = request.header("authorization", format!("Agent-Key {key}"));
        }
        // Its refusals carry their reason whatever the status is.
        let mut response = request.send().await.map_err(|_| silent())?;
        if response.status().as_u16() == 429 {
            return Err(Fault::new(
                503,
                "playit.gg wants fewer requests. Try again shortly",
            ));
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| silent())? {
            if data.len() + chunk.len() > 4 << 20 {
                return Err(Fault::new(502, "playit.gg's answer is too large"));
            }
            data.extend_from_slice(&chunk);
        }
        let answer: Value = serde_json::from_slice(&data)
            .map_err(|_| Fault::new(502, "playit.gg's answer is invalid"))?;
        match answer["status"].as_str() {
            Some("success") => Ok(Ok(answer["data"].clone())),
            Some("fail" | "error") => Ok(Err(answer["data"].clone())),
            _ => Err(Fault::new(502, "playit.gg's answer is invalid")),
        }
    }

    fn playit_request(&self, path: &str) -> Reply<RequestBuilder> {
        // Tests run against a stand-in on loopback; released builds know only the real one.
        #[cfg(debug_assertions)]
        if let Ok(base) = std::env::var("JADRO_TEST_PLAYIT") {
            return Ok(Client::new().post(format!("{base}{path}")));
        }
        let url = format!("https://api.playit.gg{path}");
        self.request(Method::POST, &url).map(|r| r.1)
    }

    /// A short-lived token for an OAuth client of the owner's tailnet.
    pub async fn tailscale_token(&self, id: &str, secret: &str) -> Reply<String> {
        let (host, request) =
            self.request(Method::POST, "https://api.tailscale.com/api/v2/oauth/token")?;
        let request = request
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!(
                "client_id={}&client_secret={}",
                encode(id),
                encode(secret)
            ));
        let data = self.fetch(&host, request, JSON).await.map_err(refused)?;
        let answer: Value = serde_json::from_slice(&data).unwrap_or_default();
        answer["access_token"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Fault::new(502, "Tailscale's answer is invalid"))
    }

    /// A key that adds one device with `tag`, once, within `seconds`.
    pub async fn tailscale_key(
        &self,
        id: &str,
        secret: &str,
        tag: &str,
        seconds: i64,
        name: &str,
    ) -> Reply<String> {
        let token = self.tailscale_token(id, secret).await?;
        let (host, request) = self.request(
            Method::POST,
            "https://api.tailscale.com/api/v2/tailnet/-/keys",
        )?;
        let body = serde_json::json!({
            "capabilities": {"devices": {"create": {
                "reusable": false, "ephemeral": false, "preauthorized": true, "tags": [tag]}}},
            "expirySeconds": seconds, "description": format!("Jadro host {name}"),
        });
        let request = request.bearer_auth(token).json(&body);
        let data = self.fetch(&host, request, JSON).await.map_err(refused)?;
        let answer: Value = serde_json::from_slice(&data).unwrap_or_default();
        answer["key"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Fault::new(502, "Tailscale's answer is invalid"))
    }

    /// Downloads a file and compares it with every hash its site published.
    pub async fn download(&self, remote: &Remote, to: &Path) -> Reply<Saved> {
        let (host, mut request) = self.request(Method::GET, &remote.url)?;
        if Url::parse(&remote.url).is_ok_and(|url| takes_key(&url))
            && let Some(key) = self.key().await
        {
            request = request.header("x-api-key", key);
        }
        let broken = || Fault::new(502, format!("The download from {host} was interrupted"));
        let mut response = request.send().await.map_err(|_| broken())?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(Fault::new(
                502,
                format!("{host} doesn't have the file ({status})"),
            ));
        }
        let mut file = tokio::fs::File::create(to).await.map_err(disk)?;
        let (mut one, mut two) = (sha1::Sha1::new(), sha2::Sha256::new());
        let (mut five, mut md5) = (sha2::Sha512::new(), md5::Md5::new());
        let mut size = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| broken())? {
            size += chunk.len() as u64;
            if size > LARGEST {
                return Err(Fault::new(413, "The file is larger than 2 GB"));
            }
            one.update(&chunk);
            five.update(&chunk);
            if remote.sha256.is_some() {
                two.update(&chunk);
            }
            if remote.md5.is_some() {
                md5.update(&chunk);
            }
            file.write_all(&chunk).await.map_err(disk)?;
        }
        file.flush().await.map_err(disk)?;
        let saved = Saved {
            path: to.to_owned(),
            size,
            sha1: hex::encode(one.finalize()),
            sha512: hex::encode(five.finalize()),
        };
        let same = |wanted: &Option<String>, got: &str| {
            wanted.as_ref().is_none_or(|w| w.eq_ignore_ascii_case(got))
        };
        if same(&remote.sha1, &saved.sha1)
            && same(&remote.sha512, &saved.sha512)
            && same(&remote.sha256, &hex::encode(two.finalize()))
            && same(&remote.md5, &hex::encode(md5.finalize()))
        {
            return Ok(saved);
        }
        let _ = tokio::fs::remove_file(to).await;
        Err(Fault::new(
            502,
            format!("A file from {host} doesn't match its checksum"),
        ))
    }

    /// A path on this server for a picture on one of the sites.
    pub fn icon(&self, url: Option<&str>) -> Value {
        let Some(url) = url.filter(|u| {
            u.starts_with("https://cdn.modrinth.com/")
                || u.starts_with("https://media.forgecdn.net/")
                || u.starts_with("https://images.steamusercontent.com/")
        }) else {
            return Value::Null;
        };
        let key = hex::encode(&sha2::Sha256::digest(url.as_bytes())[..10]);
        let mut icons = self.icons.lock().unwrap_or_else(|e| e.into_inner());
        if icons.len() > 5000 {
            icons.clear();
        }
        icons.insert(key.clone(), url.to_owned());
        format!("/v1/games/icon?key={key}").into()
    }

    /// Only pictures this server has just named, so this can't be used to fetch anything else.
    pub async fn picture(&self, key: &str) -> Reply<(&'static str, Vec<u8>)> {
        let url = self
            .icons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
            .ok_or_else(Fault::missing)?;
        let (host, request) = self.request(Method::GET, &url)?;
        let data = self.fetch(&host, request, 2 << 20).await?;
        let kind = match &data[..] {
            [0x89, b'P', b'N', b'G', ..] => "image/png",
            [0xff, 0xd8, 0xff, ..] => "image/jpeg",
            [b'G', b'I', b'F', b'8', ..] => "image/gif",
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => "image/webp",
            _ => return Err(Fault::missing()),
        };
        Ok((kind, data))
    }
}

pub fn disk(_: std::io::Error) -> Fault {
    Fault::new(507, "The server can't store the file")
}

fn refused(fault: Fault) -> Fault {
    if fault.message.contains("(40") {
        return Fault::conflict(
            "Tailscale refused. Check the client's ID and secret, that it may write auth keys, and that the tag is in your access rules",
        );
    }
    fault
}

/// Replaces a file only this service may read, in one step.
pub async fn keep_secret(path: &Path, data: &[u8]) -> Reply<()> {
    let part = path.with_extension("part");
    let _ = tokio::fs::remove_file(&part).await;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let write = async {
        let mut file = options.open(&part).await?;
        file.write_all(data).await?;
        file.sync_all().await?;
        tokio::fs::rename(&part, path).await
    };
    write.await.map_err(|_| Fault::internal())
}

/// Percent-encodes one value of a query or path.
pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A folder for one piece of work, removed at its end.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(root: &Path) -> Reply<Self> {
        let path = root.join("tmp").join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&path).map_err(disk)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_sites_over_https() {
        for bad in [
            "http://cdn.modrinth.com/a",
            "https://cdn.modrinth.com.evil.test/a",
            "https://user@cdn.modrinth.com/a",
            "https://cdn.modrinth.com:8443/a",
            "https://127.0.0.1/a",
            "file:///etc/passwd",
        ] {
            assert!(!allowed(&Url::parse(bad).unwrap()), "{bad}");
        }
        assert!(allowed(
            &Url::parse("https://cdn.modrinth.com/data/a").unwrap()
        ));
    }
}
