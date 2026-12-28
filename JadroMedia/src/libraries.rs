//! Managing Jellyfin's libraries: which folders they have, who may see them, and looking for new
//! titles. Core uses an administrator's token of its own for this and never for watching.

use super::{Binding, read_bindings};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    routing::{get, patch, post, put},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use jadro_identity::Identity;
use jadro_link::{Fault, Reply};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpStream, sync::Mutex, time::timeout};
use uuid::Uuid;

/// Jellyfin ties a token to the device it was made for, so the two uses have one each.
const MANAGER: &str = r#"MediaBrowser Client="JadroServer", Device="Library Manager", DeviceId="jadro-library-manager", Version="1""#;
const LIMIT: usize = 4 * 1024 * 1024;
const MOST_FOLDERS: usize = 16;

#[derive(Clone)]
struct Libraries {
    identity: Identity,
    db: SqlitePool,
    jellyfin: Jellyfin,
    bindings: PathBuf,
    roots: Roots,
    /// One change at a time: access is read, changed and written back.
    change: Arc<Mutex<()>>,
}

// ---- Talking to Jellyfin ----

#[derive(Clone)]
struct Jellyfin {
    address: String,
    admin_file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdminToken {
    token: String,
}

fn odd_answer() -> Fault {
    Fault::new(
        502,
        "The media server gave an answer Jadro doesn't understand",
    )
}

/// A path with its values encoded.
fn at(path: &str, values: &[(&str, &str)]) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(values)
        .finish();
    format!("{path}?{query}")
}

impl Jellyfin {
    fn configured() -> Option<Self> {
        let admin_file = PathBuf::from(std::env::var_os("JADRO_MEDIA_ADMIN_FILE")?);
        Some(Self {
            address: super::UPSTREAM.into(),
            admin_file,
        })
    }

    async fn token(&self) -> Reply<String> {
        let unset = || Fault::new(503, "Jadro's access to the media server isn't set up");
        let text = tokio::fs::read_to_string(&self.admin_file)
            .await
            .map_err(|_| unset())?;
        let AdminToken { token } = serde_json::from_str(&text).map_err(|_| unset())?;
        super::plain_token(&token)
            .then_some(token)
            .ok_or_else(unset)
    }

