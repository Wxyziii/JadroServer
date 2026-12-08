use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio::{io::AsyncReadExt, net::TcpStream, time::timeout};
use uuid::Uuid;

const UPSTREAM: &str = "127.0.0.1:18096";
const AUTH_CLIENT: &str = r#"MediaBrowser Client="JadroServer", Device="Media Broker", DeviceId="jadro-media-broker", Version="1""#;
const UPSTREAM_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone)]
struct Media {
    identity: Identity,
    bindings: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    jellyfin_user_id: String,
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    id: String,
    policy: Policy,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    is_administrator: bool,
    is_disabled: bool,
}

fn invalid_upstream() -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY)
}

struct ConnectionDriver(tokio::task::JoinHandle<()>);

impl Drop for ConnectionDriver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn fetch<T: serde::de::DeserializeOwned>(path: &str, token: &str) -> Api<T> {
    timeout(Duration::from_secs(5), async {
        let stream = TcpStream::connect(UPSTREAM)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| invalid_upstream())?;
        // Dropping the request future also closes an uncompleted connection.
        let _driver = ConnectionDriver(tokio::spawn(async move {
            let _ = connection.await;
        }));
        async {
            let request = Request::get(path)
                .header("host", UPSTREAM)
                .header("connection", "close")
                .header(
                    "authorization",
                    format!(r#"{AUTH_CLIENT}, Token="{token}""#),
                )
                .body(Empty::<Bytes>::new())
                .map_err(|_| invalid_upstream())?;
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| invalid_upstream())?;
            match response.status() {
                StatusCode::OK => {}
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(ApiError(StatusCode::FORBIDDEN));
                }
                _ => return Err(invalid_upstream()),
            }
            let body = Limited::new(response.into_body(), UPSTREAM_LIMIT)
                .collect()
                .await
                .map_err(|_| invalid_upstream())?;
            serde_json::from_slice(&body.to_bytes()).map_err(|_| invalid_upstream())
        }
        .await
    })
    .await
    .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT))?
}

impl Media {
    async fn grant(&self, headers: &HeaderMap) -> Api<Binding> {
        let hash = Identity::header_hash(headers)?;
        let (id, _) = self
            .identity
            .session(&hash)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        let file = tokio::fs::File::open(&self.bindings)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let mut contents = Vec::new();
        file.take(131_073)
            .read_to_end(&mut contents)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        if contents.len() > 131_072 {
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
        }
        let mut bindings: BTreeMap<String, Binding> = serde_json::from_slice(&contents)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let binding = bindings
            .remove(&id)
            .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        let expected =
            Uuid::parse_str(&binding.jellyfin_user_id).map_err(|_| invalid_upstream())?;
        if binding.token.is_empty()
            || binding.token.len() > 256
            || !binding
                .token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid_upstream());
        }
        let user: User = fetch("/Users/Me", &binding.token).await?;
        if Uuid::parse_str(&user.id).ok() != Some(expected)
            || user.policy.is_administrator
            || user.policy.is_disabled
        {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
        Ok(binding)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    id: String,
    name: String,
    #[serde(rename = "Type")]
    kind: String,
    production_year: Option<u32>,
    overview: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    collection_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ResultPage {
    items: Vec<Item>,
    #[serde(default)]
    total_record_count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    kind: Option<String>,
    library: Option<String>,
    q: Option<String>,
    genre: Option<String>,
    sort: Option<String>,
    offset: Option<u32>,
    limit: Option<u32>,
}

async fn catalog(
    State(media): State<Media>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let kind = match filter.kind.as_deref() {
        None => "Movie,Series,Season,Episode,Audio",
        Some("movie") => "Movie",
        Some("series") => "Series",
        Some("season") => "Season",
        Some("episode") => "Episode",
        Some("audio") => "Audio",
        _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
    };
    let (sort, order) = match filter.sort.as_deref() {
        None | Some("title") => ("SortName", "Ascending"),
        Some("recent") => ("DateCreated", "Descending"),
        _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
    };
    let limit = filter.limit.unwrap_or(30);
    let offset = filter.offset.unwrap_or_default();
    if !(1..=100).contains(&limit) || offset > 1_000_000 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let library = filter
        .library
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    if let Some(library) = library {
        let visible = views(&binding).await?;
        if !visible
            .items
            .iter()
            .any(|item| Uuid::parse_str(&item.id).ok() == Some(library))
        {
            return Err(ApiError(StatusCode::NOT_FOUND));
        }
    }
    let query = {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.extend_pairs([
            ("UserId", binding.jellyfin_user_id.as_str()),
            ("Recursive", "true"),
            ("IncludeItemTypes", kind),
            ("Fields", "Overview,Genres"),
            ("SortBy", sort),
            ("SortOrder", order),
        ]);
        query
            .append_pair("Limit", &limit.to_string())
            .append_pair("StartIndex", &offset.to_string());
        if let Some(library) = library {
            query.append_pair("ParentId", &library.simple().to_string());
        }
        for (key, value) in [("SearchTerm", filter.q), ("Genres", filter.genre)] {
            if let Some(value) = value {
                if value.len() > 160 || value.chars().any(char::is_control) {
                    return Err(ApiError(StatusCode::BAD_REQUEST));
                }
                query.append_pair(key, &value);
            }
        }
        query.finish()
    };
    let page: ResultPage = fetch(&format!("/Items?{query}"), &binding.token).await?;
    let count = page.items.len() as u32;
    let items: Vec<Value> = page
        .items
        .into_iter()
        .filter_map(|item| {
            let kind = match item.kind.as_str() {
                "Movie" => "movie",
                "Series" => "series",
                "Season" => "season",
                "Episode" => "episode",
                "Audio" => "audio",
                _ => return None,
            };
            let id = Uuid::parse_str(&item.id).ok()?.simple().to_string();
            Some(
                json!({"id":id,"kind":kind,"title":item.name,"year":item.production_year,
            "overview":item.overview,"genres":item.genres,
            "availability":[{"provider":"jellyfin","quality":null}]}),
            )
        })
        .collect();
    let next = (count > 0 && offset + count < page.total_record_count).then_some(offset + count);
    Ok(Json(json!({"items":items,"next_offset":next})))
}

async fn views(binding: &Binding) -> Api<ResultPage> {
    fetch(
        &format!("/UserViews?UserId={}", binding.jellyfin_user_id),
        &binding.token,
    )
    .await
}

async fn libraries(State(media): State<Media>, headers: HeaderMap) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let page = views(&binding).await?;
    let items: Vec<Value> = page
        .items
        .into_iter()
        .filter_map(|item| {
            let id = Uuid::parse_str(&item.id).ok()?.simple().to_string();
            Some(json!({"id":id,"title":item.name,"kind":item.collection_type}))
        })
        .collect();
    Ok(Json(json!({"items":items})))
}

/// Mount scoped Jellyfin reads only when the operator binding file is configured.
pub fn routes<S: Clone + Send + Sync + 'static>(identity: Identity) -> Router<S> {
    let Some(bindings) = std::env::var_os("JADRO_MEDIA_BINDINGS_FILE") else {
        return Router::new();
    };
    Router::new()
        .route("/v1/media/items", get(catalog))
        .route("/v1/media/libraries", get(libraries))
        .with_state(Media {
            identity,
            bindings: PathBuf::from(bindings),
        })
}
