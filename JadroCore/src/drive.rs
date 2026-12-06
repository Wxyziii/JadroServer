use super::*;
use axum::{
    body::{Body, Bytes},
    extract::DefaultBodyLimit,
    http::{HeaderValue, header},
    routing::patch,
};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, File, OpenOptions},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
};
use tokio_util::io::ReaderStream;

const DEFAULT_QUOTA_BYTES: u64 = 50 * 1024 * 1024 * 1024;
const CHUNK: usize = 4 * 1024 * 1024;
const MAX_UPLOAD: u64 = 10 * 1024 * 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 50_000;
const MAX_SEARCH_DEPTH: u32 = 16;
const MAX_COPY: u64 = 256 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Drive {
    users: Arc<Dir>,
    writes: Arc<tokio::sync::Semaphore>,
    operations: Arc<tokio::sync::Semaphore>,
    transfers: broadcast::Sender<(String, Value)>,
    quota: u64,
}

impl Drive {
    pub fn configure(http: SocketAddr, grpc: SocketAddr) -> Result<Option<Self>> {
        let path = match (
            std::env::var_os("JADRO_DRIVE_MOUNT"),
            std::env::var_os("JADRO_DRIVE_DEV_ROOT"),
        ) {
            (None, None) => return Ok(None),
            (Some(root), None) => {
                ensure!(
                    cfg!(target_os = "linux"),
                    "verified Drive mounts require Linux"
                );
                let path = std::fs::canonicalize(root)?;
                let uuid = setting("JADRO_DRIVE_UUID")?;
                ensure!(!uuid.trim().is_empty(), "empty Drive UUID");
                let output = std::process::Command::new("findmnt")
                    .args(["--noheadings", "--output", "UUID", "--mountpoint"])
                    .arg(&path)
                    .output()?;
                ensure!(
                    output.status.success() && std::str::from_utf8(&output.stdout)?.trim() == uuid,
                    "Drive mount UUID does not match"
                );
                path
            }
            (None, Some(root)) => {
                ensure!(
                    http.ip().is_loopback() && grpc.ip().is_loopback(),
                    "development Drive requires loopback listeners"
                );
                std::fs::canonicalize(root)?
            }
            _ => anyhow::bail!("configure one Drive root"),
        };
        let quota = std::env::var("JADRO_DRIVE_QUOTA_BYTES")
            .ok()
            .map(|value| value.parse::<u64>())
            .transpose()?
            .unwrap_or(DEFAULT_QUOTA_BYTES);
        ensure!(quota > 0, "Drive quota must be positive");
        let root = Dir::open_ambient_dir(path, ambient_authority())?;
        root.create_dir_all("users")?;
        let users = root.open_dir_nofollow("users")?;
        Ok(Some(Self {
            users: Arc::new(users),
            writes: Arc::new(tokio::sync::Semaphore::new(1)),
            operations: Arc::new(tokio::sync::Semaphore::new(8)),
            transfers: broadcast::channel(128).0,
            quota,
        }))
    }

    pub fn routes() -> Router<Core> {
        Router::new()
            .route("/v1/drive/entries", get(entries))
            .route("/v1/drive/search", get(search))
            .route("/v1/drive/usage", get(usage))
            .route("/v1/drive/events", get(stream))
            .route("/v1/drive/files", get(download))
            .route("/v1/drive/preview", get(preview))
            .route("/v1/drive/directories", post(mkdir))
            .route("/v1/drive/uploads", post(begin_upload))
            .route(
                "/v1/drive/uploads/{id}",
                get(upload_status).delete(cancel_upload),
            )
            .route(
                "/v1/drive/uploads/{id}/bytes",
                patch(write_chunk).layer(DefaultBodyLimit::max(CHUNK)),
            )
            .route("/v1/drive/uploads/{id}/complete", post(finish_upload))
            .route("/v1/drive/copy", post(copy))
            .route("/v1/drive/move", post(move_entry))
            .route("/v1/drive/trash", get(recycle_list).post(recycle))
            .route("/v1/drive/trash/{id}/restore", post(restore))
    }

