use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use cap_std::fs::Dir;
use sqlx::SqlitePool;

use crate::{
    Drives, MAX_LIST_ENTRIES,
    error::{Api, fs_error},
    operations::{Trash, purge_entry},
    paths::{identifier, read_json},
};

const MAX_PURGES_PER_WORKSPACE: usize = 32;

/// Reclaim only opted-in trash using the same private workspace and write permits as the API.
pub async fn run_trash_retention(drives: Drives, db: SqlitePool) {
    let policies: Vec<_> = drives.trash_policies().collect();
    if policies.is_empty() {
        return;
    }
    loop {
        if let Err(error) = sweep(&drives, &db, &policies).await {
            tracing::warn!(%error, "Drive trash retention sweep failed");
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

async fn sweep(
    drives: &Drives,
    db: &SqlitePool,
    policies: &[(&str, u16)],
) -> Result<(), sqlx::Error> {
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return Ok(());
    };
    let mut after = String::new();
    loop {
        let actors: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM operators WHERE id>? AND disabled_at IS NULL ORDER BY id LIMIT 32",
        )
        .bind(&after)
        .fetch_all(db)
        .await?;
        if actors.is_empty() {
            break;
        }
        for actor in actors {
            after = actor.clone();
            if !identifier(&actor).is_ok_and(|id| id == actor) {
                continue;
            }
            for &(volume, days) in policies {
                let Ok(drive) = drives.select(&actor, Some(volume)) else {
                    continue;
                };
                let Some(cutoff) = now.as_secs().checked_sub(u64::from(days) * 86400) else {
                    continue;
                };
                match drive
                    .work_existing(actor.clone(), move |workspace| {
                        expire(&workspace.trash()?, cutoff)
                    })
                    .await
                {
                    Ok(purged) if purged > 0 => {
                        tracing::info!(%actor, volume, purged, "Expired Drive Recycle Bin entries");
                    }
                    Ok(_) => {}
                    Err(error) if error.0 == StatusCode::NOT_FOUND => {}
                    Err(error) => {
                        tracing::warn!(volume, status = %error.0, "Drive trash retention skipped workspace")
                    }
                }
            }
        }
    }
    Ok(())
}

fn expire(trash: &Dir, cutoff: u64) -> Api<usize> {
    let mut attempts = 0;
    let mut purged = 0;
    for entry in trash.entries().map_err(fs_error)?.take(MAX_LIST_ENTRIES) {
        let entry = entry.map_err(fs_error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !identifier(id).is_ok_and(|canonical| id == canonical) {
            continue;
        }
        let Ok(record) = read_json::<Trash>(trash, &name) else {
            continue;
        };
        if record.id != id || record.deleted_at.is_none_or(|at| at > cutoff) {
            continue;
        }
        attempts += 1;
        match purge_entry(trash, id) {
            Ok(()) => purged += 1,
            Err(error) => {
                tracing::warn!(status = %error.0, "Drive trash retention could not purge an entry")
            }
        }
        if attempts >= MAX_PURGES_PER_WORKSPACE {
            break;
        }
    }
    Ok(purged)
}
