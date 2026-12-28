//! Scheduled tasks: typed actions that Core runs by itself at set times, and what became of them.
//!
//! An action comes from the list below and names its target. None takes a program or a command line
//! for the host. What an action does is up to the [`Host`], which Core implements.

pub mod cron;
mod rule_routes;
pub mod rules;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chrono::Utc;
use chrono_tz::Tz;
use cron::Cron;
use jadro_database::audit;
use jadro_identity::Identity;
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// Later than this, a run counts as missed.
const LATE: i64 = 120;
/// How many runs of each task are kept.
const KEEP: i64 = 100;
/// So many failures in a row are worth a notification.
const TROUBLE: i64 = 3;

#[derive(Debug, Serialize)]
pub struct Field {
    pub id: &'static str,
    pub title: &'static str,
    /// `text` or `minutes`.
    pub kind: &'static str,
    pub most: usize,
}

#[derive(Debug, Serialize)]
pub struct Action {
    pub id: &'static str,
    pub title: &'static str,
    /// What it acts on: `game`, `ark`, `container`, `project`, `service`, `backup` or
    /// `media`.
    pub target: &'static str,
    pub fields: &'static [Field],
}

const WARN: &[Field] = &[Field {
    id: "warn_minutes",
    title: "Warn players before",
    kind: "minutes",
    most: 60,
}];
const COMMAND: &[Field] = &[Field {
    id: "command",
    title: "Command",
    kind: "text",
    most: 1000,
}];

const fn action(
    id: &'static str,
    title: &'static str,
    target: &'static str,
    fields: &'static [Field],
) -> Action {
    Action {
        id,
        title,
        target,
        fields,
    }
}

/// Everything that can be scheduled.
pub const ACTIONS: &[Action] = &[
    action("game.start", "Start", "game", &[]),
    action("game.stop", "Stop", "game", WARN),
    action("game.restart", "Restart", "game", WARN),
    action("game.backup", "Back Up", "game", &[]),
    action("game.command", "Send a Command", "game", COMMAND),
    action("ark.start", "Start", "ark", &[]),
    action("ark.stop", "Stop", "ark", WARN),
    action("ark.restart", "Restart", "ark", WARN),
    action("ark.backup", "Back Up", "ark", &[]),
    action("container.start", "Start", "container", &[]),
    action("container.stop", "Stop", "container", &[]),
    action("container.restart", "Restart", "container", &[]),
    action("project.up", "Start", "project", &[]),
    action("project.down", "Stop", "project", &[]),
    action("project.restart", "Restart", "project", &[]),
    action("project.update", "Update Images and Start", "project", &[]),
    action("service.start", "Start", "service", &[]),
    action("service.stop", "Stop", "service", &[]),
    action("service.restart", "Restart", "service", &[]),
    action("backup.run", "Run the Nightly Backup Now", "backup", &[]),
    action("media.scan", "Look for New Titles", "media", &[]),
];

pub fn find_action(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.id == id)
}

/// Something an action can be scheduled for.
#[derive(Clone, Debug, Serialize)]
pub struct Target {
    pub kind: &'static str,
    pub id: String,
    pub name: String,
    pub machine_id: String,
    /// More about it, such as the game.
    pub detail: String,
    /// Actions of its kind that it can't do.
    pub without: Vec<&'static str>,
}

/// How a run ended that didn't fail.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// There was nothing to do, and why.
    Skipped(String),
}