    async fn work<T: Send + 'static>(
        self,
        actor: String,
        write: bool,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let operation_slot = self
            .operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
        let write_slot = if write {
            Some(
                self.writes
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
            )
        } else {
            None
        };
        tokio::task::spawn_blocking(move || {
            let _slots = (operation_slot, write_slot);
            self.users.create_dir_all(&actor).map_err(fs_error)?;
            let home = self.users.open_dir_nofollow(actor).map_err(fs_error)?;
            home.create_dir_all("files").map_err(fs_error)?;
            home.create_dir_all("uploads").map_err(fs_error)?;
            home.create_dir_all("trash").map_err(fs_error)?;
            operation(Workspace { home })
        })
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?
    }
}

struct Workspace {
    home: Dir,
}

impl Workspace {
    fn files(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("files").map_err(fs_error)
    }
    fn uploads(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("uploads").map_err(fs_error)
    }
    fn trash(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("trash").map_err(fs_error)
    }

    fn upload(&self, id: &str) -> Api<Upload> {
        read_json(&self.uploads()?, &format!("{id}.json"))
    }
}

fn fs_error(error: io::Error) -> ApiError {
    #[cfg(target_os = "linux")]
    if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return ApiError(StatusCode::FORBIDDEN);
    }
    let status = match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => StatusCode::BAD_REQUEST,
        io::ErrorKind::StorageFull => StatusCode::INSUFFICIENT_STORAGE,
        _ => {
            tracing::warn!(kind=?error.kind(), raw=error.raw_os_error(), "drive filesystem operation failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    ApiError(status)
}

fn checked_path(input: &str, allow_root: bool) -> Api<PathBuf> {
    if input.is_empty() && allow_root {
        return Ok(PathBuf::from("."));
    }
    if input.len() > 1024
        || input.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || part.trim_start() != part
                || reserved_name(part)
                || part.chars().any(|ch| {
                    ch.is_control() || matches!(ch, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
                })
        })
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    Ok(input.split('/').collect())
}

fn reserved_name(part: &str) -> bool {
    let name = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
}

fn identifier(value: &str) -> Api<String> {
    Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST))
}

fn open_file(dir: &Dir, path: impl AsRef<FsPath>) -> Api<File> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(target_os = "linux")]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = dir.open_with(path, &options).map_err(fs_error)?;
    let metadata = file.metadata().map_err(fs_error)?;
    if !metadata.is_file() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(ApiError(StatusCode::FORBIDDEN));
        }
    }
    Ok(file)
}

fn open_directory(dir: &Dir, path: &FsPath) -> Api<Dir> {
    let mut current = dir.try_clone().map_err(fs_error)?;
    for part in path.components() {
        if let std::path::Component::Normal(name) = part {
            current = current.open_dir_nofollow(name).map_err(fs_error)?;
        }
    }
    Ok(current)
}

fn parent(dir: &Dir, path: &FsPath) -> Api<(Dir, std::ffi::OsString)> {
    let name = path.file_name().ok_or(ApiError(StatusCode::BAD_REQUEST))?;
    let directory = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(FsPath::new("."));
    Ok((open_directory(dir, directory)?, name.to_os_string()))
}

