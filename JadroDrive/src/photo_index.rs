use super::photos::{Photos, database_error};
use crate::{
    DriveAuth, Drives,
    error::{Api, ApiError, fs_error},
    paths::{checked_path, open_directory, open_file, parent},
    photo_albums, photo_exif, photo_heic,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, Metadata};
use image::{ImageFormat, ImageReader};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
    time::{Duration, UNIX_EPOCH},
};

const MAX_ENTRIES: usize = 500_000;
const MAX_DEPTH: usize = 48;
/// New or changed photos decoded per scan of a folder. The rest follow in the next scans, so a
/// large first import shows photos within a minute and never holds the volume for long.
const DECODES_PER_SCAN: usize = 2_000;
const HEADER_BYTES: u64 = 512 * 1024;

#[derive(FromRow)]
struct Root {
    operator_id: String,
    volume: String,
    root: String,
    revision: i64,
}

#[derive(FromRow)]
pub(crate) struct Photo {
    id: String,
    volume: String,
    path: String,
    size: i64,
    modified: i64,
    modified_nanos: i64,
    width: u32,
    height: u32,
    taken: Option<i64>,
    capture_metadata: Option<String>,
    metadata_version: i64,
    #[sqlx(default)]
    favorite: bool,
}

impl Photo {
    pub(crate) fn json(&self) -> Value {
        let capture = self
            .capture_metadata
            .as_deref()
            .and_then(|blob| serde_json::from_str::<Value>(blob).ok());
        json!({"id":self.id,"volume":self.volume,"path":self.path,
            "size":self.size,"modified":self.modified,"width":self.width,"height":self.height,
            "taken":self.taken,"capture":capture,"favorite":self.favorite})
    }
}

fn signature(metadata: &Metadata) -> Option<(i64, i64, i64)> {
    let modified = metadata
        .modified()
        .ok()?
        .into_std()
        .duration_since(UNIX_EPOCH)
        .ok()?;
    Some((
        i64::try_from(metadata.len()).ok()?,
        i64::try_from(modified.as_secs()).ok()?,
        i64::from(modified.subsec_nanos()),
    ))
}

fn inspect_photo(dir: &Dir, name: &str) -> Option<(u32, u32, Option<i64>, photo_exif::Capture)> {
    let file = open_file(dir, name).ok()?;
    let mut bytes = Vec::new();
    (&file).take(8).read_to_end(&mut bytes).ok()?;
    if photo_heic::is_container(&bytes) {
        if file.metadata().ok()?.len() > photo_heic::MAX_INPUT {
            return None;
        }
        return photo_heic::inspect(file, HEADER_BYTES as usize);
    }
    file.take(HEADER_BYTES - bytes.len() as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let image = ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .ok()?;
    if !matches!(image.format(), Some(ImageFormat::Jpeg | ImageFormat::Png)) {
        return None;
    }
    let (width, height) = image.into_dimensions().ok()?;
    let (taken, capture) = photo_exif::read(&bytes);
    Some((width, height, taken, capture))
}

struct Scan<'a> {
    actor: &'a str,
    volume: &'a str,
    remaining: usize,
    decodes: usize,
    deferred: bool,
    previous: BTreeMap<String, Photo>,
    changed: Vec<Photo>,
}

impl Scan<'_> {
    fn visit(&mut self, directory: &Dir, prefix: &str, depth: usize) -> Api<()> {
        if depth > MAX_DEPTH {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
        }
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
            let metadata = directory.symlink_metadata(&name).map_err(fs_error)?;
            if metadata.is_dir() {
                let child = directory.open_dir_nofollow(&name).map_err(fs_error)?;
                self.visit(&child, &path, depth + 1)?;
                continue;
            }
            if !metadata.is_file()
                || !matches!(
                    name.rsplit('.')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str(),
                    "jpg" | "jpeg" | "png" | "heic" | "heif"
                )
            {
                continue;
            }
            #[cfg(unix)]
            {
                use cap_std::fs::MetadataExt;
                if metadata.nlink() != 1 {
                    continue;
                }
            }
            let Some((size, modified, modified_nanos)) = signature(&metadata) else {
                continue;
            };
            if self.previous.get(&path).is_some_and(|photo| {
                photo.metadata_version == 1
                    && (photo.size, photo.modified, photo.modified_nanos)
                        == (size, modified, modified_nanos)
            }) {
                self.previous.remove(&path);
                continue;
            }
            if self.decodes == 0 {
                // Keep the existing record, if any, until a later scan reaches this photo.
                self.deferred = true;
                self.previous.remove(&path);
                continue;
            }
            self.decodes -= 1;
            let Some((width, height, taken, capture)) = inspect_photo(directory, &name) else {
                continue;
            };
            let id = format!(
                "{:x}",
                Sha256::digest(format!("{}\0{}\0{}", self.actor, self.volume, path))
            );
            self.previous.remove(&path);
            self.changed.push(Photo {
                id,
                volume: self.volume.into(),
                path,
                size,
                modified,
                modified_nanos,
                width,
                height,
                taken,
                capture_metadata: Some(
                    serde_json::to_string(&capture)
                        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
                ),
                metadata_version: 1,
                favorite: false,
            });
        }
        Ok(())
    }
}

