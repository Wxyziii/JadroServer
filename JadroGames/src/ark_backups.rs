//! Backups of ARK worlds: every six hours while a map runs, each time it stops, and on request.
//! They are kept on Core's own machine, so a world survives the machine that ran it.

use crate::{Games, ark::Map, lock, web::disk};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use jadro_containers::contract::Call;
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use std::{collections::HashSet, path::PathBuf, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const EVERY: i64 = 6 * 3600;
/// A map without any backup gets its first one after this long.
const FIRST: i64 = 30 * 60;
/// A stop right after another backup doesn't make one more.
const RECENT: i64 = 5 * 60;
/// Automatic backups kept: the newest ones, and the last of each day.
const NEWEST: usize = 10;
const DAYS: i64 = 14;
const LARGEST: u64 = 8 << 30;

/// Which automatic backups go, from (id, time) with the newest first.
pub fn surplus(backups: &[(String, i64)], now: i64) -> Vec<String> {
    let mut days = HashSet::new();
    backups
        .iter()
        .enumerate()
        .filter(|(at, (_, time))| {
            let last_of_day = days.insert(time.div_euclid(86400));
            let daily = last_of_day && now - time < DAYS * 86400;
            *at >= NEWEST && !daily
        })
        .map(|(_, (id, _))| id.clone())
        .collect()
}

fn archive_name(map: &Map, id: &str) -> String {
    let time = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    format!("{}_{time}_{id}.tar.gz", map.doc.map)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Held while a map's world is read; a start waits for it.
struct Saving(Games, String);
impl Drop for Saving {
    fn drop(&mut self) {
        lock(&self.0.ark).saving.remove(&self.1);
        self.0.ark_changed(&self.1);
    }
}

impl Games {
    fn ark_backup_folder(&self) -> PathBuf {
        self.root.join("ark-backups")
    }

    /// Where a backup is. Its name starts with the map and the time, for whoever finds it in a
    /// backup of the server; the first ones had only their number.
    async fn ark_backup_file(&self, id: &str) -> Option<PathBuf> {
        let mut files = tokio::fs::read_dir(self.ark_backup_folder()).await.ok()?;
        while let Ok(Some(file)) = files.next_entry().await {
            let name = file.file_name();
            let name = name.to_string_lossy();
            let stem = name.strip_suffix(".tar.gz").unwrap_or_default();
            if stem == id || stem.strip_suffix(id).is_some_and(|s| s.ends_with('_')) {
                return Some(file.path());
            }
        }
        None
    }

    fn claim_world(&self, map: &str) -> Reply<Saving> {
        let mut live = lock(&self.ark);
        if !live.saving.insert(map.to_owned()) {
            return Err(Fault::conflict("The map is being backed up right now"));
        }
        drop(live);
        self.ark_changed(map);
        Ok(Saving(self.clone(), map.to_owned()))
    }

    /// Waits until the map's world isn't being read.
    pub(crate) async fn world_free(&self, map: &str) -> Reply<()> {
        for _ in 0..600 {
            if !lock(&self.ark).saving.contains(map) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(Fault::conflict("The map is still being backed up"))
    }

    pub(crate) async fn back_up_world(&self, map: &Map, reason: &str) -> Reply<String> {
        let _saving = self.claim_world(&map.id)?;
        let mut result = self.copy_world(map, reason).await;
        // The game may have saved in the middle of it.
        if matches!(&result, Err(fault) if fault.status != 404) && self.map_running(map) {
            tokio::time::sleep(Duration::from_secs(20)).await;
            result = self.copy_world(map, reason).await;
        }
        let trouble = match &result {
            Ok(_) => None,
            Err(fault) if fault.status == 404 => Some("There is no world to back up yet".into()),
            Err(fault) => Some(fault.message.clone()),
        };
        lock(&self.ark)
            .backup_trouble
            .insert(map.id.clone(), trouble);
        result
    }

    async fn copy_world(&self, map: &Map, reason: &str) -> Reply<String> {
        if self.map_running(map) {
            self.rcon(map, "SaveWorld").await?;
        }
        let image = self
            .machine_doc(&map.machine)
            .await?
            .image
            .ok_or_else(|| Fault::conflict("Install ARK on this map's machine first"))?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let file = self.ark_backup_folder().join(archive_name(map, &id));
        let part = self.ark_backup_folder().join(format!("{id}.part"));
        tokio::fs::create_dir_all(self.ark_backup_folder())
            .await
            .map_err(disk)?;
        let work = async {
            let call = Call::ArkWorld {
                id: map.id.clone(),
                image,
                restore: None,
            };
            let mut session = self.hub.open(&map.machine, &call).await?;
            session.finish().await?;
            let mut out = tokio::fs::File::create(&part).await.map_err(disk)?;
            let (mut hash, mut size) = (Sha512::new(), 0_u64);
            while let Some(data) = session.next().await? {
                size += data.len() as u64;
                if size > LARGEST {
                    return Err(Fault::new(413, "The world is too large to back up"));
                }
                hash.update(&data);
                out.write_all(&data).await.map_err(disk)?;
            }
            out.sync_all().await.map_err(disk)?;
            Ok((hex::encode(hash.finalize()), size))
        };
        let done = tokio::time::timeout(Duration::from_secs(1800), work)
            .await
            .unwrap_or_else(|_| Err(Fault::new(504, "The machine took too long")));
        let (sha512, size) = match done {
            Ok(done) if done.1 > 0 => done,
            other => {
                let _ = tokio::fs::remove_file(&part).await;
                other?;
                return Err(Fault::new(502, "The machine sent an empty backup"));
            }
        };
        tokio::fs::rename(&part, &file).await.map_err(disk)?;
        self.note_backup(map, &id, size, &sha512, reason).await?;
        Ok(id)
    }

    async fn note_backup(
        &self,
        map: &Map,
        id: &str,
        size: u64,
        sha512: &str,
        reason: &str,
    ) -> Reply<()> {
        sqlx::query("INSERT INTO ark_backups(id,map_id,cluster_id,map,name,size_bytes,sha512,reason) VALUES(?,?,?,?,?,?,?,?)")
            .bind(id)
            .bind(&map.id)
            .bind(&map.cluster)
            .bind(&map.doc.map)
            .bind(&map.name)
            .bind(size as i64)
            .bind(sha512)
            .bind(reason)
            .execute(&self.jobs.db)
            .await?;
        self.tidy_backups(&map.id).await
    }

    /// Takes a world that was copied out of the server's own backup, as one more backup of a map.
    async fn take_restored(&self, map: &Map, restored: &str) -> Reply<String> {
        let folder = std::env::var_os("JADRO_RESTORED_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| Fault::conflict("Restoring isn't set up on this server"))?;
        let from = folder.join(format!("{restored}.data"));
        let mut source = tokio::fs::File::open(&from)
            .await
            .map_err(|_| Fault::missing())?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let part = self.ark_backup_folder().join(format!("{id}.part"));
        tokio::fs::create_dir_all(self.ark_backup_folder())
            .await
            .map_err(disk)?;
        let work = async {
            let mut out = tokio::fs::File::create(&part).await.map_err(disk)?;
            let (mut hash, mut size) = (Sha512::new(), 0_u64);
            let mut buffer = vec![0; 256 * 1024];
            loop {
                let count = source.read(&mut buffer).await.map_err(disk)?;
                if count == 0 {
                    break;
                }
                if size == 0 && !buffer.starts_with(&[0x1f, 0x8b]) {
                    return Err(Fault::invalid("That isn't an ARK world backup"));
                }
                hash.update(&buffer[..count]);
                out.write_all(&buffer[..count]).await.map_err(disk)?;
                size += count as u64;
            }
            out.sync_all().await.map_err(disk)?;
            Ok((hex::encode(hash.finalize()), size))
        };
        let done = work.await;
        let (sha512, size) = match done {
            Ok(done) if done.1 > 0 => done,
            other => {
                let _ = tokio::fs::remove_file(&part).await;
                other?;
                return Err(Fault::invalid("That isn't an ARK world backup"));
            }
        };
        let file = self.ark_backup_folder().join(archive_name(map, &id));
        tokio::fs::rename(&part, &file).await.map_err(disk)?;
        self.note_backup(map, &id, size, &sha512, "manual").await?;
        self.ark_changed(&map.id);
        Ok(id)
    }

    async fn tidy_backups(&self, map: &str) -> Reply<()> {
        let automatic: Vec<(String, i64)> = sqlx::query_as(
            "SELECT id,created_at FROM ark_backups WHERE map_id=? AND reason!='manual' ORDER BY created_at DESC, rowid DESC",
        )
        .bind(map)
        .fetch_all(&self.jobs.db)
        .await?;
        for id in surplus(&automatic, now()) {
            self.drop_backup(&id).await?;
        }
        Ok(())
    }

    async fn drop_backup(&self, id: &str) -> Reply<()> {
        sqlx::query("DELETE FROM ark_backups WHERE id=?")
            .bind(id)
            .execute(&self.jobs.db)
            .await?;
        let Some(file) = self.ark_backup_file(id).await else {
            return Ok(());
        };
        match tokio::fs::remove_file(file).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(disk(error)),
            _ => Ok(()),
        }
    }

    /// Everything kept for a map whose world is deleted for good.
    pub(crate) async fn drop_backups(&self, map: &str) -> Reply<()> {
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM ark_backups WHERE map_id=?")
            .bind(map)
            .fetch_all(&self.jobs.db)
            .await?;
        for id in ids {
            self.drop_backup(&id).await?;
        }
        Ok(())
    }

    async fn last_backup(&self, map: &str) -> Reply<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT max(created_at) FROM ark_backups WHERE map_id=?")
                .bind(map)
                .fetch_one(&self.jobs.db)
                .await?,
        )
    }

    /// After a map has stopped, in the background.
    pub(crate) fn back_up_stopped(&self, map: Map) {
        let me = self.clone();
        tokio::spawn(async move {
            let last = me.last_backup(&map.id).await.ok().flatten();
            if last.is_none_or(|at| now() - at > RECENT) {
                let _ = me.back_up_world(&map, "stop").await;
            }
        });
    }

    pub(crate) async fn keep_worlds(self) {
        let mut tried = std::collections::HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            for map in self.ark_maps(None).await.unwrap_or_default() {
                if !self.map_running(&map) || self.starting(&map.id).is_some() {
                    continue;
                }
                let since = match self.last_backup(&map.id).await {
                    Ok(Some(last)) => now() - last - EVERY,
                    Ok(None) => self.up_for(&map) - FIRST,
                    Err(_) => continue,
                };
                // A failed one is tried again after half an hour, not every minute.
                if since < 0 || tried.get(&map.id).is_some_and(|at| now() - at < FIRST) {
                    continue;
                }
                tried.insert(map.id.clone(), now());
                if let Err(fault) = self.back_up_world(&map, "schedule").await {
                    tracing::warn!(map = %map.id, error = %fault.message, "couldn't back up an ARK world");
                }
            }
        }
    }

    /// The caller has claimed the map.
    async fn restore_world(&self, map: &Map, id: &str) -> Reply<()> {
        let sha512: String = sqlx::query_scalar("SELECT sha512 FROM ark_backups WHERE id=?")
            .bind(id)
            .fetch_optional(&self.jobs.db)
            .await?
            .ok_or_else(Fault::missing)?;
        // The world as it is now, so this can be undone. A new map has none.
        match self.back_up_world(map, "restore").await {
            Err(fault) if fault.status != 404 => return Err(fault),
            _ => {}
        }
        let image = self
            .machine_doc(&map.machine)
            .await?
            .image
            .ok_or_else(|| Fault::conflict("Install ARK on this map's machine first"))?;
        let gone = || Fault::new(410, "The backup's file is gone");
        let file = self.ark_backup_file(id).await.ok_or_else(gone)?;
        let mut file = tokio::fs::File::open(file).await.map_err(|_| gone())?;
        let call = Call::ArkWorld {
            id: map.id.clone(),
            image,
            restore: Some(sha512),
        };
        let work = async {
            let mut session = self.hub.open(&map.machine, &call).await?;
            let mut buffer = vec![0; 48 * 1024];
            loop {
                match file.read(&mut buffer).await.map_err(disk)? {
                    0 => break,
                    count => session.send(&buffer[..count]).await?,
                }
            }
            session.finish().await?;
            session.collect(4096).await.map(drop)
        };
        tokio::time::timeout(Duration::from_secs(1800), work)
            .await
            .map_err(|_| Fault::new(504, "The machine took too long"))?
    }

    async fn describe_backups(&self, map: &Map) -> Reply<Value> {
        let rows: Vec<(String, String, String, i64, i64, String)> = sqlx::query_as(
            "SELECT id,map_id,name,created_at,size_bytes,reason FROM ark_backups
             WHERE map_id=? OR (cluster_id=? AND map=?) ORDER BY created_at DESC, rowid DESC LIMIT 200",
        )
        .bind(&map.id)
        .bind(&map.cluster)
        .bind(&map.doc.map)
        .fetch_all(&self.jobs.db)
        .await?;
        let items: Vec<Value> = rows
            .into_iter()
            .map(|(id, of, name, at, size, reason)| {
                json!({"id": id, "created_at": at, "size_bytes": size, "reason": reason,
                       "from": (of != map.id).then_some(name)})
            })
            .collect();
        let live = lock(&self.ark);
        Ok(json!({
            "items": items, "working": live.saving.contains(&map.id),
            "detail": live.backup_trouble.get(&map.id).cloned().flatten(),
        }))
    }
}

