use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, Response, StatusCode, header},
    routing::get,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use tokio::{io::AsyncReadExt, net::TcpStream, time::timeout};
use uuid::Uuid;

mod downloads;
mod libraries;
mod playback;
mod requests;

pub use requests::{is_approver as can_approve_requests, routes as request_routes};

pub use downloads::{configured as downloads_configured, routes as download_routes};

pub use libraries::{configured as libraries_configured, routes as library_routes, scan_and_wait};

const UPSTREAM: &str = "127.0.0.1:18096";
const AUTH_CLIENT: &str = r#"MediaBrowser Client="JadroServer", Device="Media Broker", DeviceId="jadro-media-broker", Version="1""#;
const UPSTREAM_LIMIT: usize = 2 * 1024 * 1024;
/// The most seasons or episodes a show or season lists at once.
const CHILDREN: u32 = 200;

#[derive(Clone)]
struct Media {
    identity: Identity,
    db: sqlx::SqlitePool,
    bindings: PathBuf,
    sessions: playback::Sessions,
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
    #[serde(default = "yes")]
    enable_all_folders: bool,
    #[serde(default)]
    enabled_folders: Vec<String>,
}

fn yes() -> bool {
    true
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
    provider(Method::GET, path, token, None).await
}

async fn provider<T: serde::de::DeserializeOwned>(
    method: Method,
    path: &str,
    token: &str,
    data: Option<Value>,
) -> Api<T> {
    let (_, bytes) = upstream(method, path, token, data, UPSTREAM_LIMIT).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_upstream())
}

async fn upstream(
    method: Method,
    path: &str,
    token: &str,
    data: Option<Value>,
    limit: usize,
) -> Api<(HeaderMap, Bytes)> {
    upstream_within(Duration::from_secs(5), method, path, token, data, limit).await
}

async fn upstream_within(
    patience: Duration,
    method: Method,
    path: &str,
    token: &str,
    data: Option<Value>,
    limit: usize,
) -> Api<(HeaderMap, Bytes)> {
    timeout(patience, async {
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
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("host", UPSTREAM)
                .header("connection", "close")
                .header(
                    "authorization",
                    format!(r#"{AUTH_CLIENT}, Token="{token}""#),
                )
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    data.map(|value| value.to_string()).unwrap_or_default(),
                )))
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
                StatusCode::NOT_FOUND => return Err(ApiError(StatusCode::NOT_FOUND)),
                _ => return Err(invalid_upstream()),
            }
            let (parts, body) = response.into_parts();
            let body = Limited::new(body, limit)
                .collect()
                .await
                .map_err(|_| invalid_upstream())?;
            Ok((parts.headers, body.to_bytes()))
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
        verified_binding(&self.bindings, &self.db, &id).await
    }
}

/// Report playback capability only for a valid, non-administrator Jellyfin binding.
pub async fn can_watch(db: &sqlx::SqlitePool, operator: &str) -> bool {
    let Some(bindings) = std::env::var_os("JADRO_MEDIA_BINDINGS_FILE") else {
        return false;
    };
    timeout(
        Duration::from_millis(750),
        verified_binding(&PathBuf::from(bindings), db, operator),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

/// A provider token goes into a header, so it may hold nothing else.
fn plain_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The links the host's administrator keeps.
async fn read_bindings(path: &std::path::Path) -> Api<BTreeMap<String, Binding>> {
    let file = tokio::fs::File::open(path)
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
    serde_json::from_slice(&contents).map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))
}

