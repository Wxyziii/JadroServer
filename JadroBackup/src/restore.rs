//! Looking into snapshots, and copying files and folders out of them.
//!
//! Core can't read the repository. It leaves a request for a small program that runs as root and
//! shows only the folders the host's administrator listed, then hands over what that program
//! answers. A copy never replaces anything: it waits on the backup disk for a week.

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use jadro_identity::Identity;
use jadro_link::{Fault, Reply};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{path::PathBuf, time::Duration};
use tokio::io::AsyncWriteExt;

const MOST: u64 = 8 << 20;
/// Copies asked for and not finished at once.
const WAITING: usize = 5;

#[derive(Clone)]
struct Desk {
    identity: Identity,
    db: SqlitePool,
    requests: PathBuf,
    answers: PathBuf,
    copies: PathBuf,
}

/// Mounted once the host's administrator has named the folder for copies.
pub fn restore_routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    db: SqlitePool,
) -> Router<S> {
    let Some(copies) = std::env::var_os("JADRO_RESTORED_DIR").map(PathBuf::from) else {
        return Router::new();
    };
    let desk = Desk {
        identity,
        db,
        copies,
        requests: "/var/lib/jadro-backup-requests/restore".into(),
        answers: "/var/lib/jadro-backup-status/restore".into(),
    };
    Router::new()
        .route("/v1/backups/snapshots/{snapshot}/files", get(look))
        .route("/v1/backups/restores", get(list).post(copy))
        .route("/v1/backups/restores/{id}", get(show).delete(forget))
        .route("/v1/backups/restores/{id}/content", get(content))
        .with_state(desk)
}

fn hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The name a copy is saved under.
fn file_name(path: &str, folder: bool) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    let name = if name.is_empty() { "backup" } else { name };
    if folder {
        format!("{name}.tar")
    } else {
        name.to_owned()
    }
}

/// `Content-Disposition` with the real name, whatever letters it has.
fn attachment(name: &str) -> String {
    let encoded: String = name
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("attachment; filename*=UTF-8''{encoded}")
}

impl Desk {
    async fn ask(&self, id: &str, request: &Value) -> Reply<()> {
        let unable = |_| Fault::new(503, "Restoring isn't set up on this server");
        let part = self.requests.join(format!("{id}.part"));
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&part).await.map_err(unable)?;
        file.write_all(request.to_string().as_bytes())
            .await
            .map_err(unable)?;
        file.sync_all().await.map_err(unable)?;
        tokio::fs::rename(&part, self.requests.join(format!("{id}.json")))
            .await
            .map_err(unable)
    }

    async fn answer(&self, id: &str) -> Reply<Option<Value>> {
        let path = self.answers.join(format!("{id}.json"));
        let bytes = crate::read_record(&path, MOST)
            .await
            .map_err(|_| Fault::new(503, "The answer can't be read"))?;
        Ok(bytes.and_then(|b| serde_json::from_slice(&b).ok()))
    }

    fn describe(id: &str, record: &Value) -> Value {
        let path = record["path"].as_str().unwrap_or_default();
        let folder = record["folder"] == true;
        json!({
            "id": id, "snapshot": record["snapshot"], "path": path, "folder": folder,
            "name": file_name(path, folder), "state": record["state"], "detail": record["detail"],
            "files": record["files"], "size_bytes": record["size_bytes"], "done_bytes": record["done_bytes"],
            "verified": record["verified"] == true, "sha256": record["sha256"],
            "asked_at": record["asked_at"], "expires_at": record["expires_at"],
        })
    }

    async fn copies(&self) -> Reply<Vec<Value>> {
        let mut found = Vec::new();
        let Ok(mut files) = tokio::fs::read_dir(&self.answers).await else {
            return Ok(found);
        };
        while let Ok(Some(file)) = files.next_entry().await {
            let name = file.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".json").filter(|id| hex(id, 32)) else {
                continue;
            };
            if let Some(record) = self.answer(id).await?.filter(|r| r["do"] == "copy") {
                found.push(Self::describe(id, &record));
            }
        }
        found.sort_by_key(|c| std::cmp::Reverse(c["asked_at"].as_i64()));
        Ok(found)
    }

    async fn audit(&self, actor: &str, action: &str, target: &str) -> Reply<()> {
        let mut connection = self.db.acquire().await?;
        jadro_database::audit(&mut connection, actor, action, target)
            .await
            .map_err(|_| Fault::internal())
    }
}

#[derive(Deserialize)]
struct Look {
    #[serde(default)]
    path: String,
}