fn read_json<T: DeserializeOwned>(dir: &Dir, path: &str) -> Api<T> {
    let file = open_file(dir, path)?;
    serde_json::from_reader(file.take(8192))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

fn create_json<T: Serialize>(dir: &Dir, path: &str, data: &T) -> Api<()> {
    let mut file = dir
        .open_with(path, OpenOptions::new().write(true).create_new(true))
        .map_err(fs_error)?;
    let bytes =
        serde_json::to_vec(data).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(fs_error)
}

async fn context(core: &Core, headers: &HeaderMap) -> Api<(Drive, String)> {
    let drive = core.drive.clone().ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let hash = Core::header_hash(headers)?;
    let (id, _) = core
        .session(&hash)
        .await?
        .ok_or(ApiError(StatusCode::FORBIDDEN))?;
    Ok((drive, id))
}

#[derive(Deserialize)]
struct Listing {
    #[serde(default)]
    path: String,
    after: Option<String>,
    contains: Option<String>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    path: String,
    contains: String,
    after: Option<String>,
    limit: Option<u32>,
    max_depth: Option<u32>,
}

#[derive(Deserialize)]
struct Location {
    path: String,
}

#[derive(Deserialize)]
struct Transfer {
    source: String,
    destination: String,
}

fn list_directory(dir: &Dir, query: &Listing) -> Api<Value> {
    let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
    let mut result = BTreeMap::new();
    let filter = query.contains.as_deref().unwrap_or_default().to_lowercase();
    for (index, entry) in dir.entries().map_err(fs_error)?.enumerate() {
        if index >= MAX_LIST_ENTRIES {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
        }
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if query.after.as_ref().is_some_and(|after| &name <= after)
            || (!filter.is_empty() && !name.to_lowercase().contains(&filter))
        {
            continue;
        }
        if !entry
            .file_type()
            .is_ok_and(|kind| kind.is_file() || kind.is_dir())
        {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Some(item) = entry_details(&name, &metadata) else {
            continue;
        };
        result.insert(name, item);
        if result.len() > limit {
            result.pop_last();
        }
    }
    Ok(
        json!({"next_after":result.last_key_value().map(|(name,_)|name), "items":result.into_values().collect::<Vec<_>>()}),
    )
}

fn entry_details(name: &str, metadata: &cap_std::fs::Metadata) -> Option<Value> {
    let kind = if metadata.is_dir() {
        "directory"
    } else if metadata.is_file() {
        "file"
    } else {
        return None;
    };
    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|value| value.into_std().duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| time.as_secs());
    Some(json!({"name":name,"kind":kind,"size":metadata.len(),"modified_at":modified_at}))
}

struct Search {
    filter: String,
    after: Option<String>,
    limit: usize,
    remaining: usize,
    results: BTreeMap<String, Value>,
}

impl Search {
    fn scan(&mut self, directory: &Dir, prefix: &str, depth: u32) -> Api<()> {
        for entry in directory.entries().map_err(fs_error)? {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
            let entry = entry.map_err(fs_error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if checked_path(&name, false).is_err() {
                continue;
            }
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if path.len() > 1024 {
                continue;
            }
            let Ok(metadata) = directory.symlink_metadata(&name) else {
                continue;
            };
            #[cfg(unix)]
            {
                use cap_std::fs::MetadataExt;
                if metadata.is_file() && metadata.nlink() != 1 {
                    continue;
                }
            }
            if self.after.as_ref().is_none_or(|after| &path > after)
                && name.to_lowercase().contains(&self.filter)
                && let Some(mut item) = entry_details(&name, &metadata)
            {
                item["path"] = json!(path);
                self.results.insert(path.clone(), item);
                if self.results.len() > self.limit + 1 {
                    self.results.pop_last();
                }
            }
            if depth > 1
                && metadata.is_dir()
                && let Ok(child) = directory.open_dir_nofollow(&name)
            {
                self.scan(&child, &path, depth - 1)?;
            }
        }
        Ok(())
    }

    fn page(mut self) -> Value {
        let next_after = if self.results.len() > self.limit {
            self.results.pop_last();
            self.results.last_key_value().map(|(path, _)| path.clone())
        } else {
            None
        };
        json!({"next_after":next_after,"items":self.results.into_values().collect::<Vec<_>>()})
    }
}

async fn stream(
    State(core): State<Core>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Api<Response> {
    let (drive, actor) = context(&core, &headers).await?;
    let hash = Core::header_hash(&headers)?;
    let mut receiver = drive.transfers.subscribe();
    Ok(ws.max_message_size(1024).max_frame_size(1024).on_upgrade(move |mut socket| async move {
        let mut check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => {}
                },
                _ = check.tick() => {
                    if !matches!(core.session(&hash).await, Ok(Some((ref id,_))) if id == &actor) { break; }
                },
                result = receiver.recv() => match result {
                    Ok((owner,event)) if owner == actor => {
                        if !matches!(core.session(&hash).await, Ok(Some((ref id,_))) if id == &actor) { break; }
                        if !matches!(tokio::time::timeout(Duration::from_secs(5),
                            socket.send(Message::Text(event.to_string().into()))).await,Ok(Ok(()))) { break; }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
    }))
}

async fn entries(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&query.path, true)?;
    drive
        .work(actor, false, move |workspace| {
            let dir = open_directory(&workspace.files()?, &path)?;
            list_directory(&dir, &query).map(Json)
        })
        .await
}

async fn search(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&query.path, true)?;
    let filter = query.contains.trim();
    let depth = query.max_depth.unwrap_or(8);
    let limit = query.limit.unwrap_or(50);
    if filter.is_empty()
        || filter.len() > 255
        || filter.chars().any(char::is_control)
        || !(1..=MAX_SEARCH_DEPTH).contains(&depth)
        || !(1..=100).contains(&limit)
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if let Some(after) = query.after.as_deref() {
        let cursor = checked_path(after, false)?;
        if !query.path.is_empty() && (!cursor.starts_with(&path) || cursor == path) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
    }
    let mut search = Search {
        filter: filter.to_lowercase(),
        after: query.after,
        limit: limit as usize,
        remaining: MAX_LIST_ENTRIES,
        results: BTreeMap::new(),
    };
    drive
        .work(actor, false, move |workspace| {
            let directory = open_directory(&workspace.files()?, &path)?;
            search.scan(&directory, &query.path, depth)?;
            Ok(Json(search.page()))
        })
        .await
}

async fn usage(State(core): State<Core>, headers: HeaderMap) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    let quota = drive.quota;
    drive
        .work(actor, false, move |workspace| {
            let usage = storage_usage(&workspace)?;
            Ok(Json(
                json!({"files_bytes":usage.files,"uploads_bytes":usage.staged,
            "trash_bytes":usage.trash,"reserved_upload_bytes":usage.remaining,"quota_bytes":quota}),
            ))
        })
        .await
}

struct Usage {
    files: u64,
    staged: u64,
    trash: u64,
    remaining: u64,
}

impl Usage {
    fn total(&self) -> u64 {
        self.files
            .saturating_add(self.staged)
            .saturating_add(self.trash)
            .saturating_add(self.remaining)
    }
}

fn storage_usage(workspace: &Workspace) -> Api<Usage> {
    let mut budget = MAX_LIST_ENTRIES;
    let uploads = workspace.uploads()?;
    let mut remaining = 0_u64;
    for entry in uploads.entries().map_err(fs_error)? {
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let declared: Upload = read_json(&uploads, &name)?;
        let actual = uploads
            .symlink_metadata(data_name(id))
            .ok()
            .map_or(declared.size, |meta| meta.len());
        remaining = remaining.saturating_add(declared.size.saturating_sub(actual));
    }
    Ok(Usage {
        files: tree_bytes(&workspace.files()?, &mut budget, 0)?,
        staged: tree_bytes(&uploads, &mut budget, 0)?,
        trash: tree_bytes(&workspace.trash()?, &mut budget, 0)?,
        remaining,
    })
}

fn ensure_quota(workspace: &Workspace, quota: u64, additional: u64) -> Api<()> {
    if storage_usage(workspace)?.total().saturating_add(additional) > quota {
        return Err(ApiError(StatusCode::INSUFFICIENT_STORAGE));
    }
    Ok(())
}

fn tree_bytes(root: &Dir, remaining: &mut usize, depth: u32) -> Api<u64> {
    if depth > 64 {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut bytes = 0_u64;
    for entry in root.entries().map_err(fs_error)? {
        *remaining = remaining
            .checked_sub(1)
            .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
        let entry = entry.map_err(fs_error)?;
        let kind = entry.file_type().map_err(fs_error)?;
        if kind.is_file() {
            bytes = bytes.saturating_add(entry.metadata().map_err(fs_error)?.len());
        } else if kind.is_dir() {
            let dir = root
                .open_dir_nofollow(entry.file_name())
                .map_err(fs_error)?;
            bytes = bytes.saturating_add(tree_bytes(&dir, remaining, depth + 1)?);
        }
    }
    Ok(bytes)
}

async fn download(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Response> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&query.path, false)?;
    let range = headers
        .get(header::RANGE)
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?;
    let (file, size, start, length) = drive
        .work(actor, false, move |workspace| {
            let (directory, name) = parent(&workspace.files()?, &path)?;
            let mut file = open_file(&directory, name)?;
            let size = file.metadata().map_err(fs_error)?.len();
            let (start, length) = range
                .as_deref()
                .map(|range| range_bounds(range, size))
                .transpose()
                .map_err(|_| ApiError(StatusCode::RANGE_NOT_SATISFIABLE))?
                .unwrap_or((0, size));
            file.seek(SeekFrom::Start(start)).map_err(fs_error)?;
            Ok((file.into_std(), size, start, length))
        })
        .await?;
    use tokio::io::AsyncReadExt;
    let stream = ReaderStream::new(tokio::fs::File::from_std(file).take(length));
    let partial = headers.contains_key(header::RANGE);
    let mut response = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_DISPOSITION, "attachment")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length);
    if partial {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", start + length - 1),
        );
    }
    response
        .body(Body::from_stream(stream))
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))
}

