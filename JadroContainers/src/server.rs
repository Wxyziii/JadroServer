//! Core's side: routes, permission, audit and stored Compose files. The Agent does the work.

use crate::contract::{Call, Draft, compose_problem, valid_name};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{delete, get, post, put},
};
use jadro_identity::Identity;
use jadro_link::{Fault, Hub, Jobs, Page, Reply, pump};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::time::Duration;

#[derive(Clone)]
struct App {
    identity: Identity,
    jobs: Jobs,
    hub: Hub,
}

type Answer = Reply<Json<Value>>;
type Started = Reply<(StatusCode, Json<Value>)>;

/// The administrator capabilities that some connected machine has offered.
pub async fn capabilities(db: &SqlitePool) -> Result<Vec<&'static str>, sqlx::Error> {
    let (manage, console, games): (bool, bool, bool) = sqlx::query_as(
        "SELECT coalesce(max(json_extract(live,'$.containers')),0),
                coalesce(max(json_extract(live,'$.console')),0),
                coalesce(max(json_extract(live,'$.games') IS NOT NULL),0)
         FROM machines WHERE live IS NOT NULL AND revoked_at IS NULL",
    )
    .fetch_one(db)
    .await?;
    let mut out = Vec::new();
    if manage {
        out.extend(["containers.view", "containers.manage"]);
    }
    if console {
        out.push("containers.console");
    }
    if games {
        out.extend(["games.view", "games.manage"]);
    }
    Ok(out)
}

pub fn routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    jobs: Jobs,
    hub: Hub,
) -> Router<S> {
    let root = "/v1/machines/{machine}/docker";
    let at = |tail: &str| format!("{root}/{tail}");
    Router::new()
        .route(root, get(engine))
        .route(&at("containers"), get(containers).post(create))
        .route(&at("containers/{id}"), get(container))
        .route(&at("containers/{id}/actions"), post(act))
        .route(&at("containers/{id}/logs"), get(logs))
        .route(&at("containers/{id}/console"), get(console))
        .route(&at("images"), get(images).post(pull))
        .route(&at("images/{id}"), delete(remove_image))
        .route(&at("volumes"), get(volumes))
        .route(&at("volumes/{name}"), delete(remove_volume))
        .route(&at("networks"), get(networks))
        .route(&at("networks/{id}"), delete(remove_network))
        .route(&at("projects"), get(projects))
        .route(&at("projects/validate"), post(validate))
        .route(&at("projects/{name}"), put(save).delete(forget))
        .route(&at("projects/{name}/compose"), get(compose))
        .route(&at("projects/{name}/actions"), post(project_action))
        .route(&at("prune"), post(prune))
        .route(&at("activity"), get(activity))
        .route(&at("events"), get(events))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .with_state(App {
            identity,
            jobs,
            hub,
        })
}

/// A machine's containers and Compose projects by name, for scheduled tasks. Jadro's own, such as
/// game servers, are left out.
pub async fn names(db: &SqlitePool, hub: &Hub, machine: &str) -> Reply<(Vec<String>, Vec<String>)> {
    let patience = Duration::from_secs(5);
    let names = |rows: Value| -> Vec<String> {
        let rows = rows.as_array().into_iter().flatten();
        rows.filter_map(|r| r["name"].as_str().map(str::to_owned))
            .filter(|n| {
                !["jadro-game-", "jadro-ark-", "jadro-playit"]
                    .iter()
                    .any(|own| n.starts_with(own))
            })
            .collect()
    };
    let (containers, projects) = tokio::try_join!(
        hub.ask(machine, &Call::Containers, patience),
        hub.ask(machine, &Call::Projects, patience)
    )?;
    // A saved project that isn't running is unknown to Docker.
    let mut projects = names(projects);
    let saved: Vec<String> =
        sqlx::query_scalar("SELECT name FROM docker_projects WHERE machine_id=? ORDER BY name")
            .bind(machine)
            .fetch_all(db)
            .await?;
    projects.extend(saved);
    projects.sort();
    projects.dedup();
    Ok((names(containers), projects))
}

