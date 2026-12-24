//! Runs against a real database with a stand-in for what the actions do.

use super::*;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Fake {
    ran: Arc<Mutex<Vec<String>>>,
    fails: Arc<Mutex<bool>>,
    slow: Arc<Mutex<bool>>,
    trouble: Arc<Mutex<usize>>,
    told: Arc<Mutex<Vec<String>>>,
    facts: Arc<Mutex<Vec<rules::Fact>>>,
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
    async fn tell(&self, _: &str, kind: &'static str, text: &str) {
        if kind.ends_with(".failed") {
            *self.trouble.lock().unwrap() += 1;
        }
        self.told.lock().unwrap().push(format!("{kind} {text}"));
    }
    async fn facts(&self) -> Reply<Vec<rules::Fact>> {
        Ok(self.facts.lock().unwrap().clone())
    }
    async fn news(&self, _: Option<i64>) -> Reply<(i64, Vec<rules::News>)> {
        Ok((0, Vec::new()))
    }
    async fn past(&self, _: &str, _: &rules::Fact) -> Reply<Option<Vec<rules::Past>>> {
        Ok(None)
    }
    async fn reported(&self, _: &str) -> Reply<Option<Vec<(i64, String)>>> {
        Ok(None)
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
        watch: Default::default(),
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

// ---- Rules ----

use rules::{Fact, Hit, News, Past, Rule, Watch, would_have};

fn rule(change: Value) -> Rule {
    let mut all = json!({"trigger":"server.empty","minutes":60,"then":{"action":"server.stop"}});
    all.as_object_mut()
        .unwrap()
        .extend(change.as_object().unwrap().clone());
    serde_json::from_value(all).unwrap()
}
fn server(state: &str, players: u64) -> Fact {
    Fact {
        kind: "server",
        target: "game",
        id: "a".into(),
        name: "Deep".into(),
        machine_id: "m".into(),
        state: state.into(),
        players: Some(players),
        ..Default::default()
    }
}
fn at(minute: i64) -> chrono::DateTime<Utc> {
    chrono::DateTime::from_timestamp(1_798_000_000 + minute * 60, 0).unwrap()
}
fn texts(hits: Vec<Hit>) -> Vec<String> {
    hits.into_iter().map(|h| h.happened).collect()
}

#[test]
fn a_lasting_state_counts_once_until_it_ends() {
    let rules = [("r".to_owned(), rule(json!({})))];
    let mut w = Watch::default();
    let mut look = |state, players, minute| {
        texts(w.look(&rules, vec![server(state, players)], &[], at(minute)))
    };
    assert!(look("running", 0, 0).is_empty());
    assert!(look("running", 0, 59).is_empty());
    assert_eq!(
        look("running", 0, 60),
        ["Nobody played on Deep for an hour"]
    );
    assert!(look("running", 0, 500).is_empty(), "once is enough");
    assert!(look("running", 2, 501).is_empty());
    assert!(look("running", 0, 502).is_empty(), "the time starts again");
    assert_eq!(look("running", 0, 562).len(), 1);
    assert!(look("stopped", 0, 563).is_empty());
}

#[test]
fn events_need_a_before_and_respect_the_pause() {
    let rules = [(
        "r".to_owned(),
        rule(json!({"trigger":"server.crashed","pause_minutes":15})),
    )];
    let mut w = Watch::default();
    let mut look = |state, minute| texts(w.look(&rules, vec![server(state, 0)], &[], at(minute)));
    assert!(
        look("crashed", 0).is_empty(),
        "it was so before Jadro looked"
    );
    assert!(look("running", 1).is_empty());
    assert_eq!(look("crashed", 2), ["Deep crashed"]);
    assert!(look("running", 3).is_empty());
    assert!(look("crashed", 4).is_empty(), "still resting");
    look("running", 5);
    assert_eq!(look("crashed", 20).len(), 1);
}

#[test]
fn a_rule_does_not_react_to_its_own_work() {
    let rules = [(
        "r".to_owned(),
        rule(
            json!({"trigger":"server.stopped","then":{"action":"server.start"},"pause_minutes":5}),
        ),
    )];
    let mut w = Watch::default();
    w.look(&rules, vec![server("running", 0)], &[], at(0));
    assert_eq!(
        w.look(&rules, vec![server("stopped", 0)], &[], at(1)).len(),
        1
    );
    w.look(&rules, vec![server("running", 0)], &[], at(8));
    w.acted("r", "a", at(8).timestamp());
    assert!(
        w.look(&rules, vec![server("stopped", 0)], &[], at(9))
            .is_empty()
    );
    w.look(&rules, vec![server("running", 0)], &[], at(20));
    assert_eq!(
        w.look(&rules, vec![server("stopped", 0)], &[], at(21))
            .len(),
        1
    );
}

#[test]
fn a_lost_connection_is_no_stop_and_no_start() {
    let rules = [
        ("a".to_owned(), rule(json!({"trigger":"server.stopped"}))),
        ("b".to_owned(), rule(json!({"trigger":"server.started"}))),
    ];
    let mut w = Watch::default();
    for (i, state) in [
        "running",
        "unreachable",
        "running",
        "unreachable",
        "stopped",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            w.look(&rules, vec![server(state, 0)], &[], at(i as i64))
                .is_empty(),
            "{state}"
        );
    }
}

#[test]
fn joining_right_after_a_start_counts() {
    let rules = [("r".to_owned(), rule(json!({"trigger":"server.joined"})))];
    let mut w = Watch::default();
    w.look(&rules, vec![server("starting", 0)], &[], at(0));
    assert_eq!(
        texts(w.look(&rules, vec![server("running", 1)], &[], at(1))),
        ["Someone joined Deep (1 person plays)"]
    );
    assert!(
        w.look(&rules, vec![server("running", 0)], &[], at(30))
            .is_empty()
    );
    assert_eq!(
        w.look(&rules, vec![server("running", 1)], &[], at(60))
            .len(),
        1
    );
}

#[test]
fn hours_may_cross_midnight_in_a_persons_zone() {
    let hours = json!({"from":22*60,"to":7*60,"time_zone":"Europe/Oslo"});
    let r = rule(json!({"trigger":"server.memory","limit":90,"minutes":0,"hours":hours}));
    let readings = |clock: &str| {
        let at = chrono::NaiveDateTime::parse_from_str(clock, "%Y-%m-%d %H:%M").unwrap();
        let at = at.and_utc().timestamp();
        would_have(
            &r,
            &[Past {
                at,
                part: String::new(),
                value: 95.0,
            }],
        )
        .len()
    };
    assert_eq!(readings("2026-12-24 21:30"), 1, "22:30 in Oslo");
    assert_eq!(readings("2026-12-24 05:59"), 1);
    assert_eq!(readings("2026-12-24 06:00"), 0, "07:00 in Oslo");
    assert_eq!(readings("2026-12-24 12:00"), 0);
}

#[test]
fn disks_are_watched_one_by_one_and_reports_by_kind() {
    let rules = [
        (
            "d".to_owned(),
            rule(
                json!({"trigger":"machine.disk","limit":90,"minutes":0,"then":{"action":"notify"}}),
            ),
        ),
        (
            "b".to_owned(),
            rule(json!({"trigger":"backup.failed","then":{"action":"notify"}})),
        ),
    ];
    let fact = Fact {
        kind: "machine",
        id: "m".into(),
        name: "jadro".into(),
        state: "online".into(),
        disks: vec![("/".into(), 50.0), ("/srv/backups".into(), 93.4)],
        ..Default::default()
    };
    let news = [News {
        kind: "backup.failed".into(),
        target: "backup".into(),
        machine_id: "m".into(),
    }];
    let mut w = Watch::default();
    assert_eq!(
        texts(w.look(&rules, vec![fact], &news, at(0))),
        [
            "jadro: /srv/backups is 93 % full",
            "The nightly backup fails (backup)"
        ]
    );
}

#[test]
fn the_dry_run_counts_like_the_real_one() {
    let r = rule(json!({"minutes":10,"pause_minutes":5}));
    let past: Vec<Past> = [
        (0, 0),
        (5, 0),
        (10, 0),
        (15, 0),
        (20, 1),
        (25, 0),
        (34, 0),
        (35, 0),
        (100, 0),
        (105, 0),
    ]
    .into_iter()
    .map(|(m, players)| Past {
        at: at(m).timestamp(),
        part: String::new(),
        value: f64::from(players),
    })
    .collect();
    let minutes: Vec<_> = would_have(&r, &past)
        .into_iter()
        .map(|t| (t - at(0).timestamp()) / 60)
        .collect();
    assert_eq!(minutes, [10, 35], "a gap in the readings starts over");
}

async fn with_rule(t: &Tasks<Fake>, change: Value) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let r = t.check_rule(rule(change), None).await.unwrap();
    sqlx::query("INSERT INTO rules(id,name,enabled,document) VALUES(?,'Rule',1,?)")
        .bind(&id)
        .bind(serde_json::to_string(&r).unwrap())
        .execute(&t.db)
        .await
        .unwrap();
    id
}
async fn state(t: &Tasks<Fake>, new: Fact) {
    *t.host.facts.lock().unwrap() = vec![new];
    t.react(&[]).await.unwrap();
}
async fn rule_runs(t: &Tasks<Fake>) -> Vec<(String, String, String)> {
    for _ in 0..200 {
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT state,action,target FROM rule_runs ORDER BY id")
                .fetch_all(&t.db)
                .await
                .unwrap();
        if rows.iter().all(|r| r.0 != "running") {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("a rule doesn't end");
}

#[tokio::test]
async fn a_rule_acts_on_the_server_it_is_about() {
    let t = tasks().await;
    with_rule(
        &t,
        json!({"trigger":"server.crashed","then":{"action":"server.restart"}}),
    )
    .await;
    state(&t, server("running", 0)).await;
    state(&t, server("crashed", 0)).await;
    assert_eq!(
        rule_runs(&t).await,
        [("succeeded".into(), "game.restart".into(), "a".into())]
    );
    assert_eq!(
        *t.host.ran.lock().unwrap(),
        [r#"game.restart a {"warn_minutes":0}"#]
    );
}

#[tokio::test]
async fn a_rule_that_asks_waits_and_does_nothing_twice() {
    let t = tasks().await;
    with_rule(
        &t,
        json!({"trigger":"server.crashed","approve":true,"pause_minutes":5}),
    )
    .await;
    state(&t, server("running", 0)).await;
    state(&t, server("crashed", 0)).await;
    assert_eq!(rule_runs(&t).await[0].0, "waiting");
    assert!(t.host.ran.lock().unwrap().is_empty());
    assert_eq!(
        *t.host.told.lock().unwrap(),
        ["rule.waiting Rule: Deep crashed"]
    );
    sqlx::query("UPDATE rule_runs SET at=at-4000")
        .execute(&t.db)
        .await
        .unwrap();
    t.react(&[]).await.unwrap();
    assert_eq!(rule_runs(&t).await[0].0, "expired");
}

#[tokio::test]
async fn three_failures_switch_a_rule_off() {
    let t = tasks().await;
    let id = with_rule(&t, json!({"trigger":"server.crashed","pause_minutes":5})).await;
    *t.host.fails.lock().unwrap() = true;
    for _ in 0..4 {
        lock(&t.watch).forget(&id);
        state(&t, server("running", 0)).await;
        state(&t, server("crashed", 0)).await;
        rule_runs(&t).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(rule_runs(&t).await.len(), 3);
    assert_eq!(*t.host.trouble.lock().unwrap(), 1);
    assert!(!t.stored_rules().await.unwrap()[0].enabled);
}

#[tokio::test]
async fn rules_that_cant_work_are_refused() {
    let t = tasks().await;
    *t.host.facts.lock().unwrap() = vec![server("running", 0)];
    for change in [
        json!({"trigger":"moon.full"}),
        json!({"subject":"nobody"}),
        json!({"minutes":2000}),
        json!({"pause_minutes":1}),
        json!({"trigger":"server.memory","limit":101}),
        json!({"then":{"action":"shell.run"}}),
        json!({"then":{"action":"game.stop","target":"nobody"}}),
        json!({"then":{"action":"game.command","target":"v","input":{"command":"x"}}}),
        json!({"trigger":"machine.offline","then":{"action":"server.stop"}}),
        json!({"hours":{"from":60,"to":60,"time_zone":"Europe/Oslo"}}),
        json!({"hours":{"from":60,"to":90,"time_zone":"Mars"}}),
    ] {
        assert!(
            t.check_rule(rule(change.clone()), None).await.is_err(),
            "{change}"
        );
    }
    let kept = t
        .check_rule(rule(json!({"subject":"a","limit":5})), None)
        .await
        .unwrap();
    assert_eq!(
        (kept.subject_name.as_deref(), kept.limit),
        (Some("Deep"), None)
    );
}

#[tokio::test]
async fn a_restart_does_not_end_the_rest() {
    let t = tasks().await;
    let full = || Fact {
        kind: "machine",
        id: "m".into(),
        name: "jadro".into(),
        state: "online".into(),
        disks: vec![("/".into(), 95.0)],
        ..Default::default()
    };
    let disk = json!({"trigger":"machine.disk","limit":90,"minutes":0,"then":{"action":"notify"},"pause_minutes":1440});
    with_rule(&t, disk).await;
    state(&t, full()).await;
    assert_eq!(rule_runs(&t).await.len(), 1);
    *lock(&t.watch) = Watch::default();
    t.recall().await.unwrap();
    state(&t, full()).await;
    assert_eq!(rule_runs(&t).await.len(), 1);
}