type Answer = Reply<Json<Value>>;

pub fn routes(router: Router<Games>) -> Router<Games> {
    router
        .route("/v1/games/ark/maps/{id}/backups", get(list).post(make))
        .route("/v1/games/ark/maps/{id}/backups/take", post(take))
        .route(
            "/v1/games/ark/maps/{id}/backups/{backup}",
            axum::routing::delete(remove),
        )
        .route(
            "/v1/games/ark/maps/{id}/backups/{backup}/restore",
            post(restore),
        )
}

async fn list(State(games): State<Games>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    Ok(Json(games.describe_backups(&map).await?))
}

async fn make(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    if games.starting(&id).is_some() {
        return Err(Fault::conflict("Wait until the map has started"));
    }
    if lock(&games.ark).saving.contains(&id) {
        return Err(Fault::conflict("The map is being backed up right now"));
    }
    games.record(&actor, "ark.backup", &id).await?;
    let me = games.clone();
    tokio::spawn(async move {
        let _ = me.back_up_world(&map, "manual").await;
    });
    Ok((StatusCode::ACCEPTED, Json(json!({"working": true}))))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Take {
    /// A copy made with `/v1/backups/restores`.
    restore: String,
}

async fn take(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Take>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    if input.restore.len() != 32 || !input.restore.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Fault::missing());
    }
    let backup = games.take_restored(&map, &input.restore).await?;
    games
        .record(&actor, "ark.backup.take", &format!("{id}: {backup}"))
        .await?;
    Ok((StatusCode::CREATED, Json(json!({"id": backup}))))
}