/// Starts, stops or restarts a container by its name, which it keeps when it is made anew.
pub async fn act_by_name(hub: &Hub, machine: &str, name: &str, action: &str) -> Reply<()> {
    let rows: Value = hub
        .ask(machine, &Call::Containers, Duration::from_secs(60))
        .await?;
    let id = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"] == name)
        .and_then(|r| r["id"].as_str())
        .ok_or_else(|| Fault::new(404, format!("The container “{name}” is gone")))?;
    let call = Call::ContainerAction {
        id: id.into(),
        action: action.into(),
    };
    hub.ask::<Value>(machine, &call, Duration::from_secs(600))
        .await
        .map(drop)
}

pub async fn act_on_project(
    db: &SqlitePool,
    hub: &Hub,
    machine: &str,
    name: &str,
    action: &str,
) -> Reply<()> {
    let compose: Option<String> =
        sqlx::query_scalar("SELECT compose FROM docker_projects WHERE machine_id=? AND name=?")
            .bind(machine)
            .bind(name)
            .fetch_optional(db)
            .await?;
    let call = Call::ProjectAction {
        name: name.into(),
        action: action.into(),
        compose,
    };
    // Pulling images takes as long as the connection needs.
    hub.ask::<Value>(machine, &call, Duration::from_secs(3600))
        .await
        .map(drop)
}

impl App {
    /// The administrator, if the machine offers containers.
    async fn admin(&self, headers: &HeaderMap, machine: &str) -> Reply<String> {
        let actor = self.identity.admin(headers).await?;
        let offered: Option<Option<bool>> = sqlx::query_scalar(
            "SELECT json_extract(live,'$.containers') FROM machines WHERE id=? AND revoked_at IS NULL",
        )
        .bind(machine)
        .fetch_optional(&self.jobs.db)
        .await?;
        match offered {
            Some(Some(true)) => Ok(actor),
            Some(_) => Err(Fault::new(501, "This machine doesn't offer containers")),
            None => Err(Fault::missing()),
        }
    }
    async fn ask(&self, headers: &HeaderMap, machine: &str, call: Call) -> Reply<Value> {
        self.admin(headers, machine).await?;
        self.hub.ask(machine, &call, Duration::from_secs(60)).await
    }
    async fn list(&self, headers: &HeaderMap, machine: &str, call: Call) -> Reply<Vec<Value>> {
        match self.ask(headers, machine, call).await? {
            Value::Array(items) => Ok(items),
            _ => Err(Fault::new(502, "The machine's answer is invalid")),
        }
    }
    /// Runs a change as an audited job.
    async fn change(
        &self,
        headers: &HeaderMap,
        machine: &str,
        action: &str,
        target: &str,
        call: Call,
    ) -> Started {
        let actor = self.admin(headers, machine).await?;
        let (hub, to) = (self.hub.clone(), machine.to_owned());
        self.jobs
            .start(machine, &actor, action, target, async move {
                // Pulling images takes as long as the connection needs.
                hub.ask(&to, &call, Duration::from_secs(3600)).await
            })
            .await
    }
    /// What an inventory calls it, for a readable history.
    async fn title(&self, headers: &HeaderMap, machine: &str, id: &str) -> Reply<String> {
        let call = Call::Container { id: id.into() };
        let row = self.ask(headers, machine, call).await?;
        Ok(row["name"].as_str().unwrap_or(id).to_owned())
    }
    async fn stored(&self, machine: &str, name: &str) -> Reply<Option<(String, i64)>> {
        Ok(sqlx::query_as(
            "SELECT compose,revision FROM docker_projects WHERE machine_id=? AND name=?",
        )
        .bind(machine)
        .bind(name)
        .fetch_optional(&self.jobs.db)
        .await?)
    }
}

macro_rules! lists {
    ($($name:ident $call:ident)*) => {$(
        async fn $name(
            State(app): State<App>, Path(machine): Path<String>, headers: HeaderMap,
            Query(page): Query<Page>,
        ) -> Answer {
            Ok(page.of(app.list(&headers, &machine, Call::$call).await?))
        }
    )*};
}
lists! { containers Containers images Images volumes Volumes networks Networks }

async fn engine(State(app): State<App>, Path(machine): Path<String>, headers: HeaderMap) -> Answer {
    let mut value = app.ask(&headers, &machine, Call::Engine).await?;
    let now: i64 = sqlx::query_scalar("SELECT unixepoch()")
        .fetch_one(&app.jobs.db)
        .await?;
    value["checked_at"] = now.into();
    Ok(Json(value))
}