fn range_bounds(value: &str, size: u64) -> Result<(u64, u64), ()> {
    let (left, right) = value
        .strip_prefix("bytes=")
        .and_then(|value| value.split_once('-'))
        .ok_or(())?;
    if size == 0 {
        return Err(());
    }
    if left.is_empty() {
        let length = right.parse::<u64>().map_err(|_| ())?.min(size);
        return if length == 0 {
            Err(())
        } else {
            Ok((size - length, length))
        };
    }
    let start = left.parse::<u64>().map_err(|_| ())?;
    let end = if right.is_empty() {
        size - 1
    } else {
        right.parse::<u64>().map_err(|_| ())?.min(size - 1)
    };
    if start > end {
        return Err(());
    }
    Ok((start, end - start + 1))
}

async fn preview(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&query.path, false)?;
    drive
        .work(actor, false, move |workspace| {
            let mut data = Vec::new();
            let (directory, name) = parent(&workspace.files()?, &path)?;
            open_file(&directory, name)?
                .take(64 * 1024 + 1)
                .read_to_end(&mut data)
                .map_err(fs_error)?;
            let truncated = data.len() > 64 * 1024;
            data.truncate(64 * 1024);
            let text = String::from_utf8(data)
                .map_err(|_| ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
            Ok(Json(json!({"text":text,"truncated":truncated})))
        })
        .await
}