async fn verified_binding(path: &std::path::Path, db: &sqlx::SqlitePool, id: &str) -> Api<Binding> {
    let mut bindings = read_bindings(path).await?;
    let binding = match bindings.remove(id) {
        Some(binding) => binding,
        None => libraries::made_link(db, id)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))?,
    };
    let expected = Uuid::parse_str(&binding.jellyfin_user_id).map_err(|_| invalid_upstream())?;
    if bindings
        .values()
        .any(|other| Uuid::parse_str(&other.jellyfin_user_id).ok() == Some(expected))
    {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    if !plain_token(&binding.token) {
        return Err(invalid_upstream());
    }
    let user: User = fetch("/Users/Me", &binding.token).await?;
    if Uuid::parse_str(&user.id).ok() != Some(expected)
        || user.policy.is_administrator
        || user.policy.is_disabled
        // Somebody who may see no library at all doesn't watch here.
        || !user.policy.enable_all_folders && user.policy.enabled_folders.is_empty()
    {
        return Err(ApiError(StatusCode::FORBIDDEN));
    }
    Ok(binding)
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
    index_number: Option<u32>,
    parent_index_number: Option<u32>,
    series_id: Option<String>,
    series_name: Option<String>,
    run_time_ticks: Option<u64>,
    user_data: Option<PlaybackData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PlaybackData {
    #[serde(default)]
    playback_position_ticks: u64,
    #[serde(default)]
    played: bool,
    #[serde(default)]
    is_favorite: bool,
}

fn format_item(item: Item) -> Option<Value> {
    let kind = match item.kind.as_str() {
        "Movie" => "movie",
        "Series" => "series",
        "Season" => "season",
        "Episode" => "episode",
        "Audio" => "audio",
        _ => return None,
    };
    let id = Uuid::parse_str(&item.id).ok()?.simple().to_string();
    let series_id = item
        .series_id
        .as_deref()
        .and_then(|id| Uuid::parse_str(id).ok())
        .map(|id| id.simple().to_string());
    let (position, played, favorite) = item
        .user_data
        .map(|data| (data.playback_position_ticks, data.played, data.is_favorite))
        .unwrap_or_default();
    let progress = if played {
        Some(1.0)
    } else {
        item.run_time_ticks
            .filter(|duration| *duration > 0)
            .map(|duration| (position as f64 / duration as f64).min(1.0))
    };
    Some(
        json!({"id":id,"kind":kind,"title":item.name,"year":item.production_year,
        "overview":item.overview,"genres":item.genres,"number":item.index_number,
        "season_number":item.parent_index_number,"series_id":series_id,"series_name":item.series_name,"progress":progress,"played":played,"favorite":favorite,
        "availability":[{"provider":"jellyfin","quality":null}]}),
    )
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
        require_library(&binding, library).await?;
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
    Ok(format_page(page, offset))
}

fn format_page(page: ResultPage, offset: u32) -> Json<Value> {
    let count = page.items.len() as u32;
    let items: Vec<Value> = page.items.into_iter().filter_map(format_item).collect();
    let next = (count > 0 && offset + count < page.total_record_count).then_some(offset + count);
    Json(json!({"items":items,"next_offset":next}))
}

async fn views(binding: &Binding) -> Api<ResultPage> {
    fetch(
        &format!("/UserViews?UserId={}", binding.jellyfin_user_id),
        &binding.token,
    )
    .await
}

async fn require_library(binding: &Binding, library: Uuid) -> Api<()> {
    if !views(binding)
        .await?
        .items
        .iter()
        .any(|item| Uuid::parse_str(&item.id).ok() == Some(library))
    {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenreFilter {
    library: Option<Uuid>,
    kind: Option<String>,
    offset: Option<u32>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct GenrePage {
    items: Vec<Genre>,
    total_record_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Genre {
    name: String,
}

async fn genres(
    State(media): State<Media>,
    headers: HeaderMap,
    Query(filter): Query<GenreFilter>,
) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let limit = filter.limit.unwrap_or(30);
    let offset = filter.offset.unwrap_or_default();
    if !(1..=100).contains(&limit) || offset > 1_000_000 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut path = format!(
        "/Genres?UserId={}&SortBy=SortName&SortOrder=Ascending&StartIndex={offset}&Limit={limit}",
        binding.jellyfin_user_id,
    );
    if let Some(library) = filter.library {
        require_library(&binding, library).await?;
        path.push_str(&format!("&ParentId={}", library.simple()));
    }
    path.push_str(match filter.kind.as_deref() {
        None => "",
        Some("movie") => "&IncludeItemTypes=Movie",
        Some("series") => "&IncludeItemTypes=Series",
        _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
    });
    let page: GenrePage = fetch(&path, &binding.token).await?;
    let end = offset + page.items.len() as u32;
    let next = (end > offset && end < page.total_record_count).then_some(end);
    let items: Vec<_> = page.items.into_iter().map(|genre| genre.name).collect();
    Ok(Json(json!({"items":items,"next_offset":next})))
}

async fn home(State(media): State<Media>, headers: HeaderMap) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let user = &binding.jellyfin_user_id;
    let resume = format!(
        "/Items?UserId={user}&Limit=12&Recursive=true&MediaTypes=Video&Filters=IsResumable&SortBy=DatePlayed&SortOrder=Descending&Fields=Overview,Genres&EnableUserData=true"
    );
    let recent = format!(
        "/Items?UserId={user}&Limit=24&Recursive=true&IncludeItemTypes=Movie,Series,Episode&SortBy=DateCreated&SortOrder=Descending&Fields=Overview,Genres&EnableUserData=true"
    );
    let (resume, recent): (ResultPage, ResultPage) = tokio::try_join!(
        fetch(&resume, &binding.token),
        fetch(&recent, &binding.token)
    )?;
    let continue_watching: Vec<_> = resume.items.into_iter().filter_map(format_item).collect();
    let recently_added: Vec<_> = recent.items.into_iter().filter_map(format_item).collect();
    let featured: Vec<_> = recently_added
        .iter()
        .filter(|item| matches!(item["kind"].as_str(), Some("movie" | "series")))
        .take(6)
        .collect();
    Ok(Json(
        json!({"continue_watching":continue_watching,"recently_added":recently_added,"featured":featured}),
    ))
}

async fn detail(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    let user = &binding.jellyfin_user_id;
    let mut item =
        format_item(visible_item(&binding, id).await?).ok_or(ApiError(StatusCode::NOT_FOUND))?;
    // Seasons and episodes are asked for apart, so a long show doesn't lose its seasons.
    let children = |kind: &str| {
        format!(
            "/Items?UserId={user}&ParentId={}&Recursive=true&IncludeItemTypes={kind}&SortBy=ParentIndexNumber,IndexNumber,SortName&SortOrder=Ascending&Limit={CHILDREN}&Fields=Overview,Genres&EnableUserData=true",
            id.simple()
        )
    };
    let kind = item["kind"].as_str().unwrap_or_default().to_owned();
    if matches!(kind.as_str(), "series" | "season") {
        let episodes: ResultPage = fetch(&children("Episode"), &binding.token).await?;
        item["children_truncated"] =
            json!(episodes.total_record_count as usize > episodes.items.len());
        let formatted = |page: ResultPage| -> Vec<Value> {
            page.items.into_iter().filter_map(format_item).collect()
        };
        item["episodes"] = json!(formatted(episodes));
        if kind == "series" {
            let seasons: ResultPage = fetch(&children("Season"), &binding.token).await?;
            item["seasons"] = json!(formatted(seasons));
        }
    }
    Ok(Json(item))
}

async fn visible_item(binding: &Binding, id: Uuid) -> Api<Item> {
    let path = format!("/Items/{}?UserId={}", id.simple(), binding.jellyfin_user_id);
    let result: Item = fetch(&path, &binding.token).await?;
    if Uuid::parse_str(&result.id).ok() != Some(id) {
        return Err(invalid_upstream());
    }
    if !matches!(
        result.kind.as_str(),
        "Movie" | "Series" | "Season" | "Episode" | "Audio"
    ) {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    Ok(result)
}

async fn artwork(
    State(media): State<Media>,
    headers: HeaderMap,
    Path((id, kind)): Path<(String, String)>,
) -> Api<Response<Body>> {
    let binding = media.grant(&headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    let (image_type, width, height) = match kind.as_str() {
        "poster" => ("Primary", 480, 720),
        "backdrop" => ("Backdrop", 1280, 720),
        _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
    };
    visible_item(&binding, id).await?;
    let path = format!(
        "/Items/{}/Images/{image_type}/0?maxWidth={width}&maxHeight={height}&format=Jpg",
        id.simple()
    );
    let (upstream_headers, bytes) =
        upstream(Method::GET, &path, &binding.token, None, UPSTREAM_LIMIT).await?;
    if upstream_headers
        .get(header::CONTENT_TYPE)
        .is_none_or(|value| value != "image/jpeg")
        || !bytes.starts_with(&[0xff, 0xd8, 0xff])
    {
        return Err(invalid_upstream());
    }
    Response::builder()
        .header(header::CONTENT_TYPE, "image/jpeg")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(bytes))
        .map_err(|_| invalid_upstream())
}

async fn update_user_data(binding: &Binding, id: Uuid, data: Value) -> Api<StatusCode> {
    let path = format!(
        "/UserItems/{}/UserData?UserId={}",
        id.simple(),
        binding.jellyfin_user_id
    );
    let _: PlaybackData = provider(Method::POST, &path, &binding.token, Some(data)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    position_ms: Option<u64>,
    watched: Option<bool>,
}

async fn save_progress(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Progress>,
) -> Api<StatusCode> {
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    let binding = media.grant(&headers).await?;
    let item = visible_item(&binding, id).await?;
    if !matches!(item.kind.as_str(), "Movie" | "Episode" | "Audio")
        || (input.position_ms.is_none() && input.watched.is_none())
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut data = serde_json::Map::new();
    if let Some(position) = input.position_ms {
        let ticks = position
            .checked_mul(10_000)
            .ok_or(ApiError(StatusCode::BAD_REQUEST))?;
        if ticks > 0 && item.run_time_ticks.is_none_or(|duration| ticks > duration) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        data.insert("PlaybackPositionTicks".into(), json!(ticks));
    }
    if let Some(watched) = input.watched {
        data.insert("Played".into(), json!(watched));
    }
    update_user_data(&binding, id, data.into()).await
}

async fn favorite(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
    method: Method,
) -> Api<StatusCode> {
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    let binding = media.grant(&headers).await?;
    visible_item(&binding, id).await?;
    update_user_data(&binding, id, json!({"IsFavorite":method==Method::PUT})).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
}

async fn favorite_items(
    State(media): State<Media>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    user_items(
        &media,
        &headers,
        page,
        "IsFavorite",
        "SortName",
        "Ascending",
    )
    .await
}

async fn watched_items(
    State(media): State<Media>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    user_items(
        &media,
        &headers,
        page,
        "IsPlayed",
        "DatePlayed",
        "Descending",
    )
    .await
}

async fn user_items(
    media: &Media,
    headers: &HeaderMap,
    page: Page,
    filter: &str,
    sort: &str,
    order: &str,
) -> Api<Json<Value>> {
    let binding = media.grant(headers).await?;
    let offset = page.offset.unwrap_or_default();
    let limit = page.limit.unwrap_or(30);
    if !(1..=100).contains(&limit) || offset > 1_000_000 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let path = format!(
        "/Items?UserId={}&Limit={limit}&StartIndex={offset}&Recursive=true&IncludeItemTypes=Movie,Series,Season,Episode,Audio&Filters={filter}&SortBy={sort}&SortOrder={order}&Fields=Overview,Genres&EnableUserData=true",
        binding.jellyfin_user_id
    );
    let page: ResultPage = fetch(&path, &binding.token).await?;
    Ok(format_page(page, offset))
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
pub fn routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    db: sqlx::SqlitePool,
) -> Router<S> {
    let Some(bindings) = std::env::var_os("JADRO_MEDIA_BINDINGS_FILE") else {
        return Router::new();
    };
    Router::new()
        .merge(playback::routes())
        .route("/v1/media/items", get(catalog))
        .route("/v1/media/home", get(home))
        .route("/v1/media/items/{id}", get(detail))
        .route("/v1/media/items/{id}/artwork/{kind}", get(artwork))
        .route(
            "/v1/media/items/{id}/progress",
            axum::routing::put(save_progress),
        )
        .route(
            "/v1/media/list/{id}",
            axum::routing::put(favorite).delete(favorite),
        )
        .route("/v1/media/list", get(favorite_items))
        .route("/v1/media/history", get(watched_items))
        .route("/v1/media/libraries", get(libraries))
        .route("/v1/media/genres", get(genres))
        .with_state(Media {
            identity,
            db,
            bindings: PathBuf::from(bindings),
            sessions: playback::Sessions::default(),
        })
}