pub trait Host: Clone + Send + Sync + 'static {
    /// What can be scheduled now. Machines that don't answer are left out.
    fn targets(&self) -> impl Future<Output = Reply<Vec<Target>>> + Send;
    /// The target's name today; `None` once it is gone. `Err` if nobody can tell now.
    fn name(&self, kind: &str, id: &str) -> impl Future<Output = Reply<Option<String>>> + Send;
    fn run(
        &self,
        action: &'static str,
        target: &str,
        input: &Value,
    ) -> impl Future<Output = Reply<Outcome>> + Send;
    /// Schedules that are kept elsewhere, as items for the list.
    fn others(&self) -> impl Future<Output = Reply<Vec<Value>>> + Send;
    /// Reports something about a machine, as a notification.
    fn tell(
        &self,
        machine: &str,
        kind: &'static str,
        text: &str,
    ) -> impl Future<Output = ()> + Send;
    /// Every server and machine as it is now.
    fn facts(&self) -> impl Future<Output = Reply<Vec<rules::Fact>>> + Send;
    /// What was reported after a record, and the last record there is.
    fn news(
        &self,
        after: Option<i64>,
    ) -> impl Future<Output = Reply<(i64, Vec<rules::News>)>> + Send;
    /// Earlier readings for a lasting state, oldest first; `None` if there are none kept.
    fn past(
        &self,
        trigger: &str,
        fact: &rules::Fact,
    ) -> impl Future<Output = Reply<Option<Vec<rules::Past>>>> + Send;
    /// When something was reported lately, and about what; `None` for what isn't recorded.
    fn reported(
        &self,
        kind: &str,
    ) -> impl Future<Output = Reply<Option<Vec<(i64, String)>>>> + Send;
}

#[derive(Clone)]
pub struct Tasks<H> {
    pub db: SqlitePool,
    pub identity: Identity,
    pub host: H,
    /// Shared by everything that looks after the rules.
    pub watch: Arc<Mutex<rules::Watch>>,
}

pub(crate) fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, sqlx::FromRow)]
struct Task {
    id: String,
    revision: i64,
    name: String,
    action: String,
    target: String,
    target_name: String,
    machine_id: String,
    input: String,
    cron: String,
    time_zone: String,
    enabled: bool,
    catch_up: bool,
    next_at: Option<i64>,
    failures: i64,
}

#[derive(sqlx::FromRow)]
struct Run {
    id: i64,
    task_id: String,
    actor: String,
    planned_at: Option<i64>,
    started_at: i64,
    finished_at: Option<i64>,
    state: String,
    message: Option<String>,
}

impl Run {
    fn shown(&self) -> Value {
        json!({"id":self.id.to_string(),"actor":self.actor,"planned_at":self.planned_at,"started_at":self.started_at,
            "finished_at":self.finished_at,"state":self.state,"message":self.message})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    /// Of the task that is changed.
    revision: Option<i64>,
    name: String,
    action: String,
    target: String,
    #[serde(default)]
    input: serde_json::Map<String, Value>,
    cron: String,
    time_zone: String,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    catch_up: bool,
}
fn yes() -> bool {
    true
}

/// The input as it is stored, with nothing the action doesn't know.
fn checked(
    action: &Action,
    given: &serde_json::Map<String, Value>,
) -> Reply<serde_json::Map<String, Value>> {
    let mut input = serde_json::Map::new();
    if let Some(key) = given
        .keys()
        .find(|k| !action.fields.iter().any(|f| f.id == *k))
    {
        return Err(Fault::invalid(format!("This action has no “{key}”")));
    }
    for field in action.fields {
        let value = given.get(field.id).filter(|v| !v.is_null());
        if field.kind == "minutes" {
            let minutes = value.map_or(Some(0), Value::as_u64);
            let minutes = minutes
                .filter(|m| *m <= field.most as u64)
                .ok_or_else(|| Fault::invalid("Players can be warned at most an hour before"))?;
            input.insert(field.id.into(), minutes.into());
        } else {
            let text = value.and_then(Value::as_str).unwrap_or_default().trim();
            if text.is_empty() || text.len() > field.most || text.chars().any(char::is_control) {
                return Err(Fault::invalid(format!(
                    "Enter the {}",
                    field.title.to_lowercase()
                )));
            }
            input.insert(field.id.into(), text.into());
        }
    }
    Ok(input)
}

pub fn parse_zone(name: &str) -> Reply<Tz> {
    name.parse()
        .map_err(|_| Fault::invalid(format!("“{name}” isn't a time zone, such as Europe/Oslo")))
}

pub fn parse_cron(text: &str) -> Reply<Cron> {
    Cron::parse(text)
        .ok_or_else(|| Fault::invalid(format!("“{text}” isn't a time Jadro understands")))
}

/// Up to two days of a task's times from now on.
pub fn upcoming(cron: &str, zone: Tz) -> Vec<i64> {
    let now = Utc::now();
    Cron::parse(cron).map_or(Vec::new(), |c| {
        c.upcoming(zone, now, now + chrono::Duration::hours(48), 60)
    })
}

impl Task {
    fn plan(&self) -> Option<(Cron, Tz)> {
        Some((Cron::parse(&self.cron)?, self.time_zone.parse().ok()?))
    }
    fn next(&self) -> Option<i64> {
        let (cron, zone) = self.plan().filter(|_| self.enabled)?;
        cron.next(zone, Utc::now()).map(|t| t.timestamp())
    }
    fn kind(&self) -> &str {
        self.action.split('.').next().unwrap_or_default()
    }
}

/// What a run writes down when the time came: on time, or missed.
#[derive(Debug, PartialEq)]
enum Fate {
    Run,
    Miss,
}
fn fate(planned: i64, now: i64, catch_up: bool) -> Fate {
    if now - planned <= LATE || catch_up {
        Fate::Run
    } else {
        Fate::Miss
    }
}

impl<H: Host> Tasks<H> {
    async fn all(&self) -> Reply<Vec<Task>> {
        Ok(sqlx::query_as("SELECT * FROM tasks ORDER BY name, id")
            .fetch_all(&self.db)
            .await?)
    }
    async fn find(&self, id: &str) -> Reply<Task> {
        sqlx::query_as("SELECT * FROM tasks WHERE id=?")
            .bind(id)
            .fetch_optional(&self.db)
            .await?
            .ok_or_else(Fault::missing)
    }
    async fn record(&self, actor: &str, action: &str, id: &str) -> Reply<()> {
        let mut db = self.db.acquire().await?;
        Ok(audit(&mut db, actor, action, id).await?)
    }

