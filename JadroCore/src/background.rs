use super::Core;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::time::Duration;

pub(super) async fn notify(
    db: &mut sqlx::SqliteConnection,
    machine: &str,
    kind: &str,
    target: &str,
) -> Result<Value, sqlx::Error> {
    let (id, recorded_at): (i64, i64) = sqlx::query_as(
        "INSERT INTO notifications(machine_id,kind,target) VALUES(?,?,?) RETURNING id,recorded_at",
    )
    .bind(machine)
    .bind(kind)
    .bind(target)
    .fetch_one(db)
    .await?;
    Ok(json!({"id":id,"recorded_at":recorded_at,"kind":kind,"target":target}))
}
async fn check_connections(core: &Core, timeout: i64) -> Result<(), sqlx::Error> {
    let mut tx = core.db.begin_with("BEGIN IMMEDIATE").await?;
    let machines: Vec<String> = sqlx::query_scalar(
        "UPDATE machines SET offline_at=unixepoch()
        WHERE id IN (SELECT id FROM machines WHERE revoked_at IS NULL AND offline_at IS NULL
            AND last_seen < unixepoch()-? LIMIT 100) RETURNING id",
    )
    .bind(timeout)
    .fetch_all(&mut *tx)
    .await?;
    let mut pending = Vec::new();
    for machine in machines {
        let event = notify(&mut tx, &machine, "machine.offline", &machine).await?;
        pending.push((machine, event));
    }
    tx.commit().await?;
    for (machine, event) in pending {
        core.emit(&machine, "notification.created", event);
    }
    Ok(())
}

pub(super) async fn watch_connections(core: Core, timeout: i64) {
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(error) = check_connections(&core, timeout).await {
            tracing::error!(%error, "connectivity check failed");
        }
    }
}

pub(super) async fn maintain(db: SqlitePool, retention_seconds: i64, audit_seconds: i64) {
    let mut interval = tokio::time::interval(Duration::from_secs(300));
    loop {
        interval.tick().await;
        for statement in [
            "DELETE FROM samples WHERE id IN (SELECT id FROM samples WHERE recorded_at < unixepoch()-? LIMIT 10000)",
            "DELETE FROM enrollment WHERE expires_at<unixepoch()",
            "DELETE FROM grants WHERE expires_at<unixepoch()",
            "DELETE FROM sessions WHERE expires_at<unixepoch()",
            "DELETE FROM identity_devices WHERE expires_at<=unixepoch()",
            "DELETE FROM identity_device_invitations WHERE expires_at<=unixepoch()",
            "DELETE FROM live_jobs WHERE updated_at < unixepoch()-? AND state!='running'",
            "DELETE FROM jobs WHERE id IN (SELECT id FROM jobs WHERE updated_at < unixepoch()-? AND state IN ('succeeded','failed') LIMIT 10000)",
            "DELETE FROM drive_copy_jobs WHERE id IN (SELECT id FROM drive_copy_jobs WHERE updated_at < unixepoch()-?
                AND state IN ('succeeded','failed','cancelled','interrupted') LIMIT 10000)",
            "DELETE FROM game_samples WHERE time < unixepoch()-86400",
            "DELETE FROM service_status WHERE last_seen < unixepoch()-?",
            "DELETE FROM notifications WHERE id IN (SELECT id FROM notifications WHERE recorded_at < unixepoch()-? LIMIT 10000)",
            "DELETE FROM audit WHERE id IN (SELECT id FROM audit WHERE at < unixepoch()-? LIMIT 10000)",
        ] {
            let query = sqlx::query(statement);
            let query = if statement.contains('?') {
                query.bind(if statement.starts_with("DELETE FROM audit") {
                    audit_seconds
                } else {
                    retention_seconds
                })
            } else {
                query
            };
            if let Err(error) = query.execute(&db).await {
                tracing::error!(%error,"retention pass failed");
            }
        }
    }
}