async fn scan_root(drives: &Drives, db: &SqlitePool, root: Root) -> Api<()> {
    let scan = async {
        let drive = drives.select(&root.operator_id, Some(&root.volume))?;
        let directory = checked_path(&root.root, true)?;
        let existing: Vec<Photo> = sqlx::query_as(
            "SELECT id, volume, path, size, modified, modified_nanos, width, height, taken, capture_metadata, metadata_version FROM photo_index_items
             WHERE operator_id=? AND volume=? AND root=?",
        )
        .bind(&root.operator_id).bind(&root.volume).bind(&root.root)
        .fetch_all(db).await.map_err(database_error)?;
        let actor = root.operator_id.clone();
        let volume = root.volume.clone();
        let prefix = root.root.clone();
        drive.read_existing(actor.clone(), move |workspace| {
            let folder = open_directory(&workspace.files()?, &directory)?;
            let mut scan = Scan {
                actor: &actor, volume: &volume, remaining: MAX_ENTRIES,
                decodes: DECODES_PER_SCAN, deferred: false,
                previous: existing.into_iter().map(|photo| (photo.path.clone(), photo)).collect(),
                changed: Vec::new(),
            };
            scan.visit(&folder, &prefix, 0)?;
            Ok((scan.changed, scan.previous.into_keys().collect::<Vec<_>>(), scan.deferred))
        }).await
    }.await;
    let state = match &scan {
        Ok(_) => "ready",
        Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE)) => "too_large",
        Err(_) => "unavailable",
    };
    let mut tx = db.begin().await.map_err(database_error)?;
    let updated = sqlx::query(
        "INSERT INTO photo_index_roots(operator_id,volume,root,revision,scanned_at,state)
         SELECT f.operator_id,f.volume,f.path,c.revision,unixepoch()-?,?
         FROM photo_library_folders f
         JOIN photo_library_config c ON c.operator_id=f.operator_id
         JOIN operators o ON o.id=f.operator_id
         WHERE f.operator_id=? AND f.volume=? AND f.path=? AND c.revision=?
           AND o.disabled_at IS NULL AND o.drive_enabled=1
         ON CONFLICT(operator_id,volume,root) DO UPDATE SET
         revision=excluded.revision,scanned_at=excluded.scanned_at,state=excluded.state",
    )
    // A folder with photos still to decode is due again on the next pass, ten seconds later.
    .bind(if matches!(scan, Ok((_, _, true))) {
        60
    } else {
        0
    })
    .bind(state)
    .bind(&root.operator_id)
    .bind(&root.volume)
    .bind(&root.root)
    .bind(root.revision)
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    if updated.rows_affected() == 0 {
        return Ok(());
    }
    if let Ok((changed, removed, _)) = scan {
        for path in removed {
            sqlx::query("DELETE FROM photo_index_items WHERE operator_id=? AND volume=? AND root=? AND path=?")
                .bind(&root.operator_id).bind(&root.volume).bind(&root.root).bind(path)
                .execute(&mut *tx).await.map_err(database_error)?;
        }
        for photo in changed {
            sqlx::query(
                "INSERT INTO photo_index_items(operator_id,volume,root,id,path,size,modified,modified_nanos,width,height,taken,capture_metadata,metadata_version)
                 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(operator_id,volume,root,path) DO UPDATE SET
                   size=excluded.size,modified=excluded.modified,modified_nanos=excluded.modified_nanos,
                   width=excluded.width,height=excluded.height,taken=excluded.taken,
                   capture_metadata=excluded.capture_metadata,metadata_version=excluded.metadata_version",
            )
            .bind(&root.operator_id).bind(&root.volume).bind(&root.root)
            .bind(&photo.id).bind(&photo.path).bind(photo.size).bind(photo.modified)
            .bind(photo.modified_nanos).bind(photo.width).bind(photo.height)
            .bind(photo.taken).bind(&photo.capture_metadata).bind(photo.metadata_version)
            .execute(&mut *tx).await.map_err(database_error)?;
        }
    }
    tx.commit().await.map_err(database_error)
}

