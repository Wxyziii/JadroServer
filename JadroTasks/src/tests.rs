//! Runs against a real database with a stand-in for what the actions do.

use super::*;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Fake {
    ran: Arc<Mutex<Vec<String>>>,
    fails: Arc<Mutex<bool>>,
    slow: Arc<Mutex<bool>>,
    trouble: Arc<Mutex<usize>>,
}

impl Host for Fake {
    async fn targets(&self) -> Reply<Vec<Target>> {
        let game = |id: &str, without| Target {
            kind: "game",
            id: id.into(),
            name: format!("Server {id}"),
            machine_id: "m".into(),
            detail: String::new(),
            without,
        };
        Ok(vec![game("a", vec![]), game("v", vec!["game.command"])])
    }
    async fn name(&self, _: &str, id: &str) -> Reply<Option<String>> {
        Ok((id != "gone").then(|| id.to_owned()))
    }
    async fn run(&self, action: &'static str, target: &str, input: &Value) -> Reply<Outcome> {
        self.ran
            .lock()
            .unwrap()
            .push(format!("{action} {target} {input}"));
        while *self.slow.lock().unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if *self.fails.lock().unwrap() {
            return Err(Fault::conflict("No room"));
        }
        Ok(Outcome::Done)
    }
    async fn others(&self) -> Reply<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn trouble(&self, _: &str, _: &str) {
        *self.trouble.lock().unwrap() += 1;
    }
}

async fn tasks() -> Tasks<Fake> {
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    jadro_database::MIGRATOR.run(&db).await.unwrap();
    Tasks {
        identity: Identity::new(db.clone(), "x".into(), None).unwrap(),
        db,
        host: Fake::default(),
    }
}

fn draft(change: Value) -> Draft {
    let mut all = json!({"name":"Night","action":"game.restart","target":"a","cron":"0 4 * * *","time_zone":"Europe/Oslo"});
    all.as_object_mut()
        .unwrap()
        .extend(change.as_object().unwrap().clone());
    serde_json::from_value(all).unwrap()
}

/// Makes a task due so many seconds ago.
async fn due(tasks: &Tasks<Fake>, id: &str, ago: i64) {
    sqlx::query("UPDATE tasks SET next_at=unixepoch()-? WHERE id=?")
        .bind(ago)
        .bind(id)
        .execute(&tasks.db)
        .await
        .unwrap();
}

async fn runs(tasks: &Tasks<Fake>) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT state,message FROM task_runs ORDER BY id")
        .fetch_all(&tasks.db)
        .await
        .unwrap()
}

async fn settle(tasks: &Tasks<Fake>) {
    for _ in 0..400 {
        if runs(tasks).await.iter().all(|r| r.0 != "running") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("a run doesn't end");
}

#[tokio::test]
async fn a_due_task_runs_once_and_is_planned_again() {
    let t = tasks().await;
    let task = t.save(None, draft(json!({}))).await.unwrap();
    assert!(task.next_at.unwrap() > Utc::now().timestamp());
    t.round().await.unwrap();
    assert!(runs(&t).await.is_empty(), "not yet");
    due(&t, &task.id, 1).await;
    t.round().await.unwrap();
    t.round().await.unwrap();
    settle(&t).await;
    assert_eq!(runs(&t).await, [("succeeded".into(), None)]);
    assert_eq!(
        *t.host.ran.lock().unwrap(),
        [r#"game.restart a {"warn_minutes":0}"#]
    );
    assert_eq!(t.find(&task.id).await.unwrap().next_at, task.next_at);
}

#[tokio::test]
async fn missed_runs_are_skipped_or_made_up_for_once() {
    let t = tasks().await;
    let plain = t.save(None, draft(json!({}))).await.unwrap();
    due(&t, &plain.id, 3 * 86400).await;
    t.round().await.unwrap();
    assert_eq!(runs(&t).await[0].0, "skipped");
    assert!(t.host.ran.lock().unwrap().is_empty());
    let caught = t.save(None, draft(json!({"catch_up":true}))).await.unwrap();
    due(&t, &caught.id, 3 * 86400).await;
    t.round().await.unwrap();
    t.round().await.unwrap();
    settle(&t).await;
    assert_eq!(t.host.ran.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_task_never_overlaps_itself() {
    let t = tasks().await;
    let task = t.save(None, draft(json!({}))).await.unwrap();
    *t.host.slow.lock().unwrap() = true;
    t.begin(task.clone(), "me", None).await.unwrap();
    assert_eq!(
        t.begin(task.clone(), "me", None).await.unwrap_err().status,
        409
    );
    due(&t, &task.id, 1).await;
    t.round().await.unwrap();
    *t.host.slow.lock().unwrap() = false;
    settle(&t).await;
    let states: Vec<_> = runs(&t).await.into_iter().map(|r| r.0).collect();
    assert_eq!(states, ["succeeded", "skipped"]);
}

#[tokio::test]
async fn three_failures_in_a_row_are_reported_once() {
    let t = tasks().await;
    let task = t.save(None, draft(json!({}))).await.unwrap();
    *t.host.fails.lock().unwrap() = true;
    for _ in 0..4 {
        t.begin(task.clone(), "me", None).await.unwrap();
        settle(&t).await;
        // The count follows the run's end.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*t.host.trouble.lock().unwrap(), 1);
    assert_eq!(runs(&t).await[0], ("failed".into(), Some("No room".into())));
    *t.host.fails.lock().unwrap() = false;
    t.begin(task.clone(), "me", None).await.unwrap();
    settle(&t).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(t.find(&task.id).await.unwrap().failures, 0);
}

#[tokio::test]
async fn a_restart_closes_what_was_running() {
    let t = tasks().await;
    let task = t.save(None, draft(json!({}))).await.unwrap();
    sqlx::query("INSERT INTO task_runs(task_id,actor,state) VALUES(?,'schedule','running')")
        .bind(&task.id)
        .execute(&t.db)
        .await
        .unwrap();
    let keeper = tokio::spawn(t.clone().keep());
    settle(&t).await;
    keeper.abort();
    assert_eq!(runs(&t).await[0].0, "failed");
}

#[tokio::test]
async fn what_cant_work_is_refused() {
    let t = tasks().await;
    for change in [
        json!({"name":" "}),
        json!({"action":"shell.run"}),
        json!({"target":"nobody"}),
        json!({"cron":"0 25 * * *"}),
        json!({"cron":"0 0 31 2 *"}),
        json!({"time_zone":"Mars"}),
        json!({"action":"game.command","target":"v","input":{"command":"x"}}),
    ] {
        assert!(
            t.save(None, draft(change.clone())).await.is_err(),
            "{change}"
        );
    }
    let task = t.save(None, draft(json!({}))).await.unwrap();
    let old = t.save(Some(&task.id), draft(json!({"revision":7}))).await;
    assert_eq!(old.unwrap_err().status, 409);
    let off = t
        .save(Some(&task.id), draft(json!({"revision":1,"enabled":false})))
        .await
        .unwrap();
    assert_eq!((off.next_at, off.revision), (None, 2));
}

#[tokio::test]
async fn deleting_takes_the_history_along() {
    let t = tasks().await;
    let task = t.save(None, draft(json!({}))).await.unwrap();
    t.begin(task.clone(), "me", None).await.unwrap();
    settle(&t).await;
    sqlx::query("PRAGMA foreign_keys=ON")
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM tasks")
        .execute(&t.db)
        .await
        .unwrap();
    assert!(runs(&t).await.is_empty());
}
