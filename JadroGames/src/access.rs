//! Game servers for accounts that aren't administrators. An administrator gives an account single
//! servers and ARK maps, to see or also to start and stop.
//!
//! These accounts have routes of their own, `/v1/games/mine`, which only answer with what someone
//! needs to join. Every other route under `/v1/games` stays for administrators.

use crate::{Games, ark, routes::perform};
use axum::{
    Json, Router,
    extract::{Path, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use jadro_identity::Identity;
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub(crate) enum Access {
    /// Its state and how to join.
    View,
    /// Also start, stop and restart.
    Operate,
}

/// What an account may do, by the ID of the server or map.
type Rights = BTreeMap<String, Access>;

const MOST: usize = 500;

pub(crate) fn routes<S: Clone + Send + Sync + 'static>(games: Games) -> Router<S> {
    Router::new()
        .route("/v1/games/mine", get(mine))
        .route("/v1/games/mine/events", get(events))
        .route("/v1/games/mine/{id}/actions", post(act))
        .route(
            "/v1/operators/{id}/permissions/games",
            get(read).put(change),
        )
        .with_state(games)
}

/// Removed servers don't count, although a server that is brought back is seen again.
async fn rights(db: &SqlitePool, operator: &str) -> Reply<Rights> {
    let rows: Vec<(String, Access)> = sqlx::query_as(
        "SELECT coalesce(a.game_id,a.map_id),a.access FROM game_access a
         LEFT JOIN games g ON g.id=a.game_id
         WHERE a.operator_id=? AND (a.map_id IS NOT NULL OR g.removed_at IS NULL)",
    )
    .bind(operator)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Replaces everything an account was given.
async fn give(db: &SqlitePool, actor: &str, operator: &str, items: &[Item]) -> Reply<()> {
    let unique: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    if unique.len() != items.len() || items.len() > MOST {
        return Err(Fault::invalid("Name each game server once"));
    }
    let mut tx = db.begin().await?;
    check_account(&mut tx, operator).await?;
    sqlx::query("DELETE FROM game_access WHERE operator_id=?")
        .bind(operator)
        .execute(&mut *tx)
        .await?;
    for Item { id, access } in items {
        let given = sqlx::query(
            "INSERT INTO game_access(operator_id,game_id,map_id,access)
             SELECT ?1,id,NULL,?3 FROM games WHERE id=?2 AND removed_at IS NULL
             UNION ALL SELECT ?1,NULL,id,?3 FROM ark_maps WHERE id=?2",
        )
        .bind(operator)
        .bind(id)
        .bind(access)
        .execute(&mut *tx)
        .await?;
        if given.rows_affected() != 1 {
            return Err(Fault::invalid(
                "One of the game servers no longer exists. Reload and try again",
            ));
        }
    }
    jadro_database::audit(&mut tx, actor, "operator.games_changed", operator).await?;
    tx.commit().await?;
    Ok(())
}

async fn check_account(db: &mut sqlx::SqliteConnection, operator: &str) -> Reply<()> {
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM operators WHERE id=? AND disabled_at IS NULL")
            .bind(operator)
            .fetch_optional(db)
            .await?;
    match role.as_deref() {
        None => Err(Fault::missing()),
        Some("admin") => Err(Fault::conflict(
            "Administrators can already use every game server",
        )),
        Some(_) => Ok(()),
    }
}

/// Who asks, and what they may do. Administrators may do everything, which `None` stands for.
async fn person(identity: &Identity, headers: &HeaderMap) -> Reply<(String, bool)> {
    let hash = Identity::header_hash(headers)?;
    if identity.is_admin(&hash) {
        return Ok(("bootstrap-admin".into(), true));
    }
    let (id, role) = identity
        .session(&hash)
        .await?
        .ok_or_else(|| Fault::new(403, "Sign in again"))?;
    Ok((id, role == "admin"))
}

/// Only what someone needs to join, picked one by one, so nothing added for administrators later
/// is shown to everyone by itself.
fn shown(kind: &str, full: &Value, access: Access, cluster: Option<&str>) -> Value {
    let game = full["game"].as_str().unwrap_or_default();
    let extra = &full[game];
    let text = |value: &Value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    json!({
        "id":full["id"],"kind":kind,"game":game,"name":full["name"],"access":access,
        "state":full["state"],"detail":full["detail"],"addresses":full["addresses"],
        "type":full["type"],"version":full["version"],"map":full["map_title"],"cluster":cluster,
        "icon":full["icon"],"players_online":full["players_online"],"max_players":full["max_players"],
        "password":text(&extra["password"]),"join_code":text(&extra["join_code"]),
    })
}

impl Games {
    /// Whether an account was given any game server.
    pub async fn shared_with(&self, operator: &str) -> Reply<bool> {
        Ok(!rights(&self.jobs.db, operator).await?.is_empty())
    }

    /// What someone may do with this server. A server they weren't given doesn't exist for them.
    async fn may(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Access)> {
        let (person, admin) = person(&self.identity, headers).await?;
        if admin {
            return Ok((person, Access::Operate));
        }
        let access = rights(&self.jobs.db, &person).await?.get(id).copied();
        Ok((person, access.ok_or_else(Fault::missing)?))
    }
}

async fn mine(State(games): State<Games>, headers: HeaderMap) -> Reply<Json<Value>> {
    let (person, admin) = person(&games.identity, &headers).await?;
    let rights = rights(&games.jobs.db, &person).await?;
    let access = |id: &str| {
        if admin {
            Some(Access::Operate)
        } else {
            rights.get(id).copied()
        }
    };
    let offers = games.offers().await?;
    let mut items = Vec::new();
    for game in games.load(None, false).await? {
        if let Some(access) = access(&game.id) {
            let full = games.describe(&game, &offers).await;
            items.push(shown("server", &full, access, None));
        }
    }
    let clusters = games.clusters().await?;
    for map in games.ark_maps(None).await? {
        if let Some(access) = access(&map.id) {
            let cluster = clusters.iter().find(|c| c.id == map.cluster);
            let full = games.describe_map(&map, &offers).await;
            items.push(shown(
                "map",
                &full,
                access,
                cluster.map(|c| c.name.as_str()),
            ));
        }
    }
    Ok(Json(json!({ "items": items })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    action: String,
}

async fn act(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(Action { action }): Json<Action>,
) -> Reply<StatusCode> {
    let (person, access) = games.may(&headers, &id).await?;
    if access != Access::Operate {
        return Err(Fault::new(403, "You may see this server, not control it"));
    }
    if !matches!(action.as_str(), "start" | "stop" | "restart") {
        return Err(Fault::invalid("Unknown action"));
    }
    // The answer names jobs and machines, which only administrators can look into.
    let _job = match games.load(Some(&id), false).await?.pop() {
        Some(game) => perform(games, person, game, &action, None).await?,
        None => ark::perform(games, person, &id, &action).await?,
    };
    Ok(StatusCode::ACCEPTED)
}

/// Says that something about the person's servers changed, and nothing else.
async fn events(
    State(games): State<Games>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    person(&games.identity, &headers).await?;
    let mut events = games.events.subscribe();
    Ok(ws.max_message_size(1024).on_upgrade(async move |mut socket| {
        let mut permission = tokio::time::interval(Duration::from_secs(5));
        let mut allowed = None;
        loop {
            let changed = tokio::select! {
                _ = permission.tick() => {
                    let Ok((id, admin)) = person(&games.identity, &headers).await else { break };
                    let Ok(rights) = rights(&games.jobs.db, &id).await else { break };
                    let next = Some((admin, rights));
                    let changed = allowed.is_some() && allowed != next;
                    allowed = next;
                    changed
                }
                event = events.recv() => match event {
                    Ok(event) => match &allowed {
                        Some((admin, rights)) => concerns(&event, *admin, rights),
                        None => false,
                    },
                    // After a gap the client should look at everything again.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(_) => break,
                },
                message = socket.recv() => match message {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => false,
                }
            };
            if !changed {
                continue;
            }
            let sent = socket.send(Message::Text(json!({"type":"changed"}).to_string().into()));
            if !matches!(tokio::time::timeout(Duration::from_secs(10), sent).await, Ok(Ok(()))) {
                break;
            }
        }
    }))
}

/// Readings come every few seconds and say nothing about a change.
fn concerns(event: &Value, admin: bool, rights: &Rights) -> bool {
    match event["type"].as_str() {
        Some("game.stats") | None => false,
        // Changes to ARK name the cluster, not the map.
        Some("ark.changed") => admin || !rights.is_empty(),
        Some(_) => {
            admin
                || event["id"]
                    .as_str()
                    .is_some_and(|id| rights.contains_key(id))
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: String,
    access: Access,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Items {
    items: Vec<Item>,
}

async fn read(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<Json<Value>> {
    games.identity.admin(&headers).await?;
    let mut db = games.jobs.db.acquire().await?;
    check_account(&mut db, &id).await?;
    drop(db);
    let items: Vec<Item> = rights(&games.jobs.db, &id)
        .await?
        .into_iter()
        .map(|(id, access)| Item { id, access })
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn change(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(Items { items }): Json<Items>,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    give(&games.jobs.db, &actor, &id, &items).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database() -> SqlitePool {
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        jadro_database::MIGRATOR.run(&db).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO machines(id,name,platform,cpu_model,logical_cores,memory_bytes,credential_hash)
               VALUES('m','m','test','test',1,512,'x');
             INSERT INTO operators(id,username,password_hash,role) VALUES('ann','ann','x','member'),('ben','ben','x','member'),('boss','boss','x','admin');
             INSERT INTO operators(id,username,password_hash,role,disabled_at) VALUES('gone','gone','x','member',1);
             INSERT INTO games(id,machine_id,name,port,document) VALUES('g1','m','One',1,'{}'),('g2','m','Two',2,'{}');
             INSERT INTO ark_clusters(id,name,document) VALUES('c','C','{}');
             INSERT INTO ark_maps(id,cluster_id,machine_id,name,port,document) VALUES('a1','c','m','Island',7777,'{}');",
        )
        .execute(&db)
        .await
        .unwrap();
        db
    }
    fn item(id: &str, access: Access) -> Item {
        Item {
            id: id.into(),
            access,
        }
    }

    #[tokio::test]
    async fn an_account_has_only_what_it_was_given() {
        let db = database().await;
        assert!(rights(&db, "ann").await.unwrap().is_empty());
        give(
            &db,
            "boss",
            "ann",
            &[item("g1", Access::View), item("a1", Access::Operate)],
        )
        .await
        .unwrap();
        let ann = rights(&db, "ann").await.unwrap();
        assert_eq!(ann.get("g1"), Some(&Access::View));
        assert_eq!(ann.get("a1"), Some(&Access::Operate));
        assert_eq!(ann.get("g2"), None);
        assert!(rights(&db, "ben").await.unwrap().is_empty());

        // The next list replaces this one.
        give(&db, "boss", "ann", &[item("g2", Access::Operate)])
            .await
            .unwrap();
        assert_eq!(
            rights(&db, "ann").await.unwrap(),
            Rights::from([("g2".into(), Access::Operate)])
        );
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit WHERE action='operator.games_changed' AND target='ann'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(audited, 2);
    }

    #[tokio::test]
    async fn a_list_that_doesnt_fit_changes_nothing() {
        let db = database().await;
        give(&db, "boss", "ann", &[item("g1", Access::View)])
            .await
            .unwrap();
        for wrong in [
            vec![item("g2", Access::View), item("nothing", Access::View)],
            vec![item("g2", Access::View), item("g2", Access::Operate)],
        ] {
            assert_eq!(
                give(&db, "boss", "ann", &wrong).await.unwrap_err().status,
                422
            );
        }
        assert_eq!(rights(&db, "ann").await.unwrap().len(), 1);
        for (who, status) in [("boss", 409), ("gone", 404), ("nobody", 404)] {
            let refused = give(&db, "boss", who, &[]).await.unwrap_err();
            assert_eq!(refused.status, status, "{who}");
        }
    }

    #[tokio::test]
    async fn removed_servers_are_not_seen() {
        let db = database().await;
        let all = [item("g1", Access::Operate), item("a1", Access::View)];
        give(&db, "boss", "ann", &all).await.unwrap();
        sqlx::raw_sql("UPDATE games SET removed_at=1 WHERE id='g1'; DELETE FROM ark_maps;")
            .execute(&db)
            .await
            .unwrap();
        assert!(rights(&db, "ann").await.unwrap().is_empty());
        let refused = give(&db, "boss", "ben", &all[..1]).await.unwrap_err();
        assert_eq!(refused.status, 422);
    }

    #[test]
    fn shows_only_what_joining_needs() {
        let full = json!({"id":"g1","game":"valheim","name":"Val","state":"running","detail":null,"machine_id":"m","container_id":"c",
            "revision":4,"memory_warning":{"x":1},"addresses":[{"network":"lan","host":"h","port":1}],"players_online":2,"max_players":10,
            "valheim":{"world":"W","password":"open","join_code":"123","crossplay":true},"secret_added_later":"x"});
        let seen = shown("server", &full, Access::View, None);
        assert_eq!(seen["password"], "open");
        assert_eq!(seen["join_code"], "123");
        assert_eq!(seen["access"], "view");
        for hidden in [
            "machine_id",
            "container_id",
            "revision",
            "memory_warning",
            "valheim",
            "secret_added_later",
        ] {
            assert!(seen.get(hidden).is_none(), "{hidden}");
        }
        let plain = json!({"id":"g2","game":"minecraft","name":"M"});
        assert_eq!(
            shown("server", &plain, Access::Operate, None)["password"],
            Value::Null
        );
    }

    #[test]
    fn news_only_about_their_own_servers() {
        let rights = Rights::from([("g1".into(), Access::View)]);
        let event = |kind: &str, id: &str| json!({"type":kind,"id":id});
        assert!(concerns(&event("game.changed", "g1"), false, &rights));
        assert!(!concerns(&event("game.changed", "g2"), false, &rights));
        assert!(concerns(&event("game.changed", "g2"), true, &rights));
        assert!(!concerns(&event("game.stats", "g1"), true, &rights));
        assert!(!concerns(&event("ark.changed", "c"), false, &Rights::new()));
    }
}
