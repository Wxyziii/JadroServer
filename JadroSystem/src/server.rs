//! Core's side: `/v1/machines/{id}/processes`, `…/services` and `…/terminal`.

use crate::contract::Call;
use axum::{
    Json, Router,
    extract::{Path, Query, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use jadro_helper::{Action, permit::valid_unit};
use jadro_identity::Identity;
use jadro_link::{Fault, Hub, Jobs, Reply, pump, terminal_input};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Knows which containers are game servers and what those are called.
pub trait Names: Clone + Send + Sync + 'static {
    /// Kind, ID and name for a container's name; `None` for one that is just a container.
    fn owner(
        &self,
        container: &str,
    ) -> impl Future<Output = Option<(&'static str, String, String)>> + Send;
}

#[derive(Clone)]
struct App<N> {
    identity: Identity,
    jobs: Jobs,
    hub: Hub,
    names: N,
    tickets: Tickets,
}

type Answer = Reply<Json<Value>>;
type Started = Reply<(StatusCode, Json<Value>)>;

/// The administrator capabilities that some machine has offered.
pub async fn capabilities(db: &sqlx::SqlitePool) -> Result<Vec<&'static str>, sqlx::Error> {
    let (processes, services, terminal): (bool, bool, bool) = sqlx::query_as(
        "SELECT coalesce(max(json_extract(live,'$.system.processes')),0),
                coalesce(max(json_extract(live,'$.system.services')),0),
                coalesce(max(json_extract(live,'$.system.terminal')),0)
         FROM machines WHERE live IS NOT NULL AND revoked_at IS NULL",
    )
    .fetch_one(db)
    .await?;
    let mut out = Vec::new();
    if processes {
        out.push("processes.view");
    }
    if services {
        out.push("services.view");
    }
    if terminal {
        out.push("terminal.open");
    }
    Ok(out)
}

/// A machine's services as its Agent tells them.
pub async fn services(hub: &Hub, machine: &str, patience: Duration) -> Reply<Vec<Value>> {
    hub.ask(machine, &Call::Services, patience).await
}

pub async fn act_on_service(hub: &Hub, machine: &str, unit: &str, action: &str) -> Reply<()> {
    let action = match action {
        "start" => Action::Start,
        "stop" => Action::Stop,
        "restart" => Action::Restart,
        _ => return Err(Fault::invalid("Unknown action")),
    };
    if !valid_unit(unit) {
        return Err(Fault::missing());
    }
    let call = Call::ServiceAction {
        unit: unit.into(),
        action,
    };
    hub.ask::<Value>(machine, &call, Duration::from_secs(120))
        .await
        .map(drop)
}

pub fn routes<S: Clone + Send + Sync + 'static, N: Names>(
    identity: Identity,
    jobs: Jobs,
    hub: Hub,
    names: N,
) -> Router<S> {
    let at = |tail: &str| format!("/v1/machines/{{machine}}/{tail}");
    Router::new()
        .route(&at("processes"), get(processes::<N>))
        .route(&at("processes/{pid}/quit"), post(quit::<N>))
        .route(&at("services"), get(list_services::<N>))
        .route(&at("services/{unit}/actions"), post(act::<N>))
        .route(&at("services/{unit}/log"), get(log::<N>))
        .route(&at("terminal"), get(state::<N>).post(unlock::<N>))
        .route(&at("terminal/session"), get(terminal::<N>))
        .with_state(App {
            identity,
            jobs,
            hub,
            names,
            tickets: Tickets::default(),
        })
}

impl<N: Names> App<N> {
    /// The administrator, if the machine offers this.
    async fn admin(&self, headers: &HeaderMap, machine: &str, what: &str) -> Reply<String> {
        let actor = self.identity.admin(headers).await?;
        let offered: Option<Option<bool>> = sqlx::query_scalar(
            "SELECT json_extract(live,'$.system.'||?) FROM machines WHERE id=? AND revoked_at IS NULL",
        )
        .bind(what)
        .bind(machine)
        .fetch_optional(&self.jobs.db)
        .await?;
        match offered {
            Some(Some(true)) => Ok(actor),
            Some(_) => Err(Fault::new(
                501,
                format!("This machine doesn't show its {what}"),
            )),
            None => Err(Fault::missing()),
        }
    }

