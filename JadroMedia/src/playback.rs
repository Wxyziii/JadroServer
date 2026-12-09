use super::*;
use axum::{
    body::Body,
    http::{Response, header},
    routing::post,
};
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, mpsc};

const LIFETIME: Duration = Duration::from_secs(900);

#[derive(Clone, Default)]
pub(super) struct Sessions(Arc<Mutex<BTreeMap<Uuid, Session>>>);

#[derive(Clone)]
struct Session {
    actor: String,
    item: Uuid,
    expires: Instant,
}

impl Sessions {
    async fn lookup(&self, id: Uuid, actor: &str) -> Api<Session> {
        self.0
            .lock()
            .await
            .get(&id)
            .filter(|session| session.actor == actor && session.expires > Instant::now())
            .cloned()
            .ok_or(ApiError(StatusCode::NOT_FOUND))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    item_id: String,
}

async fn actor(media: &Media, headers: &HeaderMap) -> Api<String> {
    media
        .identity
        .session(&Identity::header_hash(headers)?)
        .await?
        .map(|(id, _)| id)
        .ok_or(ApiError(StatusCode::FORBIDDEN))
}

async fn start(
    State(media): State<Media>,
    headers: HeaderMap,
    Json(input): Json<Start>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = actor(&media, &headers).await?;
    let binding = media.grant(&headers).await?;
    let item = Uuid::parse_str(&input.item_id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    if !matches!(
        visible_item(&binding, item).await?.kind.as_str(),
        "Movie" | "Episode"
    ) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut sessions = media.sessions.0.lock().await;
    sessions.retain(|_, session| session.expires > Instant::now());
    if sessions.len() >= 128
        || sessions
            .values()
            .filter(|session| session.actor == actor)
            .count()
            >= 4
    {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS));
    }
    let id = Uuid::new_v4();
    sessions.insert(
        id,
        Session {
            actor,
            item,
            expires: Instant::now() + LIFETIME,
        },
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id":id.to_string(), "url":format!("/v1/media/playback/{id}/stream"),
            "mode":"direct", "expires_in_seconds":LIFETIME.as_secs()
        })),
    ))
}

async fn cancel(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<StatusCode> {
    let actor = actor(&media, &headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::NOT_FOUND))?;
    let mut sessions = media.sessions.0.lock().await;
    if !sessions
        .get(&id)
        .is_some_and(|session| session.actor == actor && session.expires > Instant::now())
    {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    sessions.remove(&id);
    Ok(StatusCode::NO_CONTENT)
}

async fn stream(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
    method: Method,
) -> Api<Response<Body>> {
    let actor = actor(&media, &headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::NOT_FOUND))?;
    let session = media.sessions.lookup(id, &actor).await?;
    let binding = media.grant(&headers).await?;
    visible_item(&binding, session.item).await?;
    if headers.get_all(header::RANGE).iter().count() > 1 {
        return Err(ApiError(StatusCode::RANGE_NOT_SATISFIABLE));
    }
    let range = headers
        .get(header::RANGE)
        .map(|value| {
            let text = value
                .to_str()
                .map_err(|_| ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?;
            let (first, last) = text
                .strip_prefix("bytes=")
                .and_then(|value| value.split_once('-'))
                .ok_or(ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?;
            if (first.is_empty() && last.is_empty())
                || first.len() > 20
                || last.len() > 20
                || !first
                    .bytes()
                    .chain(last.bytes())
                    .all(|byte| byte.is_ascii_digit())
            {
                return Err(ApiError(StatusCode::RANGE_NOT_SATISFIABLE));
            }
            Ok(value.clone())
        })
        .transpose()?;

    let (response, driver) = timeout(Duration::from_secs(10), async {
        let socket = TcpStream::connect(UPSTREAM)
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| invalid_upstream())?;
        let driver = ConnectionDriver(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut request = Request::builder()
            .method(method)
            .uri(format!(
                "/Videos/{}/stream?Static=true",
                session.item.simple()
            ))
            .header("host", UPSTREAM)
            .header("connection", "close")
            .header(
                "authorization",
                format!(r#"{AUTH_CLIENT}, Token="{}""#, binding.token),
            );
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        let request = request
            .body(Full::new(Bytes::new()))
            .map_err(|_| invalid_upstream())?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| invalid_upstream())?;
        Ok::<_, ApiError>((response, driver))
    })
    .await
    .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT))??;
    let (parts, mut incoming) = response.into_parts();
    if !matches!(
        parts.status,
        StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE
    ) {
        return Err(invalid_upstream());
    }
    let mut output = Response::builder()
        .status(parts.status)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header("x-content-type-options", "nosniff")
        .header(
            header::CONTENT_TYPE,
            parts
                .headers
                .get(header::CONTENT_TYPE)
                .filter(|value| value.as_bytes().starts_with(b"video/"))
                .cloned()
                .unwrap_or(hyper::header::HeaderValue::from_static(
                    "application/octet-stream",
                )),
        );
    for key in [
        header::ACCEPT_RANGES,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
    ] {
        if let Some(value) = parts.headers.get(&key) {
            output = output.header(key, value);
        }
    }
    if parts.status == StatusCode::RANGE_NOT_SATISFIABLE {
        if let Some(headers) = output.headers_mut() {
            headers.remove(header::CONTENT_LENGTH);
        }
        return output.body(Body::empty()).map_err(|_| invalid_upstream());
    }
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let _driver = driver;
        let mut check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                biased;
                _ = tx.closed() => break,
                _ = check.tick() => {
                    let active = media.sessions.lookup(id, &actor).await.is_ok()
                        && if let Ok(current) = media.grant(&headers).await {
                            current.token == binding.token
                                && current.jellyfin_user_id == binding.jellyfin_user_id
                                && visible_item(&current, session.item).await.is_ok()
                        } else { false };
                    if !active {
                        let _ = tx.send(Err(std::io::Error::other("playback authorization ended"))).await;
                        break;
                    }
                }
                frame = incoming.frame() => match frame {
                    Some(Ok(frame)) => {
                        if let Ok(bytes) = frame.into_data() && tx.send(Ok(bytes)).await.is_err() { break; }
                    }
                    Some(Err(_)) => {
                        let _ = tx.send(Err(std::io::Error::other("upstream playback ended"))).await;
                        break;
                    }
                    None => break,
                }
            }
        }
    });
    output
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ))
        .map_err(|_| invalid_upstream())
}

pub(super) fn routes() -> Router<Media> {
    Router::new()
        .route("/v1/media/playback", post(start))
        .route("/v1/media/playback/{id}", axum::routing::delete(cancel))
        .route("/v1/media/playback/{id}/stream", get(stream))
}