async fn container(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    Ok(Json(
        app.ask(&headers, &machine, Call::Container { id }).await?,
    ))
}

async fn create(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(draft): Json<Draft>,
) -> Started {
    if let Some(problem) = draft.problem() {
        return Err(Fault::invalid(problem));
    }
    let name = draft.name.clone();
    let call = Call::ContainerCreate { draft };
    app.change(&headers, &machine, "docker.container.create", &name, call)
        .await
}

#[derive(Deserialize)]
struct Action {
    action: String,
}

async fn act(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(Action { action }): Json<Action>,
) -> Started {
    if !matches!(
        action.as_str(),
        "start" | "stop" | "restart" | "pause" | "resume" | "remove"
    ) {
        return Err(Fault::invalid("Unknown action"));
    }
    let title = app.title(&headers, &machine, &id).await?;
    let kind = format!("docker.container.{action}");
    let call = Call::ContainerAction { id, action };
    app.change(&headers, &machine, &kind, &title, call).await
}

#[derive(Deserialize)]
struct Pull {
    reference: String,
}

async fn pull(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(Pull { reference }): Json<Pull>,
) -> Started {
    if !crate::contract::valid_reference(&reference) {
        return Err(Fault::invalid("Enter an image, such as nginx:1.27-alpine"));
    }
    let actor = app.admin(&headers, &machine).await?;
    let (hub, to, jobs) = (app.hub.clone(), machine.clone(), app.jobs.clone());
    let title = reference.clone();
    app.jobs
        .start(&machine, &actor, "docker.image.pull", &title, async move {
            let mut session = hub
                .open(
                    &to,
                    &Call::ImagePull {
                        reference: reference.clone(),
                    },
                )
                .await?;
            while let Some(data) = session.next().await? {
                if let Ok(progress) = serde_json::from_slice::<Value>(&data) {
                    let event = json!({"reference":reference,"progress":progress});
                    (jobs.emit)(&to, "image.progress", event);
                }
            }
            Ok(Value::Null)
        })
        .await
}