    async fn record(&self, actor: &str, action: &str, target: &str) -> Reply<()> {
        let mut connection = self.jobs.db.acquire().await?;
        jadro_database::audit(&mut connection, actor, action, target).await?;
        Ok(())
    }

    async fn list(&self, machine: &str) -> Reply<Value> {
        let mut all: Value = self
            .hub
            .ask(machine, &Call::Processes, Duration::from_secs(20))
            .await?;
        let mut known: HashMap<String, Option<(&str, String, String)>> = HashMap::new();
        for row in all["items"].as_array_mut().into_iter().flatten() {
            let group = &mut row["group"];
            let Some(name) = group["name"]
                .as_str()
                .filter(|_| group["kind"] == "container")
            else {
                continue;
            };
            let name = name.to_owned();
            if !known.contains_key(&name) {
                known.insert(name.clone(), self.names.owner(&name).await);
            }
            if let Some((kind, id, title)) = &known[&name] {
                *group = json!({"kind":kind,"id":id,"name":title});
            }
        }
        Ok(all)
    }
}

async fn processes<N: Names>(
    State(app): State<App<N>>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine, "processes").await?;
    app.list(&machine).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Quit {
    /// From the list, so that another process with the same number isn't hit.
    started: String,
    #[serde(default)]
    force: bool,
}