    async fn shown(&self, task: &Task, last: Option<&Run>) -> Value {
        let name = self.host.name(task.kind(), &task.target).await;
        let missing = matches!(name, Ok(None));
        let name = name.ok().flatten();
        let upcoming = match task.plan().filter(|_| task.enabled) {
            Some((_, zone)) => upcoming(&task.cron, zone),
            None => Vec::new(),
        };
        json!({
            "id":task.id,"revision":task.revision,"name":task.name,"action":task.action,
            "target":{"kind":task.kind(),"id":task.target,"name":name.as_ref().unwrap_or(&task.target_name),
                "machine_id":task.machine_id,"missing":missing},
            "input":serde_json::from_str::<Value>(&task.input).unwrap_or_default(),
            "cron":task.cron,"time_zone":task.time_zone,"enabled":task.enabled,"catch_up":task.catch_up,
            "next_at":task.next_at.filter(|_| task.enabled),"upcoming":upcoming,"failures":task.failures,
            "last_run":last.map(Run::shown),"managed_by":null,
        })
    }

    async fn save(&self, id: Option<&str>, draft: Draft) -> Reply<Task> {
        let name = draft.name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(Fault::invalid(
                "Give the task a name of at most 80 characters",
            ));
        }
        let action =
            find_action(&draft.action).ok_or_else(|| Fault::invalid("Choose what to do"))?;
        let input = checked(action, &draft.input)?;
        let (cron, zone) = (parse_cron(&draft.cron)?, parse_zone(&draft.time_zone)?);
        let next = cron.next(zone, Utc::now()).map(|t| t.timestamp());
        if next.is_none() {
            return Err(Fault::invalid("This time never comes"));
        }
        let next = next.filter(|_| draft.enabled);
        let old = match id {
            Some(id) => Some(self.find(id).await?),
            None => None,
        };
        // A target that is out of reach right now may stay, but not be chosen.
        let kept = old
            .as_ref()
            .filter(|o| o.target == draft.target && o.kind() == action.target)
            .map(|o| (o.target_name.clone(), o.machine_id.clone()));
        let found = match self.host.targets().await {
            Ok(all) => all
                .into_iter()
                .find(|t| t.kind == action.target && t.id == draft.target),
            Err(_) => None,
        };
        if found
            .as_ref()
            .is_some_and(|t| t.without.contains(&action.id))
        {
            return Err(Fault::invalid("This can't be done here"));
        }
        let (target_name, machine) = found
            .map(|t| (t.name, t.machine_id))
            .or(kept)
            .ok_or_else(|| Fault::invalid("Choose what the task is for"))?;
        let input = Value::Object(input).to_string();
        let new = uuid::Uuid::new_v4().to_string();
        let id = id.unwrap_or(&new);
        let changed = match &old {
            None => {
                let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks")
                    .fetch_one(&self.db)
                    .await?;
                if count >= 200 {
                    return Err(Fault::conflict("There can be at most 200 tasks"));
                }
                sqlx::query(
                    "INSERT INTO tasks(id,name,action,target,target_name,machine_id,input,cron,time_zone,enabled,catch_up,next_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                )
            }
            Some(_) => sqlx::query(
                "UPDATE tasks SET revision=revision+1,failures=0,id=?,name=?,action=?,target=?,target_name=?,machine_id=?,input=?,cron=?,time_zone=?,enabled=?,catch_up=?,next_at=? WHERE id=? AND revision=?",
            ),
        };
        let changed = changed
            .bind(id)
            .bind(name)
            .bind(action.id)
            .bind(&draft.target)
            .bind(target_name)
            .bind(machine)
            .bind(input)
            .bind(draft.cron.trim())
            .bind(&draft.time_zone)
            .bind(draft.enabled)
            .bind(draft.catch_up)
            .bind(next);
        let changed = match &old {
            Some(old) => changed.bind(&old.id).bind(draft.revision),
            None => changed,
        };
        if changed.execute(&self.db).await?.rows_affected() == 0 {
            return Err(Fault::conflict(
                "The task changed meanwhile. Reload and try again",
            ));
        }
        self.find(id).await
    }

