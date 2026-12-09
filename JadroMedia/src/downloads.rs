use super::*;

const ADDRESS: &str = "127.0.0.1:18080";
const AUTHORITY: &str = "127.0.0.1:8080";
const ORIGIN: &str = "http://127.0.0.1:8080";
const CATEGORY: &str = "jadro-authorized";

#[derive(Clone)]
struct Downloads {
    identity: Identity,
    db: sqlx::SqlitePool,
    credentials: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Deserialize, serde::Serialize)]
struct Download {
    hash: String,
    name: String,
    state: String,
    total_size: u64,
    downloaded: u64,
    dlspeed: u64,
    progress: f64,
    #[serde(skip_serializing)]
    category: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    offset: Option<u32>,
    limit: Option<u32>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Pause,
    Resume,
    Retry,
    Cancel,
}

impl Action {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Pause => "stop",
            Self::Resume => "start",
            Self::Retry => "recheck",
            Self::Cancel => "delete",
        }
    }
}

fn is_hash(hash: &str) -> bool {
    matches!(hash.len(), 40 | 64)
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

async fn exchange(
    method: Method,
    path: &str,
    cookie: Option<&hyper::header::HeaderValue>,
    form: Option<String>,
) -> Api<(StatusCode, HeaderMap, Bytes)> {
    timeout(Duration::from_secs(6), async {
        let socket = TcpStream::connect(ADDRESS)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| invalid_upstream())?;
        let _driver = ConnectionDriver(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, AUTHORITY)
            .header(header::CONNECTION, "close")
            .header(header::REFERER, ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        if form.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        let request = request
            .body(Full::new(Bytes::from(form.unwrap_or_default())))
            .map_err(|_| invalid_upstream())?;
        let (parts, body) = sender
            .send_request(request)
            .await
            .map_err(|_| invalid_upstream())?
            .into_parts();
        let body = Limited::new(body, UPSTREAM_LIMIT)
            .collect()
            .await
            .map_err(|_| invalid_upstream())?
            .to_bytes();
        Ok((parts.status, parts.headers, body))
    })
    .await
    .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT))?
}

impl Downloads {
    async fn actor(&self, headers: &HeaderMap) -> Api<String> {
        self.identity
            .session(&Identity::header_hash(headers)?)
            .await?
            .filter(|(_, role)| role == "admin")
            .map(|(actor, _)| actor)
            .ok_or(ApiError(StatusCode::FORBIDDEN))
    }

    async fn session(&self) -> Api<hyper::header::HeaderValue> {
        let file = tokio::fs::File::open(&self.credentials)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        if bytes.len() > 4096 {
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
        }
        let credentials: Credentials = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let data = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("username", &credentials.username)
            .append_pair("password", &credentials.password)
            .finish();
        let (status, headers, _) =
            exchange(Method::POST, "/api/v2/auth/login", None, Some(data)).await?;
        if !status.is_success() {
            return Err(invalid_upstream());
        }
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .find_map(|value| {
                let pair = value.to_str().ok()?.split(';').next()?.trim();
                let (name, token) = pair.split_once('=')?;
                if !matches!(name, "SID" | "QBT_SID_8080" | "QBT_SID_18080")
                    || token.is_empty()
                    || token.len() > 256
                    || !token
                        .bytes()
                        .all(|b| matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
                {
                    return None;
                }
                HeaderValue::from_str(pair).ok()
            })
            .ok_or_else(invalid_upstream)
    }
}

use hyper::header::HeaderValue;

async fn queue(cookie: &HeaderValue, filter: &str) -> Api<Vec<Download>> {
    let path = format!("/api/v2/torrents/info?category={CATEGORY}&{filter}");
    let (status, _, bytes) = exchange(Method::GET, &path, Some(cookie), None).await?;
    if !status.is_success() {
        return Err(invalid_upstream());
    }
    let mut result: Vec<Download> =
        serde_json::from_slice(&bytes).map_err(|_| invalid_upstream())?;
    result.retain(|download| download.category == CATEGORY && is_hash(&download.hash));
    Ok(result)
}

async fn list(
    State(state): State<Downloads>,
    Query(page): Query<Page>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    state.actor(&headers).await?;
    let limit = page.limit.unwrap_or(30);
    let offset = page.offset.unwrap_or_default();
    if !(1..=100).contains(&limit) || offset > 1_000_000 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let cookie = state.session().await?;
    let filter = format!(
        "sort=added_on&reverse=true&limit={}&offset={offset}",
        limit + 1
    );
    let result = queue(&cookie, &filter).await;
    let _ = exchange(
        Method::POST,
        "/api/v2/auth/logout",
        Some(&cookie),
        Some(String::new()),
    )
    .await;
    let mut items = result?;
    let next = (items.len() > limit as usize).then_some(offset + limit);
    items.truncate(limit as usize);
    Ok(Json(json!({"items": items, "next_offset": next})))
}

async fn update(
    State(state): State<Downloads>,
    Path((hash, action)): Path<(String, Action)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = state.actor(&headers).await?;
    if !is_hash(&hash) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let cookie = state.session().await?;
    let result = async {
        let items = queue(&cookie, &format!("hashes={hash}")).await?;
        if !items.iter().any(|download| download.hash == hash) {
            return Err(ApiError(StatusCode::NOT_FOUND));
        }
        let mut db = state.db.acquire().await?;
        let action_name = format!("media.download_{}_requested", action.endpoint());
        jadro_database::audit(&mut db, &actor, &action_name, &hash).await?;
        drop(db);
        let (status, _, _) = exchange(
            Method::POST,
            &format!("/api/v2/torrents/{}", action.endpoint()),
            Some(&cookie),
            Some(format!("hashes={hash}&deleteFiles=false")),
        )
        .await?;
        if !status.is_success() {
            return Err(invalid_upstream());
        }
        let mut db = state.db.acquire().await?;
        let action_name = format!("media.download_{}_accepted", action.endpoint());
        jadro_database::audit(&mut db, &actor, &action_name, &hash).await?;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    let _ = exchange(
        Method::POST,
        "/api/v2/auth/logout",
        Some(&cookie),
        Some(String::new()),
    )
    .await;
    result
}

/// Report whether a host-managed download provider has been configured.
pub fn configured() -> bool {
    std::env::var_os("JADRO_QBITTORRENT_CREDENTIALS_FILE").is_some()
}

/// Mount typed administrative downloads only when broker credentials are provisioned.
pub fn routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    db: sqlx::SqlitePool,
) -> Router<S> {
    let Some(credentials) = std::env::var_os("JADRO_QBITTORRENT_CREDENTIALS_FILE") else {
        return Router::new();
    };
    Router::new()
        .route("/v1/media/downloads", get(list))
        .route(
            "/v1/media/downloads/{hash}/{action}",
            axum::routing::post(update),
        )
        .with_state(Downloads {
            identity,
            db,
            credentials: credentials.into(),
        })
}