async fn quit<N: Names>(
    State(app): State<App<N>>,
    Path((machine, pid)): Path<(String, u32)>,
    headers: HeaderMap,
    Json(input): Json<Quit>,
) -> Started {
    let actor = app.admin(&headers, &machine, "processes").await?;
    let started: u64 = input
        .started
        .parse()
        .map_err(|_| Fault::invalid("This process isn't in the list"))?;
    // For a readable record, and to refuse with the reason that the list shows.
    let all = app.list(&machine).await?;
    let row = all["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["pid"] == pid && r["started"] == input.started.as_str())
        .ok_or_else(|| Fault::new(404, "This process has already ended"))?;
    if let Some(why) = row["blocked"].as_str() {
        return Err(Fault::conflict(why));
    }
    let target = format!("{} ({pid})", row["name"].as_str().unwrap_or_default());
    let kind = if input.force {
        "system.process.force_quit"
    } else {
        "system.process.quit"
    };
    let (hub, to) = (app.hub.clone(), machine.clone());
    app.jobs
        .start(&machine, &actor, kind, &target, async move {
            let call = Call::ProcessSignal {
                pid,
                started,
                force: input.force,
            };
            hub.ask(&to, &call, Duration::from_secs(20)).await
        })
        .await
}

async fn list_services<N: Names>(
    State(app): State<App<N>>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine, "services").await?;
    let items = services(&app.hub, &machine, Duration::from_secs(20)).await?;
    Ok(Json(json!({"items":items,"next_after":null})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Act {
    action: String,
}

async fn act<N: Names>(
    State(app): State<App<N>>,
    Path((machine, unit)): Path<(String, String)>,
    headers: HeaderMap,
    Json(Act { action }): Json<Act>,
) -> Started {
    let actor = app.admin(&headers, &machine, "services").await?;
    if !valid_unit(&unit) || !matches!(action.as_str(), "start" | "stop" | "restart") {
        return Err(Fault::invalid("Unknown action"));
    }
    let (hub, to, name) = (app.hub.clone(), machine.clone(), unit.clone());
    let kind = format!("system.service.{action}");
    app.jobs
        .start(&machine, &actor, &kind, &unit, async move {
            act_on_service(&hub, &to, &name, &action)
                .await
                .map(|()| Value::Null)
        })
        .await
}

#[derive(Deserialize)]
struct Tail {
    lines: Option<u32>,
}

async fn log<N: Names>(
    State(app): State<App<N>>,
    Path((machine, unit)): Path<(String, String)>,
    Query(tail): Query<Tail>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine, "services").await?;
    if !valid_unit(&unit) {
        return Err(Fault::missing());
    }
    let call = Call::ServiceLog {
        unit,
        lines: tail.lines.unwrap_or(200).min(1000),
    };
    let items: Vec<Value> = app
        .hub
        .ask(&machine, &call, Duration::from_secs(30))
        .await?;
    Ok(Json(json!({"items":items,"next_after":null})))
}

/// Permission to open one terminal, given for the password and good for a moment.
struct Ticket {
    id: String,
    machine: String,
    /// The sign-in that asked, by its digest. No other can use it.
    session: String,
    until: Instant,
}

#[derive(Clone, Default)]
struct Tickets(Arc<Mutex<Vec<Ticket>>>);

impl Tickets {
    const LIFE: Duration = Duration::from_secs(30);

    fn issue(&self, machine: &str, session: &str) -> String {
        let id = Uuid::new_v4().simple().to_string();
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|t| t.until > Instant::now());
        all.push(Ticket {
            id: id.clone(),
            machine: machine.into(),
            session: session.into(),
            until: Instant::now() + Self::LIFE,
        });
        id
    }

    /// Uses it up, also when it doesn't fit.
    fn redeem(&self, id: &str, machine: &str, session: &str) -> bool {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = all.iter().position(|t| t.id == id) else {
            return false;
        };
        let ticket = all.swap_remove(at);
        ticket.until > Instant::now() && ticket.machine == machine && ticket.session == session
    }
}

async fn state<N: Names>(
    State(app): State<App<N>>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Answer {
    app.admin(&headers, &machine, "terminal").await?;
    let state: Value = app
        .hub
        .ask(&machine, &Call::TerminalState, Duration::from_secs(10))
        .await?;
    Ok(Json(state))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unlock {
    password: String,
}

/// Asks for the password again, so that a device left signed in isn't enough.
async fn unlock<N: Names>(
    State(app): State<App<N>>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(Unlock { password }): Json<Unlock>,
) -> Answer {
    let actor = app.admin(&headers, &machine, "terminal").await?;
    if !app.identity.confirm(&headers, password).await? {
        app.record(&actor, "terminal.refused", &machine).await?;
        return Err(Fault::invalid("This isn't your Jadro password"));
    }
    let ticket = app
        .tickets
        .issue(&machine, &Identity::header_hash(&headers)?);
    Ok(Json(
        json!({"ticket":ticket,"expires_in":Tickets::LIFE.as_secs()}),
    ))
}

#[derive(Deserialize)]
struct Open {
    ticket: String,
    rows: Option<u16>,
    cols: Option<u16>,
}

async fn terminal<N: Names>(
    State(app): State<App<N>>,
    Path(machine): Path<String>,
    Query(open): Query<Open>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    let actor = app.admin(&headers, &machine, "terminal").await?;
    let session = Identity::header_hash(&headers)?;
    if !app.tickets.redeem(&open.ticket, &machine, &session) {
        return Err(Fault::new(403, "Enter your password again"));
    }
    let device: Option<String> = sqlx::query_scalar(
        "SELECT d.name FROM sessions s JOIN identity_devices d ON d.id=s.device_id WHERE s.token_hash=?",
    )
    .bind(&session)
    .fetch_optional(&app.jobs.db)
    .await?;
    let target = format!("{machine}/{}", device.as_deref().unwrap_or("website"));
    let call = Call::Terminal {
        rows: open.rows.unwrap_or(24),
        cols: open.cols.unwrap_or(80),
    };
    let session = app.hub.open(&machine, &call).await?;
    app.record(&actor, "terminal.open", &target).await?;
    Ok(ws
        .max_message_size(64 * 1024)
        .on_upgrade(async move |socket| {
            let identity = app.identity.clone();
            pump(socket, session, identity, headers, true, terminal_input).await;
            let _ = app.record(&actor, "terminal.close", &target).await;
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_works_once_and_only_where_it_was_given() {
        let tickets = Tickets::default();
        let id = tickets.issue("m", "me");
        assert!(tickets.redeem(&id, "m", "me"));
        assert!(!tickets.redeem(&id, "m", "me"));
        for (machine, session) in [("other", "me"), ("m", "someone")] {
            let id = tickets.issue("m", "me");
            assert!(!tickets.redeem(&id, machine, session));
            assert!(!tickets.redeem(&id, "m", "me"), "a wrong try uses it up");
        }
        let id = tickets.issue("m", "me");
        tickets.0.lock().unwrap()[0].until = Instant::now();
        assert!(!tickets.redeem(&id, "m", "me"));
    }
}