    /// Starts a run and returns it, or says that one is going on.
    async fn begin(&self, task: Task, actor: &str, planned: Option<i64>) -> Reply<i64> {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO task_runs(task_id,actor,planned_at,state) VALUES(?,?,?,'running')
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(&task.id)
        .bind(actor)
        .bind(planned)
        .fetch_optional(&self.db)
        .await?
        .ok_or_else(|| Fault::conflict("The run before is still going on"))?;
        self.record(actor, "tasks.run", &task.id).await?;
        let me = self.clone();
        tokio::spawn(async move {
            // In a task of its own, so that even a defect leaves an answer.
            let work = {
                let (host, task) = (me.host.clone(), task.clone());
                tokio::spawn(async move {
                    let action = find_action(&task.action)
                        .ok_or_else(|| Fault::invalid("Jadro doesn't know this action anymore"))?;
                    let input = serde_json::from_str(&task.input).unwrap_or_default();
                    host.run(action.id, &task.target, &input).await
                })
            };
            let result = work.await.unwrap_or_else(|_| Err(Fault::internal()));
            if let Err(error) = me.end(&task, id, result).await {
                tracing::error!(%error, "cannot store how a task went");
            }
        });
        Ok(id)
    }

    async fn end(&self, task: &Task, run: i64, result: Reply<Outcome>) -> Reply<()> {
        let (state, message) = match result {
            Ok(Outcome::Done) => ("succeeded", None),
            Ok(Outcome::Skipped(why)) => ("skipped", Some(why)),
            Err(fault) => ("failed", Some(fault.message)),
        };
        sqlx::query("UPDATE task_runs SET state=?,message=?,finished_at=unixepoch() WHERE id=?")
            .bind(state)
            .bind(message.map(|m| m.chars().take(1000).collect::<String>()))
            .bind(run)
            .execute(&self.db)
            .await?;
        let failures: Option<i64> = match state {
            "failed" => {
                sqlx::query_scalar(
                    "UPDATE tasks SET failures=failures+1 WHERE id=? RETURNING failures",
                )
                .bind(&task.id)
                .fetch_optional(&self.db)
                .await?
            }
            "succeeded" => {
                sqlx::query("UPDATE tasks SET failures=0 WHERE id=?")
                    .bind(&task.id)
                    .execute(&self.db)
                    .await?;
                None
            }
            _ => None,
        };
        if failures == Some(TROUBLE) {
            self.host
                .tell(&task.machine_id, "task.failed", &task.name)
                .await;
        }
        self.tidy(&task.id).await
    }

