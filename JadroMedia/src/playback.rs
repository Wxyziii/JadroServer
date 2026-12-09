use super::*;
use axum::{
    body::Body,
    http::{Response, header},
    routing::post,
};
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, mpsc};

static CONVERTED_STREAMS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
const LIFETIME: Duration = Duration::from_secs(900);

#[derive(Clone, Default)]
pub(super) struct Sessions(Arc<Mutex<BTreeMap<Uuid, Session>>>);

#[derive(Clone)]
struct Session {
    actor: String,
    item: Uuid,
    expires: Instant,
    upstream_path: String,
    mode: Mode,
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

#[derive(Clone, Copy, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Direct,
    Remux,
    Transcode,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PlaybackInfo {
    media_sources: Vec<Source>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Source {
    id: String,
    supports_direct_play: bool,
    supports_direct_stream: bool,
    supports_transcoding: bool,
    #[serde(default)]
    media_streams: Vec<Track>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Track {
    index: u32,
    #[serde(rename = "Type")]
    kind: String,
    codec: Option<String>,
    language: Option<String>,
    display_title: Option<String>,
    is_default: Option<bool>,
    width: Option<u32>,
    height: Option<u32>,
}

async fn source(binding: &Binding, item: Uuid) -> Api<Source> {
    let route = format!(
        "/Items/{}/PlaybackInfo?UserId={}",
        item.simple(),
        binding.jellyfin_user_id
    );
    let info: PlaybackInfo = fetch(&route, &binding.token).await?;
    info.media_sources
        .into_iter()
        .next()
        .ok_or(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))
}

async fn options(
    State(media): State<Media>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Value>> {
    let binding = media.grant(&headers).await?;
    let item = Uuid::parse_str(&id).map_err(|_| ApiError(StatusCode::BAD_REQUEST))?;
    if !matches!(
        visible_item(&binding, item).await?.kind.as_str(),
        "Movie" | "Episode"
    ) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let source = source(&binding, item).await?;
    let tracks: Vec<_> = source.media_streams.into_iter().filter_map(|track| {
        let kind = match track.kind.as_str() {
            "Video" => "video", "Audio" => "audio", "Subtitle" => "subtitle", _ => return None,
        };
        Some(json!({"index":track.index,"kind":kind,"codec":track.codec,
            "language":track.language,"title":track.display_title,"default":track.is_default.unwrap_or(false)}))
    }).collect();
    let modes: Vec<_> = [
        (Mode::Direct, source.supports_direct_play),
        (Mode::Remux, source.supports_direct_stream),
        (Mode::Transcode, source.supports_transcoding),
    ]
    .into_iter()
    .filter_map(|(mode, supported)| supported.then_some(mode))
    .collect();
    Ok(Json(json!({"modes":modes,"tracks":tracks,
        "quality_heights":if source.supports_transcoding {vec![240,480,720,1080]} else {vec![]}})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    item_id: String,
    #[serde(default)]
    mode: Mode,
    max_height: Option<u32>,
    start_ms: Option<u64>,
    audio_index: Option<u32>,
    subtitle_index: Option<u32>,
}

async fn upstream_path(
    binding: &Binding,
    id: Uuid,
    session_id: Uuid,
    input: Start,
    item: &Item,
) -> Api<String> {
    if input.mode == Mode::Direct {
        if input.max_height.is_some()
            || input.start_ms.is_some()
            || input.audio_index.is_some()
            || input.subtitle_index.is_some()
        {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        return Ok(format!("/Videos/{}/stream?Static=true", id.simple()));
    }
    let source = source(binding, id).await?;
    let source_id =
        Uuid::parse_str(&source.id).map_err(|_| ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
    if input.mode == Mode::Remux && !source.supports_direct_stream
        || input.mode == Mode::Transcode && !source.supports_transcoding
    {
        return Err(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE));
    }
    let audio = input.audio_index;
    let subtitle = input.subtitle_index;
    for (kind, selected) in [("Audio", audio), ("Subtitle", subtitle)] {
        if let Some(index) = selected
            && !source
                .media_streams
                .iter()
                .any(|track| track.index == index && track.kind == kind)
        {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
    }
    let ticks = input
        .start_ms
        .unwrap_or_default()
        .checked_mul(10_000)
        .ok_or(ApiError(StatusCode::BAD_REQUEST))?;
    if ticks > 0 && item.run_time_ticks.is_none_or(|duration| ticks >= duration) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    params.append_pair("MediaSourceId", &source_id.simple().to_string());
    // Jellyfin uses PlaySessionId in its output cache key. Keep variants and accounts isolated.
    params.append_pair("PlaySessionId", &session_id.simple().to_string());
    if let Some(index) = audio {
        params.append_pair("AudioStreamIndex", &index.to_string());
    }
    if ticks > 0 {
        params.append_pair("StartTimeTicks", &ticks.to_string());
    }
    let extension = if input.mode == Mode::Transcode {
        let height = input.max_height.unwrap_or(720);
        let rate = match height {
            240 => "500000",
            480 => "1800000",
            720 => "3500000",
            1080 => "6000000",
            _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
        };
        let video = source
            .media_streams
            .iter()
            .find(|track| track.kind == "Video")
            .ok_or(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
        let (width, source_height) = video
            .width
            .zip(video.height)
            .filter(|(width, height)| *width >= 2 && *height >= 2)
            .ok_or(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
        let max_width = (u64::from(width) * u64::from(height.min(source_height))
            / u64::from(source_height))
        .max(2);
        params.extend_pairs([
            ("VideoCodec", "h264"),
            ("AudioCodec", "aac"),
            ("EnableAutoStreamCopy", "false"),
            ("AllowVideoStreamCopy", "false"),
            ("AllowAudioStreamCopy", "false"),
            ("MaxHeight", &height.to_string()),
            ("MaxWidth", &max_width.to_string()),
            ("VideoBitRate", rate),
            ("AudioBitRate", "128000"),
        ]);
        if let Some(index) = subtitle {
            params
                .append_pair("SubtitleStreamIndex", &index.to_string())
                .append_pair("SubtitleMethod", "Encode");
        }
        "mp4"
    } else {
        if input.max_height.is_some() || subtitle.is_some() {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        params.extend_pairs([("VideoCodec", "copy"), ("AudioCodec", "copy")]);
        "mkv"
    };
    Ok(format!(
        "/Videos/{}/stream.{extension}?{}",
        id.simple(),
        params.finish()
    ))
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
    let visible = visible_item(&binding, item).await?;
    if !matches!(visible.kind.as_str(), "Movie" | "Episode") {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mode = input.mode;
    let id = Uuid::new_v4();
    let upstream_path = upstream_path(&binding, item, id, input, &visible).await?;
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
    sessions.insert(
        id,
        Session {
            actor,
            item,
            expires: Instant::now() + LIFETIME,
            upstream_path,
            mode,
        },
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id":id.to_string(), "url":format!("/v1/media/playback/{id}/stream"),
            "mode":mode, "expires_in_seconds":LIFETIME.as_secs()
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

    if session.mode != Mode::Direct && range.is_some() {
        return Err(ApiError(StatusCode::RANGE_NOT_SATISFIABLE));
    }

    let converted_slot = if session.mode == Mode::Direct {
        None
    } else {
        Some(
            CONVERTED_STREAMS
                .try_acquire()
                .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?,
        )
    };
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
            .uri(session.upstream_path.as_str())
            .header("host", UPSTREAM)
            .header(header::USER_AGENT, "JadroServer/1")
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
        let _converted_slot = converted_slot;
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
        .route("/v1/media/items/{id}/playback-options", get(options))
        .route("/v1/media/playback/{id}", axum::routing::delete(cancel))
        .route("/v1/media/playback/{id}/stream", get(stream))
}