/// A folder of a snapshot; without a path, the folders that can be restored.
async fn look(
    State(desk): State<Desk>,
    Path(snapshot): Path<String>,
    Query(query): Query<Look>,
    headers: HeaderMap,
) -> Reply<Json<Value>> {
    let actor = desk.identity.admin(&headers).await?;
    if !hex(&snapshot, 64) {
        return Err(Fault::missing());
    }
    // People's own files are among them, so looking is written down.
    let place = if query.path.is_empty() {
        "(overview)"
    } else {
        &query.path
    };
    desk.audit(
        &actor,
        "backup.browse",
        &format!("{}: {place}", &snapshot[..8]),
    )
    .await?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    desk.ask(
        &id,
        &json!({"do": "list", "snapshot": snapshot, "path": query.path}),
    )
    .await?;
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Some(mut record) = desk.answer(&id).await? else {
            continue;
        };
        match record["state"].as_str() {
            Some("ready") => {
                return Ok(Json(
                    json!({"items": record["items"].take(), "more": record["more"]}),
                ));
            }
            Some("failed") => {
                let detail = record["detail"].as_str().unwrap_or("That didn't work");
                return Err(Fault::conflict(detail));
            }
            _ => {}
        }
    }
    let _ = tokio::fs::remove_file(desk.requests.join(format!("{id}.json"))).await;
    Err(Fault::new(
        504,
        "The server is busy with a backup or a copy. Try again in a few minutes",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Copy {
    snapshot: String,
    path: String,
}

async fn copy(
    State(desk): State<Desk>,
    headers: HeaderMap,
    Json(wish): Json<Copy>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = desk.identity.admin(&headers).await?;
    if !hex(&wish.snapshot, 64) || !wish.path.starts_with('/') || wish.path.len() > 4096 {
        return Err(Fault::invalid("Choose a file or folder of a snapshot"));
    }
    let open = desk
        .copies()
        .await?
        .iter()
        .filter(|c| c["state"] == "working")
        .count();
    if open >= WAITING {
        return Err(Fault::conflict("Wait for the other copies to finish first"));
    }
    desk.audit(
        &actor,
        "backup.restore",
        &format!("{}: {}", &wish.snapshot[..8], wish.path),
    )
    .await?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    desk.ask(
        &id,
        &json!({"do": "copy", "snapshot": wish.snapshot, "path": wish.path}),
    )
    .await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"id": id}))))
}

async fn list(State(desk): State<Desk>, headers: HeaderMap) -> Reply<Json<Value>> {
    desk.identity.admin(&headers).await?;
    Ok(Json(json!({"items": desk.copies().await?})))
}

async fn found(desk: &Desk, id: &str) -> Reply<Value> {
    if !hex(id, 32) {
        return Err(Fault::missing());
    }
    desk.answer(id)
        .await?
        .filter(|r| r["do"] == "copy")
        .ok_or_else(Fault::missing)
}

async fn show(
    State(desk): State<Desk>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<Json<Value>> {
    desk.identity.admin(&headers).await?;
    let record = found(&desk, &id).await?;
    Ok(Json(Desk::describe(&id, &record)))
}

async fn content(
    State(desk): State<Desk>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<Response> {
    let actor = desk.identity.admin(&headers).await?;
    let record = found(&desk, &id).await?;
    if record["state"] != "ready" {
        return Err(Fault::conflict("The copy isn't ready yet"));
    }
    let gone = |_| Fault::new(410, "The copy is gone. Make a new one");
    let file = tokio::fs::File::open(desk.copies.join(format!("{id}.data")))
        .await
        .map_err(gone)?;
    let length = file.metadata().await.map_err(gone)?.len();
    let path = record["path"].as_str().unwrap_or_default();
    desk.audit(&actor, "backup.download", path).await?;
    let mut answer = Response::new(Body::from_stream(
        tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024),
    ));
    let own = answer.headers_mut();
    own.insert(header::CONTENT_LENGTH, length.into());
    own.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    own.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let name = attachment(&file_name(path, record["folder"] == true));
    if let Ok(name) = HeaderValue::from_str(&name) {
        own.insert(header::CONTENT_DISPOSITION, name);
    }
    Ok(answer)
}

async fn forget(
    State(desk): State<Desk>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = desk.identity.admin(&headers).await?;
    let record = found(&desk, &id).await?;
    if record["state"] == "working" {
        return Err(Fault::conflict("Wait until the copy is finished"));
    }
    desk.audit(
        &actor,
        "backup.restore.delete",
        record["path"].as_str().unwrap_or_default(),
    )
    .await?;
    desk.ask(&id, &json!({"do": "forget"})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_get_their_real_name() {
        assert_eq!(
            file_name("/srv/storage/users/a/Łódź.jpg", false),
            "Łódź.jpg"
        );
        assert_eq!(file_name("/srv/storage/users", true), "users.tar");
        assert_eq!(
            attachment("a b.tar"),
            "attachment; filename*=UTF-8''a%20b.tar"
        );
        assert_eq!(
            attachment("x\"\r\n.txt"),
            "attachment; filename*=UTF-8''x%22%0D%0A.txt"
        );
    }

    #[test]
    fn identifiers_are_plain_hex() {
        assert!(hex(&"a1".repeat(16), 32));
        assert!(!hex(&"A1".repeat(16), 32));
        assert!(!hex("../../etc/passwd", 32));
    }
}