    async fn tidy(&self, task: &str) -> Reply<()> {
        sqlx::query("DELETE FROM task_runs WHERE task_id=? AND state!='running' AND id NOT IN (SELECT id FROM task_runs WHERE task_id=? ORDER BY id DESC LIMIT ?)")
            .bind(task).bind(task).bind(KEEP).execute(&self.db).await?;
        Ok(())
    }

    async fn skip(&self, task: &Task, planned: i64, why: &str) -> Reply<()> {
        sqlx::query("INSERT INTO task_runs(task_id,actor,planned_at,finished_at,state,message) VALUES(?,'schedule',?,unixepoch(),'skipped',?)")
            .bind(&task.id).bind(planned).bind(why).execute(&self.db).await?;
        self.tidy(&task.id).await
    }

    async fn round(&self) -> Reply<()> {
        let now = Utc::now().timestamp();
        let due: Vec<Task> =
            sqlx::query_as("SELECT * FROM tasks WHERE enabled=1 AND next_at<=? ORDER BY next_at")
                .bind(now)
                .fetch_all(&self.db)
                .await?;
        for task in due {
            let Some(planned) = task.next_at else {
                continue;
            };
            // Moved on first, so a run that fails to begin isn't tried forever.
            let mine = sqlx::query("UPDATE tasks SET next_at=? WHERE id=? AND next_at=?")
                .bind(task.next())
                .bind(&task.id)
                .bind(planned)
                .execute(&self.db)
                .await?;
            if mine.rows_affected() == 0 {
                continue;
            }
            if fate(planned, now, task.catch_up) == Fate::Miss {
                self.skip(&task, planned, "Jadro was off at that time")
                    .await?;
                continue;
            }
            if let Err(fault) = self.begin(task.clone(), "schedule", Some(planned)).await {
                self.skip(&task, planned, &fault.message).await?;
            }
        }
        Ok(())
    }