async fn remove_image(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let title = id.chars().take(19).collect::<String>();
    let call = Call::ImageRemove { id };
    app.change(&headers, &machine, "docker.image.remove", &title, call)
        .await
}
async fn remove_volume(
    State(app): State<App>,
    Path((machine, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let title = name.clone();
    let call = Call::VolumeRemove { name };
    app.change(&headers, &machine, "docker.volume.remove", &title, call)
        .await
}
async fn remove_network(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let title = id.chars().take(40).collect::<String>();
    let call = Call::NetworkRemove { id };
    app.change(&headers, &machine, "docker.network.remove", &title, call)
        .await
}

#[derive(Deserialize)]
struct Prune {
    #[serde(default)]
    images: bool,
    #[serde(default)]
    build_cache: bool,
    #[serde(default)]
    dry_run: bool,
}

async fn prune(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Prune>,
) -> Started {
    let call = Call::Prune {
        images: input.images,
        build_cache: input.build_cache,
        dry_run: input.dry_run,
    };
    if input.dry_run {
        let value = app.ask(&headers, &machine, call).await?;
        return Ok((StatusCode::OK, Json(value)));
    }
    app.change(&headers, &machine, "docker.prune", "unused data", call)
        .await
}

/// Projects Docker knows, and stored files that aren't running.
async fn projects(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Answer {
    let mut items = app.list(&headers, &machine, Call::Projects).await?;
    let stored: Vec<(String, i64)> = sqlx::query_as(
        "SELECT name,revision FROM docker_projects WHERE machine_id=? ORDER BY name",
    )
    .bind(&machine)
    .fetch_all(&app.jobs.db)
    .await?;
    for item in &mut items {
        item["editable"] = false.into();
    }
    for (name, revision) in stored {
        let index = items.iter().position(|item| item["name"] == name.as_str());
        let index = index.unwrap_or_else(|| {
            items.push(json!({"name":name,"state":"stopped","services":[]}));
            items.len() - 1
        });
        items[index]["editable"] = true.into();
        items[index]["revision"] = revision.into();
    }
    Ok(page.of(items))
}

async fn compose(
    State(app): State<App>,
    Path((machine, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine).await?;
    let (text, revision) = app
        .stored(&machine, &name)
        .await?
        .ok_or_else(Fault::missing)?;
    Ok(Json(json!({"text":text,"revision":revision.to_string()})))
}

#[derive(Deserialize)]
struct Save {
    compose: String,
    revision: Option<String>,
}

async fn save(
    State(app): State<App>,
    Path((machine, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Save>,
) -> Answer {
    let actor = app.admin(&headers, &machine).await?;
    if let Some(problem) = compose_problem(&name, &input.compose) {
        return Err(Fault::invalid(problem));
    }
    let check = Call::ProjectCheck {
        name: name.clone(),
        compose: input.compose.clone(),
    };
    let before = app.stored(&machine, &name).await?;
    if before.is_none() {
        let running = app.list(&headers, &machine, Call::Projects).await?;
        if running
            .iter()
            .any(|project| project["name"] == name.as_str())
        {
            return Err(Fault::conflict(
                "A project with this name was started elsewhere",
            ));
        }
    }
    app.hub
        .ask::<Value>(&machine, &check, Duration::from_secs(30))
        .await?;
    let expected = match &input.revision {
        Some(text) => text.parse::<i64>().map_err(|_| stale())?,
        None => 0,
    };
    let mut tx = app.jobs.db.begin().await?;
    // The revision is checked again by the write itself, so two editors can't both win.
    let revision: Option<i64> = if expected == 0 {
        sqlx::query_scalar(
            "INSERT INTO docker_projects(machine_id,name,compose) VALUES(?,?,?)
             ON CONFLICT DO NOTHING RETURNING revision",
        )
        .bind(&machine)
        .bind(&name)
        .bind(&input.compose)
        .fetch_optional(&mut *tx)
        .await?
    } else {
        sqlx::query_scalar(
            "UPDATE docker_projects SET compose=?,revision=revision+1,updated_at=unixepoch()
             WHERE machine_id=? AND name=? AND revision=? RETURNING revision",
        )
        .bind(&input.compose)
        .bind(&machine)
        .bind(&name)
        .bind(expected)
        .fetch_optional(&mut *tx)
        .await?
    };
    let revision = revision.ok_or_else(stale)?;
    let target = format!("{machine}/{name}");
    jadro_database::audit(&mut tx, &actor, "docker.project.save", &target).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"text":input.compose,"revision":revision.to_string()}),
    ))
}

fn stale() -> Fault {
    Fault::conflict("The file changed meanwhile. Reload it and try again")
}

async fn forget(
    State(app): State<App>,
    Path((machine, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = app.admin(&headers, &machine).await?;
    let running = app.list(&headers, &machine, Call::Projects).await?;
    if running
        .iter()
        .any(|project| project["name"] == name.as_str())
    {
        return Err(Fault::conflict("Take the project down first"));
    }
    let mut tx = app.jobs.db.begin().await?;
    let gone = sqlx::query("DELETE FROM docker_projects WHERE machine_id=? AND name=?")
        .bind(&machine)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(Fault::missing());
    }
    let target = format!("{machine}/{name}");
    jadro_database::audit(&mut tx, &actor, "docker.project.remove", &target).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Validate {
    compose: String,
    name: Option<String>,
}

async fn validate(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Validate>,
) -> Answer {
    app.admin(&headers, &machine).await?;
    let name = input.name.unwrap_or_else(|| "check".into());
    let problem = match compose_problem(&name, &input.compose) {
        Some(problem) => Some(problem),
        None => {
            let compose = input.compose;
            let call = Call::ProjectCheck { name, compose };
            match app.ask(&headers, &machine, call).await {
                Ok(_) => None,
                Err(fault) if fault.status == 422 => Some(fault.message),
                Err(fault) => return Err(fault),
            }
        }
    };
    let problems: Vec<_> = problem
        .map(|message| {
            let line = message
                .split_once("line ")
                .and_then(|(_, rest)| {
                    rest.split(|c: char| !c.is_ascii_digit())
                        .next()?
                        .parse()
                        .ok()
                })
                .unwrap_or(1u32);
            json!({"line":line,"message":message})
        })
        .into_iter()
        .collect();
    Ok(Json(json!({"problems":problems})))
}

async fn project_action(
    State(app): State<App>,
    Path((machine, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(Action { action }): Json<Action>,
) -> Started {
    if !valid_name(&name) || !matches!(action.as_str(), "up" | "down" | "restart" | "pull") {
        return Err(Fault::invalid("Unknown action"));
    }
    app.admin(&headers, &machine).await?;
    let compose = app.stored(&machine, &name).await?.map(|stored| stored.0);
    let kind = format!("docker.project.{action}");
    let call = Call::ProjectAction {
        name: name.clone(),
        action,
        compose,
    };
    app.change(&headers, &machine, &kind, &name, call).await
}

/// What people did here, from the audit log, with how it ended.
async fn activity(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine).await?;
    let rows: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
        "SELECT a.id,a.at,a.action,substr(a.target,length(?)+2),coalesce(o.username,a.actor)
         FROM audit a LEFT JOIN operators o ON o.id=a.actor
         WHERE a.action LIKE 'docker.%' AND substr(a.target,1,length(?)+1)=?||'/'
         ORDER BY a.id DESC LIMIT 100",
    )
    .bind(&machine)
    .bind(&machine)
    .bind(&machine)
    .fetch_all(&app.jobs.db)
    .await?;
    let items: Vec<_> = rows
        .into_iter()
        .map(|(id, time, action, subject, actor)| {
            let mut parts = action.split('.').skip(1);
            let kind = parts.next().unwrap_or("docker").to_owned();
            let detail = match parts.next().unwrap_or("prune") {
                "create" => "Created",
                "start" => "Started",
                "stop" => "Stopped",
                "restart" => "Restarted",
                "pause" => "Paused",
                "resume" => "Resumed",
                "remove" => "Removed",
                "pull" => "Downloaded",
                "save" => "File changed",
                "up" => "Started",
                "down" => "Taken down",
                _ => "Cleaned up",
            };
            json!({"id":id.to_string(),"time":time,"kind":kind,"subject":subject,
                "detail":detail,"actor":actor})
        })
        .collect();
    Ok(Json(json!({"items":items,"next_after":null})))
}

async fn events(
    State(app): State<App>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    app.admin(&headers, &machine).await?;
    let session = app.hub.open(&machine, &Call::Events).await?;
    Ok(ws.max_message_size(1024).on_upgrade(move |socket| {
        pump(socket, session, app.identity, headers, false, |_| async {
            Ok(None)
        })
    }))
}

#[derive(Deserialize)]
struct Tail {
    tail: Option<u32>,
}

async fn logs(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    Query(query): Query<Tail>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    app.admin(&headers, &machine).await?;
    let tail = query.tail.unwrap_or(200).min(2000);
    let call = Call::ContainerLogs { id, tail };
    let session = app.hub.open(&machine, &call).await?;
    Ok(ws.max_message_size(1024).on_upgrade(move |socket| {
        pump(socket, session, app.identity, headers, false, |_| async {
            Ok(None)
        })
    }))
}

#[derive(Deserialize)]
struct Size {
    rows: u16,
    cols: u16,
}

async fn console(
    State(app): State<App>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    let actor = app.admin(&headers, &machine).await?;
    let title = app.title(&headers, &machine, &id).await?;
    let target = format!("{machine}/{title}");
    let call = Call::ContainerConsole {
        id,
        rows: 24,
        cols: 80,
    };
    let session = app.hub.open(&machine, &call).await?;
    let db = app.jobs.db.clone();
    let record = async |action: &str| -> Result<(), sqlx::Error> {
        let mut connection = db.acquire().await?;
        jadro_database::audit(&mut connection, &actor, action, &target).await
    };
    record("docker.console.open").await?;
    let (db, actor, target) = (db.clone(), actor.clone(), target.clone());
    Ok(ws
        .max_message_size(16 * 1024)
        .on_upgrade(async move |socket| {
            pump(
                socket,
                session,
                app.identity,
                headers,
                true,
                |message| async move {
                    Ok(match message {
                        Message::Binary(keys) => {
                            let mut data = vec![0];
                            data.extend_from_slice(&keys);
                            Some(data)
                        }
                        Message::Text(text) => {
                            serde_json::from_str::<Size>(&text).ok().map(|size| {
                                let mut data = vec![1];
                                data.extend(size.rows.to_be_bytes());
                                data.extend(size.cols.to_be_bytes());
                                data
                            })
                        }
                        _ => None,
                    })
                },
            )
            .await;
            if let Ok(mut connection) = db.acquire().await {
                let _ =
                    jadro_database::audit(&mut connection, &actor, "docker.console.close", &target)
                        .await;
            }
        }))
}