    async fn send(
        &self,
        client: &str,
        token: Option<&str>,
        method: Method,
        path: &str,
        data: Option<Value>,
    ) -> Reply<(StatusCode, Bytes)> {
        let authorization = match token {
            Some(token) => format!(r#"{client}, Token="{token}""#),
            None => client.to_owned(),
        };
        timeout(Duration::from_secs(20), async {
            let stream = TcpStream::connect(&self.address)
                .await
                .map_err(|_| Fault::new(503, "The media server isn't running"))?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|_| odd_answer())?;
            let _driver = super::ConnectionDriver(tokio::spawn(async move {
                let _ = connection.await;
            }));
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("host", &self.address)
                .header("connection", "close")
                .header("authorization", authorization)
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    data.map(|value| value.to_string()).unwrap_or_default(),
                )))
                .map_err(|_| odd_answer())?;
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| odd_answer())?;
            let status = response.status();
            let body = Limited::new(response.into_body(), LIMIT)
                .collect()
                .await
                .map_err(|_| odd_answer())?;
            Ok((status, body.to_bytes()))
        })
        .await
        .map_err(|_| Fault::new(504, "The media server took too long to answer"))?
    }

    /// As the administrator. `None` for what doesn't exist.
    async fn ask(&self, method: Method, path: &str, data: Option<Value>) -> Reply<Option<Bytes>> {
        let token = self.token().await?;
        let (status, body) = self.send(MANAGER, Some(&token), method, path, data).await?;
        match status {
            status if status.is_success() => Ok(Some(body)),
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Fault::new(
                503,
                "The media server no longer accepts Jadro's access. Set it up again on the server",
            )),
            StatusCode::BAD_REQUEST => Err(Fault::invalid("The media server refused that")),
            _ => Err(odd_answer()),
        }
    }
    async fn read<T: serde::de::DeserializeOwned>(&self, path: &str) -> Reply<T> {
        let body = self
            .ask(Method::GET, path, None)
            .await?
            .ok_or_else(odd_answer)?;
        serde_json::from_slice(&body).map_err(|_| odd_answer())
    }
    async fn act(&self, method: Method, path: &str, data: Option<Value>) -> Reply<()> {
        self.ask(method, path, data)
            .await?
            .map(|_| ())
            .ok_or_else(|| Fault::new(404, "The media server no longer has that"))
    }

    async fn libraries(&self) -> Reply<Vec<Library>> {
        self.read("/Library/VirtualFolders").await
    }
    async fn library(&self, id: Uuid) -> Reply<Library> {
        self.libraries()
            .await?
            .into_iter()
            .find(|library| library.id() == Some(id))
            .ok_or_else(|| Fault::new(404, "That library no longer exists"))
    }
    async fn users(&self) -> Reply<Vec<User>> {
        self.read("/Users").await
    }
    /// The folders in a folder, or `None` if it doesn't exist.
    async fn folders(&self, path: &str) -> Reply<Option<Vec<Entry>>> {
        let query = at(
            "/Environment/DirectoryContents",
            &[("path", path), ("includeDirectories", "true")],
        );
        match self.ask(Method::GET, &query, None).await? {
            Some(body) => serde_json::from_slice(&body)
                .map(Some)
                .map_err(|_| odd_answer()),
            None => Ok(None),
        }
    }
    async fn scan(&self) -> Reply<Scan> {
        let tasks: Vec<ScheduledTask> = self.read("/ScheduledTasks").await?;
        let task = tasks
            .into_iter()
            .find(|task| task.key == "RefreshLibrary")
            .ok_or_else(odd_answer)?;
        let running = task.state != "Idle";
        Ok(Scan {
            running,
            progress: task
                .current_progress_percentage
                .filter(|_| running)
                .map(|percent| (percent / 100.0).clamp(0.0, 1.0)),
            finished_at: task
                .last_execution_result
                .as_ref()
                .and_then(|result| result.end_time_utc.clone()),
            result: task.last_execution_result.and_then(|result| result.status),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Library {
    name: String,
    /// Missing for a moment after a library was renamed.
    item_id: Option<String>,
    collection_type: Option<String>,
    #[serde(default)]
    locations: Vec<String>,
}

impl Library {
    fn id(&self) -> Option<Uuid> {
        Uuid::parse_str(self.item_id.as_deref()?).ok()
    }
    fn kind(&self) -> &'static str {
        match self.collection_type.as_deref() {
            Some("movies") => "movies",
            Some("tvshows") => "shows",
            Some("music") => "music",
            _ => "other",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    id: String,
    name: String,
    /// Kept whole, because Jellyfin only takes all of it back.
    policy: serde_json::Map<String, Value>,
}

impl User {
    fn sees_all(&self) -> bool {
        self.policy.get("EnableAllFolders") == Some(&Value::Bool(true))
    }
    fn folders(&self) -> BTreeSet<Uuid> {
        self.policy
            .get("EnabledFolders")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|id| Uuid::parse_str(id.as_str()?).ok())
            .collect()
    }
    fn sees(&self, library: Uuid) -> bool {
        self.sees_all() || self.folders().contains(&library)
    }
    /// The policy with exactly these libraries, and nothing else changed.
    fn limited_to(&self, libraries: &BTreeSet<Uuid>) -> Value {
        let mut policy = self.policy.clone();
        policy.insert("EnableAllFolders".into(), false.into());
        policy.insert(
            "EnabledFolders".into(),
            libraries
                .iter()
                .map(|id| Value::from(id.simple().to_string()))
                .collect(),
        );
        policy.into()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    name: String,
    path: String,
    #[serde(rename = "Type")]
    kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ScheduledTask {
    key: String,
    state: String,
    current_progress_percentage: Option<f64>,
    last_execution_result: Option<TaskResult>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TaskResult {
    status: Option<String>,
    end_time_utc: Option<String>,
}
#[derive(serde::Serialize)]
struct Scan {
    running: bool,
    /// From zero to one, while it runs.
    progress: Option<f64>,
    finished_at: Option<String>,
    /// Jellyfin's word for how the last one ended, such as `Completed` or `Failed`.
    result: Option<String>,
}

// ---- Folders ----

/// The folders on the media server that libraries may use, from `JADRO_MEDIA_FOLDERS`. Clients
/// only see names below them.
#[derive(Clone)]
struct Roots(Vec<String>);

impl Roots {
    fn new(list: &str) -> Self {
        Self(
            list.split(':')
                .map(|root| root.trim().trim_end_matches('/'))
                .filter(|root| root.starts_with('/') && root.len() > 1)
                .map(str::to_owned)
                .collect(),
        )
    }
    fn label(root: &str) -> &str {
        root.rsplit('/').next().unwrap_or(root)
    }
    /// Where a name leads, if it stays below one of the folders.
    fn path(&self, name: &str) -> Option<String> {
        let plain = |part: &str| {
            !part.is_empty() && part != "." && part != ".." && !part.chars().any(char::is_control)
        };
        if name.len() > 500 || name.contains('\\') || !name.split('/').all(plain) {
            return None;
        }
        if let [root] = self.0.as_slice() {
            return Some(format!("{root}/{name}"));
        }
        let (first, rest) = name.split_once('/').unwrap_or((name, ""));
        let root = self.0.iter().find(|root| Self::label(root) == first)?;
        Some(if rest.is_empty() {
            root.clone()
        } else {
            format!("{root}/{rest}")
        })
    }
    /// The name of a path, or `None` for one that isn't below any of the folders.
    fn name(&self, path: &str) -> Option<String> {
        self.0.iter().find_map(|root| {
            let rest = path.strip_prefix(root.as_str())?;
            match (self.0.len(), rest.strip_prefix('/')) {
                (1, Some(rest)) if !rest.is_empty() => Some(rest.to_owned()),
                (1, _) => None,
                (_, Some(rest)) => Some(format!("{}/{rest}", Self::label(root))),
                (_, None) => rest.is_empty().then(|| Self::label(root).to_owned()),
            }
        })
    }
}

/// Whether one folder is the other or lies in it.
fn overlap(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    within(a, b) || within(b, a)
}

/// Jellyfin makes a folder with this name for itself.
fn checked_title(title: &str) -> Reply<String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 60 {
        return Err(Fault::invalid(
            "Give the library a name of up to 60 characters",
        ));
    }
    if title.starts_with('.')
        || title.ends_with('.')
        || title
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
    {
        return Err(Fault::invalid(
            r#"The name can't start or end with a dot or contain / \ : * ? " < > |"#,
        ));
    }
    Ok(title.to_owned())
}

impl Libraries {
    /// The folders' paths, after checking that they exist and no other library has them.
    async fn checked_folders(
        &self,
        names: &[String],
        others: &[Library],
        own: Option<Uuid>,
    ) -> Reply<Vec<String>> {
        if names.is_empty() {
            return Err(Fault::invalid("Choose at least one folder"));
        }
        if names.len() > MOST_FOLDERS {
            return Err(Fault::invalid("A library can have up to 16 folders"));
        }
        let mut paths: Vec<String> = Vec::new();
        for name in names {
            let missing = || Fault::invalid(format!("There is no folder “{name}” for media"));
            let path = self.roots.path(name).ok_or_else(missing)?;
            if paths.iter().any(|other| overlap(other, &path)) {
                return Err(Fault::invalid(format!(
                    "“{name}” is in the list twice, or lies in another folder of it"
                )));
            }
            for other in others
                .iter()
                .filter(|other| own.is_none() || other.id() != own)
            {
                if other.locations.iter().any(|used| overlap(used, &path)) {
                    return Err(Fault::conflict(format!(
                        "“{name}” already belongs to “{}”",
                        other.name
                    )));
                }
            }
            if self.jellyfin.folders(&path).await?.is_none() {
                return Err(missing());
            }
            paths.push(path);
        }
        Ok(paths)
    }

    // ---- Who may see a library ----

    /// Every active account, with the media account it watches with.
    async fn people(&self) -> Reply<Vec<Person>> {
        let host = read_bindings(&self.bindings).await?;
        let made: BTreeMap<String, String> =
            sqlx::query_as("SELECT operator_id,jellyfin_user_id FROM media_links")
                .fetch_all(&self.db)
                .await?
                .into_iter()
                .collect();
        let accounts: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,username FROM operators WHERE disabled_at IS NULL ORDER BY username",
        )
        .fetch_all(&self.db)
        .await?;
        Ok(accounts
            .into_iter()
            .map(|(id, username)| Person {
                by_host: host.contains_key(&id),
                watcher: host
                    .get(&id)
                    .map(|binding| &binding.jellyfin_user_id)
                    .or_else(|| made.get(&id))
                    .and_then(|user| Uuid::parse_str(user).ok()),
                id,
                username,
            })
            .collect())
    }

    async fn limit(&self, user: &User, libraries: &BTreeSet<Uuid>) -> Reply<()> {
        self.jellyfin
            .act(
                Method::POST,
                &format!("/Users/{}/Policy", user.id),
                Some(user.limited_to(libraries)),
            )
            .await
    }

    /// Lets exactly these accounts see a library.
    async fn set_people(&self, library: Uuid, wanted: &BTreeSet<Uuid>) -> Reply<()> {
        let people = self.people().await?;
        if let Some(unknown) = wanted
            .iter()
            .find(|id| !people.iter().any(|person| person.is(**id)))
        {
            return Err(Fault::invalid(format!("There is no account {unknown}")));
        }
        let users = self.jellyfin.users().await?;
        let everything: BTreeSet<Uuid> = self
            .jellyfin
            .libraries()
            .await?
            .iter()
            .filter_map(Library::id)
            .collect();
        for person in &people {
            let allowed = wanted.iter().any(|id| person.is(*id));
            let user = person
                .watcher
                .and_then(|id| users.iter().find(|user| same(&user.id, id)));
            match user {
                Some(user) if user.sees(library) != allowed => {
                    let mut seen = if user.sees_all() {
                        everything.clone()
                    } else {
                        user.folders()
                    };
                    if allowed {
                        seen.insert(library);
                    } else {
                        seen.remove(&library);
                    }
                    self.limit(user, &seen).await?;
                }
                None if allowed => self.link(person, library, &users).await?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Makes a media account for somebody who had none, limited before it can be used.
    async fn link(&self, person: &Person, library: Uuid, users: &[User]) -> Reply<()> {
        if person.by_host {
            return Err(Fault::conflict(format!(
                "The media account of {} is gone from the media server",
                person.username
            )));
        }
        // One that Jadro made and somebody deleted there is made anew.
        sqlx::query("DELETE FROM media_links WHERE operator_id=?")
            .bind(&person.id)
            .execute(&self.db)
            .await?;
        let mut name = format!("jadro-{}", person.username);
        if users
            .iter()
            .any(|user| user.name.eq_ignore_ascii_case(&name))
        {
            name = format!("{name}-{}", &person.id[..8]);
        }
        let password = jadro_common::token();
        let body = self
            .jellyfin
            .ask(
                Method::POST,
                "/Users/New",
                Some(json!({"Name":name,"Password":password})),
            )
            .await?
            .ok_or_else(odd_answer)?;
        let mut user: User = serde_json::from_slice(&body).map_err(|_| odd_answer())?;
        let made = async {
            for (key, value) in [("IsHidden", true), ("EnableContentDeletion", false)] {
                user.policy.insert(key.into(), value.into());
            }
            // A new account sees everything until it is told otherwise.
            self.limit(&user, &BTreeSet::from([library])).await?;
            let (status, body) = self
                .jellyfin
                .send(
                    super::AUTH_CLIENT,
                    None,
                    Method::POST,
                    "/Users/AuthenticateByName",
                    Some(json!({"Username":name,"Pw":password})),
                )
                .await?;
            #[derive(Deserialize)]
            #[serde(rename_all = "PascalCase")]
            struct Signed {
                access_token: String,
            }
            let signed: Signed = status
                .is_success()
                .then(|| serde_json::from_slice(&body).ok())
                .flatten()
                .ok_or_else(odd_answer)?;
            sqlx::query(
                "INSERT INTO media_links(operator_id,jellyfin_user_id,token) VALUES(?,?,?)",
            )
            .bind(&person.id)
            .bind(&user.id)
            .bind(&signed.access_token)
            .execute(&self.db)
            .await?;
            Ok(())
        }
        .await;
        if made.is_err() {
            // Nobody could use it, and its name would be in the way.
            let _ = self
                .jellyfin
                .act(Method::DELETE, &format!("/Users/{}", user.id), None)
                .await;
        }
        made
    }

    async fn record(&self, actor: &str, action: &str, target: &str) -> Reply<()> {
        let mut db = self.db.acquire().await?;
        jadro_database::audit(&mut db, actor, action, target).await?;
        Ok(())
    }

    /// A library by its name. Jellyfin needs a moment before a renamed one has an ID again.
    async fn named(&self, title: &str) -> Reply<Uuid> {
        for _ in 0..40 {
            let found = self.jellyfin.libraries().await?;
            if let Some(id) = found
                .iter()
                .find(|library| library.name == title)
                .and_then(Library::id)
            {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(Fault::new(
            504,
            "The media server is still working on the library. Look again in a minute",
        ))
    }
}

struct Person {
    id: String,
    username: String,
    watcher: Option<Uuid>,
    /// Linked by the host's administrator, not by Jadro.
    by_host: bool,
}
impl Person {
    fn is(&self, id: Uuid) -> bool {
        same(&self.id, id)
    }
}
fn same(text: &str, id: Uuid) -> bool {
    Uuid::parse_str(text).is_ok_and(|other| other == id)
}

fn taken(libraries: &[Library], title: &str, own: Option<Uuid>) -> Reply<()> {
    let twin = libraries.iter().any(|library| {
        (own.is_none() || library.id() != own)
            && library.name.to_lowercase() == title.to_lowercase()
    });
    if twin {
        return Err(Fault::conflict(format!(
            "There already is a library “{title}”"
        )));
    }
    Ok(())
}

// ---- Routes ----

async fn setup(State(state): State<Libraries>, headers: HeaderMap) -> Reply<Json<Value>> {
    state.identity.admin(&headers).await?;
    let (mut libraries, users, scan, people) = tokio::try_join!(
        state.jellyfin.libraries(),
        state.jellyfin.users(),
        state.jellyfin.scan(),
        state.people(),
    )?;
    // Jellyfin's own order changes with every rename.
    libraries.sort_by_key(|library| library.name.to_lowercase());
    let mut items = Vec::new();
    for library in &libraries {
        let id = library.id();
        // What the page counts: films, shows or albums, not every episode and song.
        let counted = match library.kind() {
            "movies" => "Movie",
            "shows" => "Series",
            "music" => "MusicAlbum",
            _ => "Movie,Series,MusicAlbum",
        };
        let count = match id {
            Some(id) => {
                let id = id.simple().to_string();
                let query = [
                    ("ParentId", id.as_str()),
                    ("Recursive", "true"),
                    ("IncludeItemTypes", counted),
                    ("Limit", "0"),
                ];
                let page: Option<Value> = state.jellyfin.read(&at("/Items", &query)).await.ok();
                page.and_then(|page| page["TotalRecordCount"].as_u64())
            }
            None => None,
        };
        let seen: Vec<&str> = people
            .iter()
            .filter(|person| {
                let user = person
                    .watcher
                    .and_then(|watcher| users.iter().find(|user| same(&user.id, watcher)));
                user.zip(id).is_some_and(|(user, id)| user.sees(id))
            })
            .map(|person| person.id.as_str())
            .collect();
        items.push(json!({
            "id":id.map(|id| id.simple().to_string()),
            "title":library.name,
            "kind":library.kind(),
            "folders":library.locations.iter()
                .map(|path| state.roots.name(path).unwrap_or_else(|| path.clone()))
                .collect::<Vec<_>>(),
            "count":count,
            "people":seen,
        }));
    }
    let people: Vec<_> = people
        .iter()
        .map(|person| json!({"id":person.id,"username":person.username}))
        .collect();
    Ok(Json(json!({"libraries":items,"people":people,"scan":scan})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Browse {
    /// The folder to look into; without it, the first ones there are.
    #[serde(rename = "in")]
    parent: Option<String>,
}

async fn folders(
    State(state): State<Libraries>,
    headers: HeaderMap,
    Query(browse): Query<Browse>,
) -> Reply<Json<Value>> {
    state.identity.admin(&headers).await?;
    let parent = browse.parent.filter(|name| !name.is_empty());
    let mut names: Vec<String> = match (&parent, state.roots.0.as_slice()) {
        (None, [_, _, ..]) => state
            .roots
            .0
            .iter()
            .map(|root| Roots::label(root).to_owned())
            .collect(),
        (None, roots) => {
            let root = roots.first().ok_or_else(Fault::missing)?;
            listed(&state, root).await?
        }
        (Some(name), _) => {
            let path = state.roots.path(name).ok_or_else(Fault::missing)?;
            listed(&state, &path).await?
        }
    };
    names.sort_by_key(|name| name.to_lowercase());
    names.truncate(500);
    Ok(Json(json!({"items":names})))
}
async fn listed(state: &Libraries, path: &str) -> Reply<Vec<String>> {
    let entries = state
        .jellyfin
        .folders(path)
        .await?
        .ok_or_else(|| Fault::new(404, "That folder doesn't exist"))?;
    Ok(entries
        .into_iter()
        .filter(|entry| entry.kind == "Directory" && !entry.name.starts_with('.'))
        .filter_map(|entry| state.roots.name(&entry.path))
        .collect())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Movies,
    Shows,
    Music,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    title: String,
    kind: Kind,
    folders: Vec<String>,
    #[serde(default)]
    people: BTreeSet<Uuid>,
}

async fn create(
    State(state): State<Libraries>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = state.identity.admin(&headers).await?;
    let title = checked_title(&input.title)?;
    let _one = state.change.lock().await;
    let others = state.jellyfin.libraries().await?;
    taken(&others, &title, None)?;
    let paths = state.checked_folders(&input.folders, &others, None).await?;
    let kind = match input.kind {
        Kind::Movies => "movies",
        Kind::Shows => "tvshows",
        Kind::Music => "music",
    };
    let folders: Vec<_> = paths.iter().map(|path| json!({"Path":path})).collect();
    let query = [
        ("name", title.as_str()),
        ("collectionType", kind),
        ("refreshLibrary", "false"),
    ];
    state
        .jellyfin
        .act(
            Method::POST,
            &at("/Library/VirtualFolders", &query),
            // Real-time monitoring finds new files without waiting for a scan.
            Some(json!({"LibraryOptions":{"EnableRealtimeMonitor":true,"PathInfos":folders}})),
        )
        .await?;
    let id = state.named(&title).await?;
    state
        .record(&actor, "media.library_created", &id.simple().to_string())
        .await?;
    state.set_people(id, &input.people).await?;
    state.start_scan().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":id.simple().to_string()})),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    title: Option<String>,
    folders: Option<Vec<String>>,
}

async fn change(
    State(state): State<Libraries>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<Change>,
) -> Reply<Json<Value>> {
    let actor = state.identity.admin(&headers).await?;
    let title = input.title.as_deref().map(checked_title).transpose()?;
    let _one = state.change.lock().await;
    let all = state.jellyfin.libraries().await?;
    let library = state.jellyfin.library(id).await?;
    if let Some(title) = &title {
        taken(&all, title, Some(id))?;
    }
    if let Some(names) = &input.folders {
        // One that was set up elsewhere may have folders Jadro can't name.
        if library
            .locations
            .iter()
            .any(|path| state.roots.name(path).is_none())
        {
            return Err(Fault::conflict(
                "This library has folders that were set up outside Jadro. Change them there",
            ));
        }
        let wanted = state.checked_folders(names, &all, Some(id)).await?;
        let paths = |path: &str| [("name", library.name.clone()), ("path", path.to_owned())];
        for path in wanted
            .iter()
            .filter(|path| !library.locations.contains(path))
        {
            let body = json!({"Name":library.name,"Path":path,"PathInfo":{"Path":path}});
            state
                .jellyfin
                .act(
                    Method::POST,
                    "/Library/VirtualFolders/Paths?refreshLibrary=false",
                    Some(body),
                )
                .await?;
        }
        for path in library
            .locations
            .iter()
            .filter(|path| !wanted.contains(path))
        {
            let [name, path] = paths(path);
            let query = [
                (name.0, name.1.as_str()),
                (path.0, path.1.as_str()),
                ("refreshLibrary", "false"),
            ];
            state
                .jellyfin
                .act(
                    Method::DELETE,
                    &at("/Library/VirtualFolders/Paths", &query),
                    None,
                )
                .await?;
        }
    }
    let mut now = id;
    if let Some(title) = title.filter(|title| *title != library.name) {
        now = state.rename(id, &library.name, &title).await?;
    }
    state
        .record(&actor, "media.library_changed", &now.simple().to_string())
        .await?;
    if input.folders.is_some() {
        state.start_scan().await?;
    }
    Ok(Json(json!({"id":now.simple().to_string()})))
}

impl Libraries {
    /// Jellyfin makes the ID from the name, so everybody's access has to move to the new one. It
    /// then reads the library in again: its titles are away until that is done, and come back
    /// with what people have watched.
    async fn rename(&self, id: Uuid, from: &str, to: &str) -> Reply<Uuid> {
        let seen: Vec<User> = self
            .jellyfin
            .users()
            .await?
            .into_iter()
            .filter(|user| !user.sees_all() && user.folders().contains(&id))
            .collect();
        let query = [("name", from), ("newName", to), ("refreshLibrary", "true")];
        self.jellyfin
            .act(
                Method::POST,
                &at("/Library/VirtualFolders/Name", &query),
                None,
            )
            .await?;
        let now = self.named(to).await?;
        for user in seen {
            let mut folders = user.folders();
            folders.remove(&id);
            folders.insert(now);
            self.limit(&user, &folders).await?;
        }
        Ok(now)
    }

    async fn start_scan(&self) -> Reply<()> {
        self.jellyfin
            .act(Method::POST, "/Library/Refresh", None)
            .await
    }
}

async fn remove(
    State(state): State<Libraries>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Reply<StatusCode> {
    let actor = state.identity.admin(&headers).await?;
    let _one = state.change.lock().await;
    let library = state.jellyfin.library(id).await?;
    // A later library with this name would get the same ID, and with it the old access.
    for user in state.jellyfin.users().await? {
        let mut folders = user.folders();
        if !user.sees_all() && folders.remove(&id) {
            state.limit(&user, &folders).await?;
        }
    }
    let query = [("name", library.name.as_str()), ("refreshLibrary", "true")];
    state
        .jellyfin
        .act(Method::DELETE, &at("/Library/VirtualFolders", &query), None)
        .await?;
    state
        .record(&actor, "media.library_removed", &id.simple().to_string())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct People {
    people: BTreeSet<Uuid>,
}

async fn share(
    State(state): State<Libraries>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<People>,
) -> Reply<StatusCode> {
    let actor = state.identity.admin(&headers).await?;
    let _one = state.change.lock().await;
    state.jellyfin.library(id).await?;
    let changed = state.set_people(id, &input.people).await;
    // Also when it stopped halfway: some of it may have happened.
    state
        .record(&actor, "media.library_shared", &id.simple().to_string())
        .await?;
    changed.map(|()| StatusCode::NO_CONTENT)
}

async fn scan(State(state): State<Libraries>, headers: HeaderMap) -> Reply<StatusCode> {
    let actor = state.identity.admin(&headers).await?;
    state.start_scan().await?;
    state
        .record(&actor, "media.scan_started", "libraries")
        .await?;
    Ok(StatusCode::ACCEPTED)
}

/// Whether libraries can be managed on this server.
pub fn configured() -> bool {
    std::env::var_os("JADRO_MEDIA_BINDINGS_FILE").is_some()
        && Jellyfin::configured().is_some_and(|jellyfin| jellyfin.admin_file.is_file())
}

/// Looks for new titles and waits until that is done, for a scheduled task.
pub async fn scan_and_wait() -> Reply<()> {
    let jellyfin = Jellyfin::configured()
        .ok_or_else(|| Fault::conflict("Media libraries aren't set up on this server"))?;
    wait_for_scan(&jellyfin, Duration::from_secs(5)).await
}
async fn wait_for_scan(jellyfin: &Jellyfin, pause: Duration) -> Reply<()> {
    let before = jellyfin.scan().await?;
    jellyfin.act(Method::POST, "/Library/Refresh", None).await?;
    // Two hours at most. It may also be over before it was seen running.
    for _ in 0..1440 {
        tokio::time::sleep(pause).await;
        let now = jellyfin.scan().await?;
        if !now.running && now.finished_at != before.finished_at {
            return match now.result.as_deref() {
                Some("Completed") => Ok(()),
                _ => Err(Fault::conflict("The media server couldn't finish the scan")),
            };
        }
    }
    Err(Fault::conflict("The scan didn't finish within two hours"))
}

fn router<S: Clone + Send + Sync + 'static>(state: Libraries) -> Router<S> {
    Router::new()
        .route("/v1/media/setup", get(setup))
        .route("/v1/media/folders", get(folders))
        .route("/v1/media/libraries", post(create))
        .route("/v1/media/libraries/{id}", patch(change).delete(remove))
        .route("/v1/media/libraries/{id}/people", put(share))
        .route("/v1/media/scan", post(scan))
        .with_state(state)
}

/// Mount library management only where the host gave Jadro access to do it.
pub fn routes<S: Clone + Send + Sync + 'static>(identity: Identity, db: SqlitePool) -> Router<S> {
    let (Some(jellyfin), Some(bindings)) = (
        Jellyfin::configured(),
        std::env::var_os("JADRO_MEDIA_BINDINGS_FILE"),
    ) else {
        return Router::new();
    };
    let list = std::env::var("JADRO_MEDIA_FOLDERS").unwrap_or_else(|_| "/media".into());
    router(Libraries {
        identity,
        db,
        jellyfin,
        bindings: bindings.into(),
        roots: Roots::new(&list),
        change: Arc::default(),
    })
}

/// The link Jadro made for an account, if any.
pub(super) async fn made_link(db: &SqlitePool, operator: &str) -> sqlx::Result<Option<Binding>> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT jellyfin_user_id,token FROM media_links WHERE operator_id=?")
            .bind(operator)
            .fetch_optional(db)
            .await?;
    Ok(row.map(|(jellyfin_user_id, token)| Binding {
        jellyfin_user_id,
        token,
    }))
}

#[cfg(test)]
#[path = "libraries_tests.rs"]
mod tests;