    /// Runs what is due, until Core stops.
    pub async fn keep(self) {
        let ended = sqlx::query("UPDATE task_runs SET state='failed',finished_at=unixepoch(),message='Jadro restarted during this run' WHERE state='running'")
            .execute(&self.db).await;
        if let Err(error) = ended {
            tracing::error!(%error, "cannot close interrupted tasks");
        }
        // Agents need a moment to connect after a start.
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            if let Err(error) = self.round().await {
                tracing::error!(%error, "looking for due tasks failed");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    pub fn routes<S: Clone + Send + Sync + 'static>(self) -> Router<S> {
        Router::new()
            .route("/v1/actions", get(actions::<H>))
            .route("/v1/tasks", get(list::<H>).post(create::<H>))
            .route(
                "/v1/tasks/{id}",
                get(show::<H>).put(change::<H>).delete(remove::<H>),
            )
            .route("/v1/tasks/{id}/run", post(run_now::<H>))
            .route("/v1/tasks/{id}/runs", get(runs::<H>))
            .merge(rule_routes::routes())
            .with_state(self)
    }
}

type App<H> = State<Tasks<H>>;
type Answer = Reply<Json<Value>>;

async fn actions<H: Host>(State(tasks): App<H>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let targets = tasks.host.targets().await?;
    Ok(Json(
        json!({"items":ACTIONS,"targets":targets,"time_zone":cron::here().name()}),
    ))
}

async fn list<H: Host>(State(tasks): App<H>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let last: HashMap<String, Run> = sqlx::query_as::<_, Run>(
        "SELECT * FROM task_runs WHERE id IN (SELECT max(id) FROM task_runs GROUP BY task_id)",
    )
    .fetch_all(&tasks.db)
    .await?
    .into_iter()
    .map(|r| (r.task_id.clone(), r))
    .collect();
    let mut items = Vec::new();
    for task in tasks.all().await? {
        items.push(tasks.shown(&task, last.get(&task.id)).await);
    }
    items.extend(tasks.host.others().await?);
    Ok(Json(json!({"items":items,"next_after":null})))
}

async fn answer<H: Host>(tasks: &Tasks<H>, task: &Task) -> Answer {
    let last: Option<Run> =
        sqlx::query_as("SELECT * FROM task_runs WHERE task_id=? ORDER BY id DESC LIMIT 1")
            .bind(&task.id)
            .fetch_optional(&tasks.db)
            .await?;
    Ok(Json(tasks.shown(task, last.as_ref()).await))
}

async fn show<H: Host>(State(tasks): App<H>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    answer(&tasks, &tasks.find(&id).await?).await
}

async fn create<H: Host>(
    State(tasks): App<H>,
    headers: HeaderMap,
    Json(draft): Json<Draft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = tasks.identity.admin(&headers).await?;
    let task = tasks.save(None, draft).await?;
    tasks.record(&actor, "tasks.create", &task.id).await?;
    Ok((StatusCode::CREATED, answer(&tasks, &task).await?))
}

async fn change<H: Host>(
    State(tasks): App<H>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(draft): Json<Draft>,
) -> Answer {
    let actor = tasks.identity.admin(&headers).await?;
    let task = tasks.save(Some(&id), draft).await?;
    tasks.record(&actor, "tasks.edit", &id).await?;
    answer(&tasks, &task).await
}

async fn remove<H: Host>(
    State(tasks): App<H>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<StatusCode> {
    let actor = tasks.identity.admin(&headers).await?;
    let task = tasks.find(&id).await?;
    if query.get("revision").and_then(|r| r.parse().ok()) != Some(task.revision) {
        return Err(Fault::conflict(
            "The task changed meanwhile. Reload and try again",
        ));
    }
    sqlx::query("DELETE FROM tasks WHERE id=?")
        .bind(&id)
        .execute(&tasks.db)
        .await?;
    tasks.record(&actor, "tasks.delete", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn run_now<H: Host>(
    State(tasks): App<H>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = tasks.identity.admin(&headers).await?;
    let task = tasks.find(&id).await?;
    let run = tasks.begin(task, &actor, None).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id":run.to_string(),"state":"running"})),
    ))
}

async fn runs<H: Host>(State(tasks): App<H>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    tasks.find(&id).await?;
    let runs: Vec<Run> = sqlx::query_as(
        "SELECT r.id,r.task_id,coalesce(o.username,r.actor) AS actor,r.planned_at,r.started_at,r.finished_at,r.state,r.message
         FROM task_runs r LEFT JOIN operators o ON o.id=r.actor WHERE r.task_id=? ORDER BY r.id DESC LIMIT ?",
    )
    .bind(&id)
    .bind(KEEP)
    .fetch_all(&tasks.db)
    .await?;
    let items: Vec<_> = runs.iter().map(Run::shown).collect();
    Ok(Json(json!({"items":items,"next_after":null})))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod inputs {
    use super::*;

    fn input(action: &str, given: Value) -> Reply<Value> {
        let action = find_action(action).unwrap();
        checked(action, given.as_object().unwrap()).map(Value::Object)
    }

    #[test]
    fn only_what_an_action_knows_is_stored() {
        assert_eq!(
            input("game.restart", json!({})).unwrap(),
            json!({"warn_minutes":0})
        );
        assert_eq!(
            input("game.restart", json!({"warn_minutes":5})).unwrap(),
            json!({"warn_minutes":5})
        );
        assert!(input("game.restart", json!({"warn_minutes":61})).is_err());
        assert!(input("game.start", json!({"command":"x"})).is_err());
        assert!(input("game.command", json!({"command":"  "})).is_err());
        assert!(input("game.command", json!({"command":"a\nb"})).is_err());
        assert_eq!(
            input("game.command", json!({"command":" say hi "})).unwrap(),
            json!({"command":"say hi"})
        );
    }

    #[test]
    fn a_missed_run_is_made_up_for_only_when_asked() {
        assert_eq!(fate(1000, 1100, false), Fate::Run);
        assert_eq!(fate(1000, 5000, false), Fate::Miss);
        assert_eq!(fate(1000, 5000, true), Fate::Run);
    }

    #[test]
    fn every_action_names_its_kind() {
        for a in ACTIONS {
            assert_eq!(a.id.split('.').next(), Some(a.target), "{}", a.id);
        }
        assert!(parse_zone("Europe/Oslo").is_ok() && parse_zone("Mars").is_err());
    }
}
