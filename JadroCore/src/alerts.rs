//! Warnings about what fails silently: backups that failed or stopped running, and disks that
//! are filling up or wearing out. Each problem is reported once, and once more when it is over.

use crate::{Core, background::notify};
use jadro_backup::{Runs, last_runs};
use serde_json::Value;
use std::time::Duration;

/// A subject's state now, and what to say if that is news.
#[derive(Debug, PartialEq)]
struct Finding {
    subject: String,
    state: String,
    /// Kind and target; `None` for a state that is only remembered.
    news: Option<(&'static str, String)>,
}

fn finding(subject: &str, state: &str, news: Option<(&'static str, String)>) -> Finding {
    Finding {
        subject: subject.into(),
        state: state.into(),
        news,
    }
}

const GB: f64 = 1e9;

/// `before` is the last remembered state of a subject.
fn disks(sample: &Value, before: impl Fn(&str) -> Option<String>) -> Vec<Finding> {
    let mut found = Vec::new();
    for disk in sample["disks"].as_array().into_iter().flatten() {
        let mount = disk["mount"].as_str().unwrap_or_default();
        let total = disk["total_bytes"].as_f64().unwrap_or_default();
        let free = disk["available_bytes"].as_f64().unwrap_or_default();
        // Boot partitions and packaged apps are small and full by design.
        if total < 8.0 * GB || ["/boot", "/snap"].iter().any(|p| mount.starts_with(p)) {
            continue;
        }
        let subject = format!("space:{mount}");
        let full = before(&subject).as_deref() == Some("full");
        // Freeing a little isn't the end of it, so the two limits differ.
        if free < total * 0.05 && free < 50.0 * GB {
            found.push(finding(&subject, "full", Some(("disk.full", mount.into()))));
        } else if !full || free > total * 0.08 || free > 60.0 * GB {
            found.push(finding(&subject, "ok", None));
        }
    }
    for disk in sample["smart_disks"].as_array().into_iter().flatten() {
        let label = disk["label"].as_str().unwrap_or_default();
        let subject = format!("health:{label}");
        let errors = disk["media_errors"].as_u64().unwrap_or(0);
        if disk["passed"] == false {
            found.push(finding(
                &subject,
                "failing",
                Some(("disk.failing", label.into())),
            ));
            continue;
        }
        let known = before(&subject).and_then(|s| s.strip_prefix("errors ")?.parse::<u64>().ok());
        // Old errors that don't grow are remembered, not reported.
        let news = known
            .is_some_and(|known| errors > known)
            .then(|| ("disk.errors", label.to_owned()));
        found.push(finding(&subject, &format!("errors {errors}"), news));
    }
    found
}

/// `kinds` are the names for failed, overdue and working again.
fn backups(subject: &str, kinds: [&'static str; 3], runs: &Runs, now: u64) -> Option<Finding> {
    let late = runs.finished_at.is_some_and(|at| now > at + runs.allowance);
    Some(match runs.failed.as_deref() {
        // The time makes a second failure news again.
        Some(phase) => finding(
            subject,
            &format!("failed {}", runs.finished_at.unwrap_or_default()),
            Some((kinds[0], phase.into())),
        ),
        None if runs.never || (runs.running && !late) => return None,
        None if late => finding(
            subject,
            "overdue",
            Some((kinds[1], runs.finished_at.unwrap_or_default().to_string())),
        ),
        None => finding(subject, "ok", Some((kinds[2], String::new()))),
    })
}

async fn report(core: &Core, machine: &str, found: Vec<Finding>) -> Result<(), sqlx::Error> {
    let mut tx = core.db.begin_with("BEGIN IMMEDIATE").await?;
    let mut events = Vec::new();
    for f in found {
        let before: Option<String> =
            sqlx::query_scalar("SELECT state FROM alert_states WHERE machine_id=? AND subject=?")
                .bind(machine)
                .bind(&f.subject)
                .fetch_optional(&mut *tx)
                .await?;
        if before.as_ref() == Some(&f.state) {
            continue;
        }
        sqlx::query("INSERT INTO alert_states(machine_id,subject,state) VALUES(?,?,?) ON CONFLICT(machine_id,subject) DO UPDATE SET state=excluded.state")
            .bind(machine).bind(&f.subject).bind(&f.state).execute(&mut *tx).await?;
        let Some((kind, target)) = f.news else {
            continue;
        };
        // "Working again" is only news after a problem.
        if f.state == "ok" && before.is_none() {
            continue;
        }
        events.push(notify(&mut tx, machine, kind, &target).await?);
    }
    tx.commit().await?;
    for event in events {
        core.emit(machine, "notification.created", event);
    }
    Ok(())
}

/// The machine Core runs on: the one with its name, or the first there was.
pub(super) async fn own_machine(db: &sqlx::SqlitePool) -> Result<Option<String>, sqlx::Error> {
    let host = tokio::fs::read_to_string("/etc/hostname")
        .await
        .unwrap_or_default();
    sqlx::query_scalar(
        "SELECT id FROM machines WHERE revoked_at IS NULL ORDER BY name=? DESC, rowid LIMIT 1",
    )
    .bind(host.trim())
    .fetch_optional(db)
    .await
}

async fn check(core: &Core) -> Result<(), sqlx::Error> {
    let machines: Vec<(String, String)> =
        sqlx::query_as("SELECT id,name FROM machines WHERE revoked_at IS NULL ORDER BY rowid")
            .fetch_all(&core.db)
            .await?;
    for (machine, _) in &machines {
        let sample: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM samples WHERE machine_id=? AND recorded_at>unixepoch()-900 ORDER BY id DESC LIMIT 1",
        )
        .bind(machine)
        .fetch_optional(&core.db)
        .await?;
        let Some(sample) = sample.and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
            continue;
        };
        let known: Vec<(String, String)> =
            sqlx::query_as("SELECT subject,state FROM alert_states WHERE machine_id=?")
                .bind(machine)
                .fetch_all(&core.db)
                .await?;
        let before = |subject: &str| {
            known
                .iter()
                .find(|(s, _)| s == subject)
                .map(|(_, state)| state.clone())
        };
        report(core, machine, disks(&sample, before)).await?;
    }
    // Backups belong to the machine Core runs on.
    let Some(machine) = &own_machine(&core.db).await? else {
        return Ok(());
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let [nightly, offsite] = last_runs().await;
    let mut found = Vec::new();
    if let Some(runs) = nightly {
        found.extend(backups(
            "backup",
            ["backup.failed", "backup.overdue", "backup.recovered"],
            &runs,
            now,
        ));
    }
    if let Some(runs) = offsite {
        found.extend(backups(
            "offsite",
            ["offsite.failed", "offsite.overdue", "offsite.recovered"],
            &runs,
            now,
        ));
    }
    report(core, machine, found).await
}

pub(super) async fn watch(core: Core) {
    let mut interval = tokio::time::interval(Duration::from_secs(120));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Readings and a running backup need a moment after a start.
    tokio::time::sleep(Duration::from_secs(20)).await;
    loop {
        interval.tick().await;
        if let Err(error) = check(&core).await {
            tracing::error!(%error, "checking backups and disks failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn space(free: f64) -> Value {
        json!({"disks":[
            {"mount":"/srv","total_bytes":1000.0*GB,"available_bytes":free*GB},
            {"mount":"/boot/efi","total_bytes":1.0*GB,"available_bytes":0.0},
            {"mount":"/snap/core/1","total_bytes":9.0*GB,"available_bytes":0.0}]})
    }

    #[test]
    fn a_disk_is_full_until_there_is_real_room_again() {
        let state = |free, before: Option<&str>| {
            let found = disks(&space(free), |_| before.map(Into::into));
            assert!(found.len() <= 1);
            found.first().map(|f| f.state.clone())
        };
        assert_eq!(state(40.0, None).as_deref(), Some("full"));
        assert_eq!(state(55.0, Some("full")), None);
        assert_eq!(state(55.0, None).as_deref(), Some("ok"));
        assert_eq!(state(90.0, Some("full")).as_deref(), Some("ok"));
    }

    #[test]
    fn only_growing_errors_and_failed_checks_are_news() {
        let disk = |passed, errors| json!({"smart_disks":[{"label":"system","passed":passed,"media_errors":errors}]});
        let news = |sample: Value, before: Option<&str>| {
            disks(&sample, |_| before.map(Into::into))[0].news.clone()
        };
        assert_eq!(news(disk(true, 4), None), None);
        assert_eq!(news(disk(true, 4), Some("errors 4")), None);
        assert_eq!(
            news(disk(true, 5), Some("errors 4")).unwrap().0,
            "disk.errors"
        );
        assert_eq!(
            news(disk(false, 0), Some("errors 0")).unwrap().0,
            "disk.failing"
        );
    }

    #[test]
    fn backups_fail_run_late_and_recover() {
        let runs = |failed: Option<&str>, at, never| Runs {
            failed: failed.map(Into::into),
            finished_at: at,
            never,
            running: false,
            allowance: 100,
        };
        let kinds = ["f", "o", "r"];
        let kind = |r: Runs| backups("backup", kinds, &r, 1000).map(|f| f.news.unwrap().0);
        assert_eq!(kind(runs(Some("backup"), Some(950), false)), Some("f"));
        assert_eq!(kind(runs(None, Some(800), false)), Some("o"));
        assert_eq!(kind(runs(None, Some(950), false)), Some("r"));
        assert_eq!(kind(runs(None, None, true)), None);
        // A run under way says nothing yet, unless it never ended.
        let under_way = |at| Runs {
            running: true,
            ..runs(None, Some(at), false)
        };
        assert_eq!(kind(under_way(950)), None);
        assert_eq!(kind(under_way(800)), Some("o"));
    }
}