/// A backup this map may use: its own, or one of the same map in the cluster.
async fn usable(games: &Games, map: &Map, backup: &str) -> Reply<()> {
    let found: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ark_backups WHERE id=? AND (map_id=? OR (cluster_id=? AND map=?))",
    )
    .bind(backup)
    .bind(&map.id)
    .bind(&map.cluster)
    .bind(&map.doc.map)
    .fetch_optional(&games.jobs.db)
    .await?;
    found.map(drop).ok_or_else(Fault::missing)
}

async fn remove(
    State(games): State<Games>,
    Path((id, backup)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    usable(&games, &map, &backup).await?;
    if lock(&games.ark).is_busy(&id) {
        return Err(Fault::conflict("The map is busy; try again in a moment"));
    }
    games.drop_backup(&backup).await?;
    games
        .record(&actor, "ark.backup.delete", &format!("{id}: {backup}"))
        .await?;
    games.ark_changed(&id);
    Ok(StatusCode::NO_CONTENT)
}

async fn restore(
    State(games): State<Games>,
    Path((id, backup)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    usable(&games, &map, &backup).await?;
    if games.map_running(&map) {
        return Err(Fault::conflict("Stop the map first"));
    }
    let busy = games.claim_map(&id, "restoring")?;
    games
        .record(&actor, "ark.restore", &format!("{id}: {backup}"))
        .await?;
    let me = games.clone();
    tokio::spawn(async move {
        let work = async {
            // The backup its stop made may still be on its way.
            me.world_free(&map.id).await?;
            me.restore_world(&map, &backup).await
        };
        let trouble = work
            .await
            .err()
            .map(|f| format!("The backup wasn't restored: {}", f.message));
        let _ = me.change_map(&map.id, |m| m.doc.detail = trouble).await;
        drop(busy);
    });
    Ok((StatusCode::ACCEPTED, Json(json!({"restoring": true}))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_and_one_a_day() {
        let day = 86400;
        let now = 100 * day + 80_000;
        // Four a day for thirty days, newest first.
        let all: Vec<(String, i64)> = (0..120)
            .map(|n| (n.to_string(), now - n * 6 * 3600))
            .collect();
        let gone: HashSet<String> = surplus(&all, now).into_iter().collect();
        let kept: Vec<&(String, i64)> = all.iter().filter(|b| !gone.contains(&b.0)).collect();
        assert!((0..10).all(|n| !gone.contains(&n.to_string())));
        let days: HashSet<i64> = kept.iter().map(|b| b.1 / day).collect();
        assert_eq!(days.len(), 14);
        // The first ten cover part of three days; each other day keeps its last one.
        assert!(kept.len() <= 10 + 14, "{}", kept.len());
        assert!(kept.iter().all(|b| now - b.1 < 14 * day));
    }

    #[test]
    fn a_few_backups_all_stay_however_old() {
        let old: Vec<(String, i64)> = (0..10).map(|n| (n.to_string(), n * 1000)).rev().collect();
        assert!(surplus(&old, 90_000_000).is_empty());
    }
}