async fn mkdir(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(query): Json<Location>,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&query.path, false)?;
    drive
        .work(actor, true, move |workspace| {
            let (directory, name) = parent(&workspace.files()?, &path)?;
            directory.create_dir(name).map_err(fs_error)?;
            Ok(StatusCode::CREATED)
        })
        .await
}

#[derive(Serialize, Deserialize)]
struct Upload {
    path: String,
    size: u64,
}

fn data_name(id: &str) -> String {
    format!("{id}.data")
}
fn meta_name(id: &str) -> String {
    format!("{id}.json")
}

async fn begin_upload(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(upload): Json<Upload>,
) -> Api<(StatusCode, Json<Value>)> {
    let (drive, actor) = context(&core, &headers).await?;
    checked_path(&upload.path, false)?;
    if upload.size > MAX_UPLOAD {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let quota = drive.quota;
    drive
        .work(actor, true, move |workspace| {
            ensure_quota(&workspace, quota, upload.size)?;
            let uploads = workspace.uploads()?;
            if uploads.entries().map_err(fs_error)?.take(64).count() >= 64 {
                return Err(ApiError(StatusCode::TOO_MANY_REQUESTS));
            }
            let id = Uuid::new_v4().to_string();
            uploads
                .open_with(
                    data_name(&id),
                    OpenOptions::new().write(true).create_new(true),
                )
                .map_err(fs_error)?;
            if let Err(error) = create_json(&uploads, &meta_name(&id), &upload) {
                let _ = uploads.remove_file(data_name(&id));
                return Err(error);
            }
            Ok((
                StatusCode::CREATED,
                Json(json!({"id":id,"offset":0,"size":upload.size})),
            ))
        })
        .await
}

async fn upload_status(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    let id = identifier(&id)?;
    drive
        .work(actor, false, move |workspace| {
            let upload = workspace.upload(&id)?;
            let offset = open_file(&workspace.uploads()?, data_name(&id))?
                .metadata()
                .map_err(fs_error)?
                .len();
            Ok(Json(json!({"id":id,"offset":offset,"size":upload.size})))
        })
        .await
}

async fn cancel_upload(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let id = identifier(&id)?;
    drive
        .work(actor, true, move |workspace| {
            let uploads = workspace.uploads()?;
            uploads.remove_file(data_name(&id)).map_err(fs_error)?;
            uploads.remove_file(meta_name(&id)).map_err(fs_error)?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn write_chunk(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Api<Response> {
    let (drive, actor) = context(&core, &headers).await?;
    let id = identifier(&id)?;
    let offset: u64 = headers
        .get("upload-offset")
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or(ApiError(StatusCode::BAD_REQUEST))?;
    let transfers = drive.transfers.clone();
    let owner = actor.clone();
    drive
        .work(actor, true, move |workspace| {
            let upload = workspace.upload(&id)?;
            let mut file = workspace
                .uploads()?
                .open_with(
                    data_name(&id),
                    OpenOptions::new().write(true).follow(FollowSymlinks::No),
                )
                .map_err(fs_error)?;
            let current = file.metadata().map_err(fs_error)?.len();
            let header =
                |value: u64| HeaderValue::from_str(&value.to_string()).expect("decimal offset");
            if current != offset {
                return Ok(
                    (StatusCode::CONFLICT, [("upload-offset", header(current))]).into_response()
                );
            }
            let next = offset
                .checked_add(body.len() as u64)
                .filter(|end| *end <= upload.size)
                .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE))?;
            file.seek(SeekFrom::Start(offset)).map_err(fs_error)?;
            if let Err(error) = file.write_all(&body).and_then(|_| file.sync_data()) {
                let _ = file.set_len(offset);
                return Err(fs_error(error));
            }
            let _ = transfers.send((
                owner,
                json!({"type":"drive.upload_progress",
                "data":{"id":id,"offset":next,"size":upload.size}}),
            ));
            Ok((StatusCode::NO_CONTENT, [("upload-offset", header(next))]).into_response())
        })
        .await
}

async fn finish_upload(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let id = identifier(&id)?;
    let transfers = drive.transfers.clone();
    let owner = actor.clone();
    drive
        .work(actor, true, move |workspace| {
            let metadata = workspace.upload(&id)?;
            let uploads = workspace.uploads()?;
            let path = checked_path(&metadata.path, false)?;
            let (directory, name) = parent(&workspace.files()?, &path)?;
            let actual = open_file(&uploads, data_name(&id))?
                .metadata()
                .map_err(fs_error)?
                .len();
            if actual != metadata.size {
                return Err(ApiError(StatusCode::CONFLICT));
            }
            publish(&uploads, OsStr::new(&data_name(&id)), &directory, &name)?;
            uploads.remove_file(meta_name(&id)).map_err(fs_error)?;
            let _ = transfers.send((
                owner,
                json!({"type":"drive.upload_completed",
                "data":{"id":id,"offset":actual,"size":metadata.size}}),
            ));
            Ok(StatusCode::CREATED)
        })
        .await
}

#[cfg(target_os = "linux")]
fn publish(source: &Dir, old: &OsStr, destination: &Dir, new: &OsStr) -> Api<()> {
    rustix::fs::renameat_with(
        source,
        old,
        destination,
        new,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|error| fs_error(error.into()))
}

#[cfg(not(target_os = "linux"))]
fn publish(source: &Dir, old: &OsStr, destination: &Dir, new: &OsStr) -> Api<()> {
    source.hard_link(old, destination, new).map_err(fs_error)?;
    source.remove_file(old).map_err(fs_error)
}

async fn copy(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(transfer): Json<Transfer>,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let source = checked_path(&transfer.source, false)?;
    let target = checked_path(&transfer.destination, false)?;
    let quota = drive.quota;
    drive
        .work(actor, true, move |workspace| {
            let user_files = workspace.files()?;
            let (destination, name) = parent(&user_files, &target)?;
            let uploads = workspace.uploads()?;
            let staging = Uuid::new_v4().to_string();
            let (source_dir, source_name) = parent(&user_files, &source)?;
            let readable = open_file(&source_dir, source_name)?;
            let size = readable.metadata().map_err(fs_error)?.len();
            if size > MAX_COPY {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            ensure_quota(&workspace, quota, size)?;
            let mut readable = readable.take(size + 1);

            let mut file = uploads
                .open_with(&staging, OpenOptions::new().write(true).create_new(true))
                .map_err(fs_error)?;
            let result = (|| {
                if io::copy(&mut readable, &mut file).map_err(fs_error)? > size {
                    return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
                }
                file.sync_all().map_err(fs_error)?;
                drop(file);
                publish(&uploads, OsStr::new(&staging), &destination, &name)?;
                Ok(StatusCode::CREATED)
            })();
            if result.is_err() {
                let _ = uploads.remove_file(staging);
            }
            result
        })
        .await
}

async fn move_entry(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(transfer): Json<Transfer>,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let source = checked_path(&transfer.source, false)?;
    let target = checked_path(&transfer.destination, false)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    drive
        .work(actor, true, move |workspace| {
            let root = workspace.files()?;
            let (source, name) = parent(&root, &source)?;
            let (target, next) = parent(&root, &target)?;
            publish(&source, &name, &target, &next)?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[derive(Serialize, Deserialize)]
struct Trash {
    id: String,
    path: String,
}

async fn recycle(
    State(core): State<Core>,
    headers: HeaderMap,
    Json(location): Json<Location>,
) -> Api<(StatusCode, Json<Trash>)> {
    let (drive, actor) = context(&core, &headers).await?;
    let path = checked_path(&location.path, false)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    drive
        .work(actor, true, move |workspace| {
            let (source, name) = parent(&workspace.files()?, &path)?;
            let id = Uuid::new_v4().to_string();
            let trash = workspace.trash()?;
            let item = Trash {
                id: id.clone(),
                path: location.path,
            };
            create_json(&trash, &meta_name(&id), &item)?;
            if let Err(error) = publish(&source, &name, &trash, OsStr::new(&data_name(&id))) {
                let _ = trash.remove_file(meta_name(&id));
                return Err(error);
            }
            Ok((StatusCode::CREATED, Json(item)))
        })
        .await
}

async fn recycle_list(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(query): Query<Listing>,
) -> Api<Json<Value>> {
    let (drive, actor) = context(&core, &headers).await?;
    drive
        .work(actor, false, move |workspace| {
            let trash = workspace.trash()?;
            let mut items = BTreeMap::new();
            let limit = query.limit.unwrap_or(50).clamp(1, 100) as usize;
            for entry in trash.entries().map_err(fs_error)? {
                let entry = entry.map_err(fs_error)?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Some(id) = name.strip_suffix(".json") else {
                    continue;
                };
                if query.after.as_deref().is_some_and(|after| id <= after)
                    || !trash.exists(data_name(id))
                {
                    continue;
                }
                items.insert(id.to_owned(), read_json::<Trash>(&trash, &name)?);
                if items.len() > limit {
                    items.pop_last();
                }
            }
            Ok(Json(
                json!({"next_after":items.last_key_value().map(|(id,_)|id),
            "items":items.into_values().collect::<Vec<_>>()}),
            ))
        })
        .await
}

async fn restore(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let (drive, actor) = context(&core, &headers).await?;
    let id = identifier(&id)?;
    if !cfg!(target_os = "linux") {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
    }
    drive
        .work(actor, true, move |workspace| {
            let trash = workspace.trash()?;
            let info: Trash = read_json(&trash, &meta_name(&id))?;
            let (directory, name) = parent(&workspace.files()?, &checked_path(&info.path, false)?)?;
            publish(&trash, OsStr::new(&data_name(&id)), &directory, &name)?;
            trash.remove_file(meta_name(&id)).map_err(fs_error)?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SearchFixture(PathBuf);

    impl SearchFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("jadro-search-{}", Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn open(&self) -> Dir {
            Dir::open_ambient_dir(&self.0, ambient_authority()).unwrap()
        }
    }

    impl Drop for SearchFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn recursive_search_paginates_in_path_order_and_honors_work_bounds() {
        let fixture = SearchFixture::new();
        let directory = fixture.open();
        directory.create_dir_all("a/inner").unwrap();
        directory.write("a/inner/Report.txt", "nested").unwrap();
        directory.write("a/report.txt", "first page").unwrap();
        directory.write("z-report.txt", "root").unwrap();
        let select = |after: Option<&str>, remaining| Search {
            filter: "report".into(),
            after: after.map(str::to_owned),
            limit: 1,
            remaining,
            results: BTreeMap::new(),
        };
        let mut first = select(None, MAX_LIST_ENTRIES);
        assert!(first.scan(&directory, "", 2).is_ok());
        let first = first.page();
        assert_eq!(first["items"][0]["path"], "a/report.txt");
        assert_eq!(first["next_after"], "a/report.txt");
        let mut second = select(first["next_after"].as_str(), MAX_LIST_ENTRIES);
        assert!(second.scan(&directory, "", 2).is_ok());
        let second = second.page();
        assert_eq!(second["items"][0]["path"], "z-report.txt");
        assert!(second["next_after"].is_null());
        let mut deeper = select(None, MAX_LIST_ENTRIES);
        assert!(deeper.scan(&directory, "", 3).is_ok());
        assert_eq!(deeper.page()["items"][0]["path"], "a/inner/Report.txt",);
        let mut limited = select(None, 1);
        assert!(matches!(
            limited.scan(&directory, "", 3),
            Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn recursive_search_skips_symlinks_and_multiply_linked_files() {
        let fixture = SearchFixture::new();
        let outside = SearchFixture::new();
        let directory = fixture.open();
        let outside_dir = outside.open();
        outside_dir.write("report.txt", "outside").unwrap();
        std::os::unix::fs::symlink(&outside.0, fixture.0.join("report-directory")).unwrap();
        std::os::unix::fs::symlink(
            outside.0.join("report.txt"),
            fixture.0.join("report-link.txt"),
        )
        .unwrap();
        std::fs::hard_link(
            outside.0.join("report.txt"),
            fixture.0.join("report-hard-link.txt"),
        )
        .unwrap();
        directory.write("report-local.txt", "inside").unwrap();

        let mut search = Search {
            filter: "report".into(),
            after: None,
            limit: 10,
            remaining: MAX_LIST_ENTRIES,
            results: BTreeMap::new(),
        };
        assert!(search.scan(&directory, "", MAX_SEARCH_DEPTH).is_ok());
        let page = search.page();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["path"], "report-local.txt");
    }

    #[test]
    fn rejects_paths_that_change_namespace() {
        for value in [
            "../secret",
            "/secret",
            "a//b",
            "a\\..\\b",
            "C:secret",
            "a/.. ",
            "a/./b",
        ] {
            assert!(checked_path(value, false).is_err(), "{value}");
        }
        assert_eq!(
            checked_path("user data/report.txt", false).ok(),
            Some(PathBuf::from_iter(["user data", "report.txt"]))
        );
    }

    #[test]
    fn range_offsets_are_bounded() {
        assert_eq!(range_bounds("bytes=2-9", 5), Ok((2, 3)));
        assert_eq!(range_bounds("bytes=-20", 5), Ok((0, 5)));
        assert_eq!(range_bounds("bytes=5-", 5), Err(()));
        assert_eq!(range_bounds("bytes=0-1,3-4", 5), Err(()));
    }
}