async fn scan_batch(drives: &Drives, db: &SqlitePool) -> Api<()> {
    let due: Vec<Root> = sqlx::query_as(
        "SELECT f.operator_id,f.volume,f.path AS root,c.revision FROM photo_library_folders f
         JOIN photo_library_config c ON c.operator_id=f.operator_id
         JOIN operators o ON o.id=f.operator_id
         LEFT JOIN photo_index_roots s ON s.operator_id=f.operator_id AND s.volume=f.volume AND s.root=f.path
         WHERE o.disabled_at IS NULL AND o.drive_enabled=1 AND (s.scanned_at IS NULL OR s.scanned_at<=unixepoch()-60)
         ORDER BY coalesce(s.scanned_at,0), f.operator_id,f.volume,f.path LIMIT 4",
    ).fetch_all(db).await.map_err(database_error)?;
    for root in due {
        if let Err(error) = scan_root(drives, db, root).await {
            tracing::warn!(status=%error.0, "photo index root transaction failed");
        }
    }
    Ok(())
}

/// Refresh saved photo folders at a bounded rate after Core starts.
pub async fn run(drives: Drives, db: SqlitePool) {
    let mut timer = tokio::time::interval(Duration::from_secs(10));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        if let Err(error) = scan_batch(&drives, &db).await {
            tracing::warn!(status=%error.0, "photo index scan batch failed");
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Order {
    #[default]
    Modified,
    Captured,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    limit: Option<u32>,
    before_modified: Option<i64>,
    before_time: Option<i64>,
    before_id: Option<String>,
    #[serde(default)]
    favorites: bool,
    album_id: Option<String>,
    #[serde(default)]
    order: Order,
}

pub(crate) async fn items<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    let actor = photos.drive.operator(&headers).await?;
    let drives = photos
        .drive
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let limit = page.limit.unwrap_or(30);
    let (sort_key, before) = match page.order {
        Order::Modified if page.before_time.is_none() => ("i.modified", page.before_modified),
        Order::Captured if page.before_modified.is_none() => {
            ("coalesce(i.taken,i.modified)", page.before_time)
        }
        _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
    };
    if !(1..=100).contains(&limit)
        || before.is_some() != page.before_id.is_some()
        || page.before_modified.is_some_and(|value| value < 0)
        || page.before_id.as_ref().is_some_and(|id| !valid_id(id))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if let Some(album) = &page.album_id {
        photo_albums::require_owner(&photos.db, &actor, album).await?;
    }
    let query = format!(
        "SELECT DISTINCT i.id,i.volume,i.path,i.size,i.modified,i.modified_nanos,i.width,i.height,i.taken,i.capture_metadata,i.metadata_version,f.photo_id IS NOT NULL AS favorite
         FROM photo_index_items i JOIN photo_index_roots r ON
           r.operator_id=i.operator_id AND r.volume=i.volume AND r.root=i.root AND r.state='ready'
         JOIN photo_library_config c ON c.operator_id=r.operator_id AND c.revision=r.revision
         LEFT JOIN photo_favorites f ON f.operator_id=i.operator_id AND f.photo_id=i.id
         WHERE i.operator_id=? AND (NOT ? OR f.photo_id IS NOT NULL) AND (? IS NULL OR ({sort_key},i.id)<(?,?))
           AND (? IS NULL OR EXISTS (
               SELECT 1 FROM photo_album_items ai JOIN photo_albums a ON a.id=ai.album_id
               WHERE ai.album_id=? AND ai.photo_id=i.id AND a.operator_id=i.operator_id
           ))
         ORDER BY {sort_key} DESC,i.id DESC LIMIT ?",
    );
    let mut candidates: Vec<Photo> = sqlx::query_as(&query)
        .bind(&actor)
        .bind(page.favorites)
        .bind(before)
        .bind(before)
        .bind(page.before_id)
        .bind(&page.album_id)
        .bind(&page.album_id)
        .bind(limit + 1)
        .fetch_all(&photos.db)
        .await
        .map_err(database_error)?;
    let more = candidates.len() > limit as usize;
    candidates.truncate(limit as usize);
    let next = candidates
        .last()
        .filter(|_| more)
        .map(|item| match page.order {
            Order::Modified => json!({"modified":item.modified,"id":item.id}),
            Order::Captured => json!({"time":item.taken.unwrap_or(item.modified),"id":item.id}),
        });
    let mut items = Vec::new();
    for photo in candidates {
        if visible(drives, &actor, &photo).await {
            items.push(photo.json());
        }
    }
    let roots: Vec<(String, String)> = sqlx::query_as(
        "SELECT f.volume,coalesce(r.state,'pending') FROM photo_library_folders f
         JOIN photo_library_config c ON c.operator_id=f.operator_id
         LEFT JOIN photo_index_roots r ON r.operator_id=f.operator_id AND r.volume=f.volume
           AND r.root=f.path AND r.revision=c.revision WHERE f.operator_id=?",
    )
    .bind(&actor)
    .fetch_all(&photos.db)
    .await
    .map_err(database_error)?;
    let mut scan = BTreeMap::from([
        ("pending".to_owned(), 0),
        ("ready".to_owned(), 0),
        ("unavailable".to_owned(), 0),
        ("too_large".to_owned(), 0),
    ]);
    for (volume, state) in roots {
        if drives.select(&actor, Some(&volume)).is_ok() {
            *scan.entry(state).or_default() += 1;
        }
    }
    photos.drive.operator(&headers).await?;
    Ok(Json(json!({"items":items,"next_before":next,"scan":scan})))
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn visible(drives: &Drives, actor: &str, photo: &Photo) -> bool {
    let Ok(drive) = drives.select(actor, Some(&photo.volume)) else {
        return false;
    };
    let Ok(path) = checked_path(&photo.path, false) else {
        return false;
    };
    let expected = (photo.size, photo.modified, photo.modified_nanos);
    drive
        .read_existing(actor.to_owned(), move |workspace| {
            let (dir, name) = parent(&workspace.files()?, &path)?;
            let metadata = open_file(&dir, name)?.metadata().map_err(fs_error)?;
            Ok(signature(&metadata) == Some(expected))
        })
        .await
        .unwrap_or(false)
}

pub(crate) async fn current<A>(photos: &Photos<A>, actor: &str, id: &str) -> Api<Option<Photo>> {
    if !valid_id(id) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let drives = photos
        .drive
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let photo: Option<Photo> = sqlx::query_as(
        "SELECT i.id,i.volume,i.path,i.size,i.modified,i.modified_nanos,i.width,i.height,
                i.taken,i.capture_metadata,i.metadata_version,f.photo_id IS NOT NULL AS favorite
         FROM photo_index_items i JOIN photo_index_roots r ON
           r.operator_id=i.operator_id AND r.volume=i.volume AND r.root=i.root AND r.state='ready'
         JOIN photo_library_config c ON c.operator_id=r.operator_id AND c.revision=r.revision
         LEFT JOIN photo_favorites f ON f.operator_id=i.operator_id AND f.photo_id=i.id
         WHERE i.operator_id=? AND i.id=? LIMIT 1",
    )
    .bind(actor)
    .bind(id)
    .fetch_optional(&photos.db)
    .await
    .map_err(database_error)?;
    if let Some(photo) = photo
        && visible(drives, actor, &photo).await
    {
        return Ok(Some(photo));
    }
    Ok(None)
}

pub(crate) async fn require_visible_photo<A>(photos: &Photos<A>, actor: &str, id: &str) -> Api<()> {
    current(photos, actor, id)
        .await?
        .map(|_| ())
        .ok_or(ApiError(StatusCode::NOT_FOUND))
}

pub(crate) async fn favorite<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<StatusCode> {
    let actor = photos.drive.operator(&headers).await?;
    require_visible_photo(&photos, &actor, &id).await?;
    photos.drive.operator(&headers).await?;
    sqlx::query("INSERT OR IGNORE INTO photo_favorites(operator_id,photo_id) VALUES(?,?)")
        .bind(&actor)
        .bind(&id)
        .execute(&photos.db)
        .await
        .map_err(database_error)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn unfavorite<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<StatusCode> {
    let actor = photos.drive.operator(&headers).await?;
    if !valid_id(&id) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    sqlx::query("DELETE FROM photo_favorites WHERE operator_id=? AND photo_id=?")
        .bind(&actor)
        .bind(&id)
        .execute(&photos.db)
        .await
        .map_err(database_error)?;
    Ok(StatusCode::NO_CONTENT)
}
