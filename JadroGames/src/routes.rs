//! `/v1/games`: for administrators, with every change audited.

use crate::{
    Game, Games,
    addons::Choice,
    backups::Schedule,
    servers::{Draft, Edit},
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use jadro_containers::contract::Call;
use jadro_link::{Fault, Page, Reply, pump};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

type Answer = Reply<Json<Value>>;
type Started = Reply<(StatusCode, Json<Value>)>;
type At<T> = Path<T>;
type Queries = Query<HashMap<String, String>>;

pub fn routes<S: Clone + Send + Sync + 'static>(games: Games) -> Router<S> {
    let at = |tail: &str| format!("/v1/games/servers/{{id}}{tail}");
    Router::new()
        .route("/v1/games/catalog", get(catalog))
        .route("/v1/games/icon", get(icon))
        .route("/v1/games/events", get(events))
        .route("/v1/games/sources", get(sources))
        .route("/v1/games/packs/search", get(search_packs))
        .route("/v1/games/sources/{source}/key", put(set_key))
        .route("/v1/games/servers", get(servers).post(create))
        .route(
            "/v1/games/valheim",
            get(valheim_options).post(create_valheim),
        )
        .route(&at("/valheim"), get(valheim).put(set_valheim))
        .route(
            "/v1/games/zomboid",
            get(zomboid_options).post(create_zomboid),
        )
        .route("/v1/games/zomboid/mods/search", get(search_zomboid))
        .route(&at("/zomboid"), get(zomboid).put(set_zomboid))
        .route(&at("/zomboid/world"), post(new_zomboid_world))
        .route(
            &at("/zomboid/mods"),
            get(zomboid_mods)
                .post(add_zomboid_mods)
                .put(set_zomboid_mods),
        )
        .route(
            "/v1/games/terraria",
            get(terraria_options).post(create_terraria),
        )
        .route(&at("/terraria"), get(terraria).put(set_terraria))
        .route(&at("/terraria/world"), post(new_terraria_world))
        .route(
            "/v1/games/unturned",
            get(unturned_options).post(create_unturned),
        )
        .route("/v1/games/unturned/mods/search", get(search_unturned))
        .route(&at("/unturned"), get(unturned).put(set_unturned))
        .route(&at("/unturned/world"), post(new_unturned_world))
        .route(
            &at("/unturned/mods"),
            get(unturned_mods)
                .post(add_unturned_mods)
                .put(set_unturned_mods),
        )
        .route(&at(""), get(server).patch(edit).delete(remove))
        .route(&at("/actions"), post(act))
        .route(&at("/console"), get(console))
        .route(&at("/telemetry"), get(telemetry))
        .route(&at("/players"), get(players).post(add_player))
        .route(&at("/players/{player}/actions"), post(act_on_player))
        .route(&at("/worlds"), get(worlds).post(bring_world))
        .route(&at("/worlds/check"), post(check_world))
        .route(&at("/worlds/{world}"), delete(delete_world))
        .route(&at("/worlds/{world}/download"), get(download_world))
        .route(&at("/files"), get(files))
        .route(&at("/files/text"), get(text).put(save_text))
        .route(&at("/files/content"), get(download))
        .route(&at("/files/folder"), post(make_folder))
        .route(&at("/files/move"), post(move_file))
        .route(&at("/files/delete"), post(delete_files))
        .route(&at("/files/upload"), post(place_upload))
        .route(&at("/files/unpack"), post(unpack_upload))
        .route(&at("/worlds/{world}/activate"), post(activate))
        .route(&at("/properties"), get(properties).patch(set_properties))
        .route(&at("/config"), get(configs))
        .route(&at("/config/file"), get(config).put(save_config))
        .route(&at("/backups"), get(backups).post(back_up))
        .route(&at("/backups/{backup}"), delete(remove_backup))
        .route(&at("/backups/{backup}/restore"), post(restore))
        .route(&at("/schedules"), get(schedules).put(set_schedules))
        .route(&at("/addons"), get(addons).post(add))
        .route(&at("/addons/search"), get(search))
        .route(&at("/addons/versions"), get(versions))
        .route(&at("/addons/plan"), post(plan))
        .route(&at("/addons/update"), post(update_addons))
        .route(
            &at("/addons/{addon}"),
            axum::routing::patch(change_addon).delete(remove_addon),
        )
        .route(&at("/uploads"), post(upload))
        .route(
            &at("/uploads/{upload}"),
            get(upload_state).delete(upload_cancel),
        )
        .route(
            &at("/uploads/{upload}/bytes"),
            axum::routing::patch(upload_bytes),
        )
        .route(&at("/uploads/{upload}/complete"), post(upload_complete))
        .route(
            &at("/modpack"),
            get(modpack).post(install_pack).delete(detach),
        )
        .route(&at("/modpack/changes/{change}"), delete(undo))
        .route(&at("/modpack/export"), get(export))
        .with_state(games)
}

impl Games {
    async fn admin(&self, headers: &HeaderMap) -> Reply<String> {
        Ok(self.identity.admin(headers).await?)
    }
    async fn open(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Game)> {
        let actor = self.admin(headers).await?;
        Ok((actor, self.find(id).await?))
    }
    /// For what only Minecraft has.
    async fn minecraft(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Game)> {
        let (actor, game) = self.open(headers, id).await?;
        if game.steam().is_some() {
            return Err(Fault::missing());
        }
        Ok((actor, game))
    }
    pub(crate) async fn record(&self, actor: &str, action: &str, target: &str) -> Reply<()> {
        let mut db = self.jobs.db.acquire().await?;
        jadro_database::audit(&mut db, actor, action, target).await?;
        Ok(())
    }
    async fn shown(&self, game: &Game) -> Answer {
        let offers = self.offers().await?;
        Ok(Json(self.describe(game, &offers).await))
    }
}

/// Runs work on one server as a job, with the server claimed meanwhile.
macro_rules! job {
    ($games:ident, $actor:ident, $game:ident, $action:expr, $doing:expr, $patience:expr, $work:expr) => {{
        let busy = $games.claim(&$game.id, $doing)?;
        let (machine, id, patience) = (
            $game.machine.clone(),
            $game.id.clone(),
            Duration::from_secs($patience),
        );
        let work = $work;
        let run = async move {
            let result = work.await;
            drop(busy);
            result.map(|value| json!(value))
        };
        $games
            .jobs
            .begin(&machine, &$actor, $action, &id, patience, run)
            .await
    }};
}

/// Modpacks fit any server, so they can be chosen before the server exists.
async fn search_packs(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    games.admin(&headers).await?;
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
    let number = |key: &str, other| get(key).parse().unwrap_or(other);
    let text: String = get("q").chars().take(200).collect();
    let fit = crate::sources::Fit {
        kind: "fabric".into(),
        game: String::new(),
    };
    let found = games.web.search(
        get("source"),
        "modpack",
        &fit,
        &text,
        number("offset", 0),
        number("limit", 20),
    );
    Ok(Json(found.await?))
}
async fn catalog(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    let types = games.web.types().await;
    let mut machines = Vec::new();
    for (id, offer) in games.offers().await? {
        let free = games.free_memory(&id, &offer, "").await?;
        let playit = games.playit_connected(&id).await?;
        machines.push(json!({"id":id,"free_memory_bytes":free << 20,"memory_bytes":offer.memory_mb << 20,"playit":playit,"networks":offer.networks.keys().collect::<Vec<_>>(),"steam":offer.steam}));
    }
    Ok(Json(
        json!({"types":types,"eula_url":"https://aka.ms/MinecraftEULA","machines":machines}),
    ))
}

async fn icon(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Reply<Response> {
    games.admin(&headers).await?;
    let key = query.get("key").ok_or_else(Fault::missing)?;
    let (kind, data) = games.web.picture(key).await?;
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "private, max-age=86400"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];
    Ok((headers, data).into_response())
}

async fn sources(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    let tag = games.web.json(
        "https://api.modrinth.com/v2/tag/loader",
        Duration::from_secs(600),
    );
    let modrinth = if tag.await.is_ok() {
        Value::Null
    } else {
        "unreachable".into()
    };
    let curseforge = if games.web.key().await.is_none() {
        "key_missing".into()
    } else {
        match games.web.curseforge("/games/432", None).await {
            Ok(_) => Value::Null,
            Err(fault) if fault.status == 409 => "key_rejected".into(),
            Err(_) => "unreachable".into(),
        }
    };
    Ok(Json(json!({"items":[
        {"id":"modrinth","name":"Modrinth","available":modrinth.is_null(),"reason":modrinth},
        {"id":"curseforge","name":"CurseForge","available":curseforge.is_null(),"reason":curseforge},
    ],"next_after":null})))
}

#[derive(Deserialize)]
struct Key {
    key: String,
}
async fn set_key(
    State(games): State<Games>,
    Path(source): At<String>,
    headers: HeaderMap,
    Json(Key { key }): Json<Key>,
) -> Reply<StatusCode> {
    let actor = games.admin(&headers).await?;
    let key = key.trim();
    if source != "curseforge" {
        return Err(Fault::missing());
    }
    if key.len() > 200 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Fault::invalid("This doesn't look like a CurseForge key"));
    }
    games.web.set_key(key).await?;
    let action = if key.is_empty() {
        "games.key.remove"
    } else {
        "games.key.set"
    };
    games.record(&actor, action, &source).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn servers(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Queries,
    Query(page): Query<Page>,
) -> Answer {
    games.admin(&headers).await?;
    let removed = query.get("removed").is_some_and(|r| r == "true");
    let offers = games.offers().await?;
    let mut items = Vec::new();
    for game in games.load(None, removed).await? {
        items.push(games.describe(&game, &offers).await);
    }
    Ok(page.of(items))
}
async fn server(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    games.shown(&game).await
}
async fn create(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<Draft>,
) -> Started {
    let actor = games.admin(&headers).await?;
    let game = games.create(draft).await?;
    let (me, id) = (games.clone(), game.id.clone());
    // Answers at once: the new server is in the list and shows its progress there.
    job!(
        games,
        actor,
        game,
        "games.create",
        "installing",
        0,
        async move {
            let result = me.install(&id).await;
            me.explain(&id, result).await.map(|g| json!({"id":g.id}))
        }
    )
}
async fn valheim_options(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    Ok(Json(Games::valheim_options()))
}
async fn create_valheim(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<crate::valheim::Draft>,
) -> Started {
    let actor = games.admin(&headers).await?;
    let game = games.create_valheim(draft).await?;
    let (me, id) = (games.clone(), game.id.clone());
    job!(
        games,
        actor,
        game,
        "games.create",
        "installing",
        0,
        async move {
            let result = me.install(&id).await;
            me.explain(&id, result).await.map(|g| json!({"id":g.id}))
        }
    )
}
async fn valheim(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    if !game.is_valheim() {
        return Err(Fault::missing());
    }
    Ok(Json(games.valheim_settings(&game)))
}
async fn set_valheim(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::valheim::Change>,
) -> Answer {
    let (actor, game) = games.open(&headers, &id).await?;
    if !game.is_valheim() {
        return Err(Fault::missing());
    }
    let next = games.set_valheim(&game, input).await?;
    games.record(&actor, "games.settings", &id).await?;
    Ok(Json(games.valheim_settings(&next)))
}
async fn terraria_options(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    Ok(Json(Games::terraria_options()))
}
async fn create_terraria(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<crate::terraria::Draft>,
) -> Started {
    let actor = games.admin(&headers).await?;
    let game = games.create_terraria(draft).await?;
    let (me, id) = (games.clone(), game.id.clone());
    job!(
        games,
        actor,
        game,
        "games.create",
        "installing",
        0,
        async move {
            let result = me.install(&id).await;
            me.explain(&id, result).await.map(|g| json!({"id":g.id}))
        }
    )
}
impl Games {
    async fn a_terraria(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Game)> {
        let (actor, game) = self.open(headers, id).await?;
        if !game.is_terraria() {
            return Err(Fault::missing());
        }
        Ok((actor, game))
    }
}
async fn terraria(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.a_terraria(&headers, &id).await?;
    Ok(Json(games.terraria_settings(&game)))
}
async fn set_terraria(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::terraria::Change>,
) -> Answer {
    let (actor, game) = games.a_terraria(&headers, &id).await?;
    let next = games.set_terraria(&game, input).await?;
    games.record(&actor, "games.settings", &id).await?;
    Ok(Json(games.terraria_settings(&next)))
}
async fn new_terraria_world(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::terraria::NewWorld>,
) -> Answer {
    let (actor, game) = games.a_terraria(&headers, &id).await?;
    let next = games.new_terraria_world(&game, input).await?;
    games.record(&actor, "games.world.new", &id).await?;
    Ok(Json(games.terraria_settings(&next)))
}
async fn zomboid_options(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    Ok(Json(Games::zomboid_options()))
}
async fn create_zomboid(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<crate::zomboid::Draft>,
) -> Started {
    let actor = games.admin(&headers).await?;
    let game = games.create_zomboid(draft).await?;
    let (me, id) = (games.clone(), game.id.clone());
    job!(
        games,
        actor,
        game,
        "games.create",
        "installing",
        0,
        async move {
            let result = me.install(&id).await;
            me.explain(&id, result).await.map(|g| json!({"id":g.id}))
        }
    )
}
async fn search_zomboid(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    games.admin(&headers).await?;
    let words = query.get("q").map(|q| q.trim()).unwrap_or_default();
    let words: String = words.chars().take(100).collect();
    Ok(Json(json!({"items": games.zomboid_search(&words).await?})))
}
impl Games {
    async fn a_zomboid(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Game)> {
        let (actor, game) = self.open(headers, id).await?;
        if !game.is_zomboid() {
            return Err(Fault::missing());
        }
        Ok((actor, game))
    }
}
async fn zomboid(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.a_zomboid(&headers, &id).await?;
    Ok(Json(games.zomboid_settings(&game).await?))
}
async fn set_zomboid(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::zomboid::Change>,
) -> Answer {
    let (actor, game) = games.a_zomboid(&headers, &id).await?;
    let next = games.set_zomboid(&game, input).await?;
    games.record(&actor, "games.settings", &id).await?;
    Ok(Json(games.zomboid_settings(&next).await?))
}
#[derive(Deserialize)]
struct NewWorld {
    preset: String,
}
async fn new_zomboid_world(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<NewWorld>,
) -> Started {
    let (actor, game) = games.a_zomboid(&headers, &id).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.world.new",
        "saving",
        2,
        async move { me.restart_zomboid(&id, &input.preset).await }
    )
}
async fn zomboid_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
) -> Answer {
    let (_, game) = games.a_zomboid(&headers, &id).await?;
    Ok(Json(games.zomboid_mods(&game).await?))
}
#[derive(Deserialize)]
struct AddMods {
    mods: String,
}
async fn add_zomboid_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<AddMods>,
) -> Answer {
    let (actor, game) = games.a_zomboid(&headers, &id).await?;
    let next = games.add_zomboid_mods(&game, &input.mods).await?;
    games.record(&actor, "games.mods", &id).await?;
    Ok(Json(games.zomboid_mods(&next).await?))
}
async fn set_zomboid_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::zomboid::Mods>,
) -> Answer {
    let (actor, game) = games.a_zomboid(&headers, &id).await?;
    let next = games.set_zomboid_mods(&game, input).await?;
    games.record(&actor, "games.mods", &id).await?;
    Ok(Json(games.zomboid_mods(&next).await?))
}
async fn unturned_options(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.admin(&headers).await?;
    Ok(Json(Games::unturned_options()))
}
async fn create_unturned(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<crate::unturned::Draft>,
) -> Started {
    let actor = games.admin(&headers).await?;
    let game = games.create_unturned(draft).await?;
    let (me, id) = (games.clone(), game.id.clone());
    job!(
        games,
        actor,
        game,
        "games.create",
        "installing",
        0,
        async move {
            let result = me.install(&id).await;
            me.explain(&id, result).await.map(|g| json!({"id":g.id}))
        }
    )
}
async fn search_unturned(
    State(games): State<Games>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    games.admin(&headers).await?;
    let words = query.get("q").map(|q| q.trim()).unwrap_or_default();
    let words: String = words.chars().take(100).collect();
    Ok(Json(json!({"items": games.unturned_search(&words).await?})))
}
impl Games {
    async fn a_unturned(&self, headers: &HeaderMap, id: &str) -> Reply<(String, Game)> {
        let (actor, game) = self.open(headers, id).await?;
        if !game.is_unturned() {
            return Err(Fault::missing());
        }
        Ok((actor, game))
    }
}
async fn unturned(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.a_unturned(&headers, &id).await?;
    Ok(Json(games.unturned_settings(&game).await?))
}
async fn set_unturned(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::unturned::Change>,
) -> Answer {
    let (actor, game) = games.a_unturned(&headers, &id).await?;
    let next = games.set_unturned(&game, input).await?;
    games.record(&actor, "games.settings", &id).await?;
    Ok(Json(games.unturned_settings(&next).await?))
}
#[derive(Deserialize)]
struct NewMap {
    map: String,
}
async fn new_unturned_world(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<NewMap>,
) -> Started {
    let (actor, game) = games.a_unturned(&headers, &id).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.world.new",
        "saving",
        2,
        async move { me.restart_unturned(&id, &input.map).await }
    )
}
async fn unturned_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
) -> Answer {
    let (_, game) = games.a_unturned(&headers, &id).await?;
    Ok(Json(games.unturned_mods(&game).await?))
}
async fn add_unturned_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<AddMods>,
) -> Answer {
    let (actor, game) = games.a_unturned(&headers, &id).await?;
    let next = games.add_unturned_mods(&game, &input.mods).await?;
    games.record(&actor, "games.mods", &id).await?;
    Ok(Json(games.unturned_mods(&next).await?))
}
async fn set_unturned_mods(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::unturned::Mods>,
) -> Answer {
    let (actor, game) = games.a_unturned(&headers, &id).await?;
    let next = games.set_unturned_mods(&game, input).await?;
    games.record(&actor, "games.mods", &id).await?;
    Ok(Json(games.unturned_mods(&next).await?))
}
async fn edit(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Edit>,
) -> Answer {
    let (actor, game) = games.open(&headers, &id).await?;
    let next = games.edit(&game, input).await?;
    games.record(&actor, "games.edit", &id).await?;
    games.shown(&next).await
}
async fn remove(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Started {
    let actor = games.admin(&headers).await?;
    let data = query.get("delete_data").is_some_and(|d| d == "true");
    let mut game = games.load(Some(&id), false).await?;
    if game.is_empty() && data {
        // A kept world can be deleted later.
        game = games.load(Some(&id), true).await?;
    }
    let game = game.pop().ok_or_else(Fault::missing)?;
    if query.get("revision").and_then(|r| r.parse().ok()) != Some(game.revision) {
        return Err(Fault::conflict(
            "The server changed meanwhile. Reload and try again",
        ));
    }
    if data && query.get("confirm_name") != Some(&game.name) {
        return Err(Fault::invalid(
            "Enter the server's name to delete its world and backups",
        ));
    }
    let busy = games.claim(&id, "stopping")?;
    let (me, machine, action) = (
        games.clone(),
        game.machine.clone(),
        if data { "games.delete" } else { "games.remove" },
    );
    games
        .jobs
        .start(&machine, &actor, action, &id, async move {
            me.delete(&game, data, busy).await.map(|()| Value::Null)
        })
        .await
}

#[derive(Deserialize)]
struct Action {
    action: String,
    version: Option<String>,
    reason: Option<String>,
}
async fn act(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Action>,
) -> Started {
    let action = input.action;
    if action == "bring_back" {
        let actor = games.admin(&headers).await?;
        let game = games.bring_back(&id).await?;
        games.record(&actor, "games.bring_back", &id).await?;
        return Ok((StatusCode::ACCEPTED, games.shown(&game).await?));
    }
    let (actor, game) = games.open(&headers, &id).await?;
    perform(games, actor, game, &action, input.version).await
}

/// Does what `act` was asked for. Whoever calls it has checked that `actor` may.
pub(crate) async fn perform(
    games: Games,
    actor: String,
    game: Game,
    action: &str,
    version: Option<String>,
) -> Started {
    let running = games.running(&game);
    let id = game.id.clone();
    let (me, kind) = (games.clone(), format!("games.{action}"));
    let action = action.to_owned();
    match action.as_str() {
        "start" if running => Err(Fault::conflict("The server already runs")),
        "start" => {
            let doing = if game.doc.installed {
                "starting"
            } else {
                "installing"
            };
            job!(games, actor, game, &kind, doing, 15, async move {
                me.start(&id).await
            })
        }
        // Saving a world can take a while; the list shows it meanwhile.
        "stop" | "kill" => job!(games, actor, game, &kind, "stopping", 2, async move {
            me.halt(&id, &action).await
        }),
        "restart" => job!(games, actor, game, &kind, "stopping", 2, async move {
            me.halt(&id, "stop").await?;
            me.check_starved(&id).await?;
            me.start(&id).await
        }),
        "update" if game.steam().is_some() => {
            job!(games, actor, game, &kind, "updating", 2, async move {
                let result = me.update_steam(&id).await;
                me.explain(&id, result).await
            })
        }
        "update" => {
            let version = version.ok_or_else(|| Fault::invalid("Choose a version"))?;
            job!(games, actor, game, &kind, "updating", 2, async move {
                let result = me.update(&id, &version).await;
                me.explain(&id, result).await
            })
        }
        _ => Err(Fault::invalid("Unknown action")),
    }
}

#[derive(Deserialize)]
struct Command {
    command: String,
}
async fn console(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    let (actor, game) = games.open(&headers, &id).await?;
    let call = Call::GameLogs {
        id,
        tail: 500,
        follow: true,
    };
    let session = games.hub.open(&game.machine, &call).await?;
    Ok(ws.max_message_size(4096).on_upgrade(async move |socket| {
        let identity = games.identity.clone();
        let input = move |message| {
            let (games, game, actor) = (games.clone(), game.clone(), actor.clone());
            async move {
                let Message::Text(text) = message else {
                    return Ok(None);
                };
                let Ok(Command { command }) = serde_json::from_str(&text) else {
                    return Err(Fault::invalid("Send {\"command\": \"…\"}"));
                };
                let command = command.trim().trim_start_matches('/');
                let shown: String = command.chars().take(200).collect();
                games
                    .record(&actor, "games.command", &format!("{}: {shown}", game.id))
                    .await?;
                if command == "stop" {
                    // Otherwise the container would start it again.
                    let _busy = games.claim(&game.id, "stopping")?;
                    games.halt(&game.id, "stop").await?;
                } else {
                    games.command(&game, command).await?;
                }
                Ok(None)
            }
        };
        pump(socket, session, identity, headers, false, input).await
    }))
}

async fn events(
    State(games): State<Games>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    games.admin(&headers).await?;
    let mut events = games.events.subscribe();
    Ok(ws.max_message_size(1024).on_upgrade(async move |mut socket| {
        let mut permission = tokio::time::interval(Duration::from_secs(5));
        loop {
            let event = tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => event,
                    // After a gap the client should look at everything again.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => json!({"type":"game.changed"}),
                    Err(_) => break,
                },
                _ = permission.tick() => {
                    if games.admin(&headers).await.is_err() { break }
                    continue;
                }
                message = socket.recv() => match message {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => continue,
                }
            };
            let sent = socket.send(Message::Text(event.to_string().into()));
            if !matches!(tokio::time::timeout(Duration::from_secs(10), sent).await, Ok(Ok(()))) {
                break;
            }
        }
    }))
}

async fn telemetry(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    let after = query.get("after").and_then(|a| a.parse().ok()).unwrap_or(0);
    let items = games.history(&game, after).await?;
    Ok(Json(json!({"items":items,"next_after":null})))
}

macro_rules! lists {
    ($open:ident: $($name:ident)*) => {$(
        async fn $name(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap, Query(page): Query<Page>) -> Answer {
            let (_, game) = games.$open(&headers, &id).await?;
            Ok(page.of(games.$name(&game).await?))
        }
    )*};
}
lists! { open: players worlds backups }
lists! { minecraft: properties configs addons }

#[derive(Deserialize)]
struct Name {
    name: String,
}
async fn add_player(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(Name { name }): Json<Name>,
) -> Reply<StatusCode> {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    games.add_player(&game, name.trim()).await?;
    games
        .record(
            &actor,
            "games.player.add",
            &format!("{id}: {}", name.trim()),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn act_on_player(
    State(games): State<Games>,
    Path((id, player)): At<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Action>,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    games
        .act_on_player(&game, &player, &input.action, input.reason.as_deref())
        .await?;
    games
        .record(
            &actor,
            &format!("games.player.{}", input.action),
            &format!("{id}: {player}"),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn activate(
    State(games): State<Games>,
    Path((id, world)): At<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    games.activate(&game, &world).await?;
    games.record(&actor, "games.world", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn set_properties(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<BTreeMap<String, Value>>,
) -> Reply<StatusCode> {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let changes = input.into_iter().map(|(key, value)| match value {
        Value::String(text) => (key, text),
        other => (key, other.to_string()),
    });
    games.set_properties(&game, changes.collect()).await?;
    games.record(&actor, "games.settings", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn config(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    let path = query.get("path").ok_or_else(Fault::missing)?;
    Ok(Json(games.config(&game, path, false).await?))
}
#[derive(Deserialize)]
struct Save {
    path: String,
    text: String,
    revision: String,
}
async fn save_config(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Save>,
) -> Answer {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let saved = games
        .save_config(&game, &input.path, &input.text, &input.revision, false)
        .await?;
    games
        .record(&actor, "games.config", &format!("{id}: {}", input.path))
        .await?;
    Ok(Json(saved))
}

async fn back_up(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Started {
    let (actor, game) = games.open(&headers, &id).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.backup",
        "backing up",
        20,
        async move { me.back_up(&game, "manual").await }
    )
}
async fn remove_backup(
    State(games): State<Games>,
    Path((id, backup)): At<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    let _busy = games.claim(&id, "backing up")?;
    games.remove_backup(&game, &backup).await?;
    games
        .record(&actor, "games.backup.remove", &format!("{id}: {backup}"))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn restore(
    State(games): State<Games>,
    Path((id, backup)): At<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let (actor, game) = games.open(&headers, &id).await?;
    if games.running(&game) {
        return Err(Fault::conflict("Stop the server first"));
    }
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.restore",
        "updating",
        20,
        async move { me.restore(&game, &backup).await }
    )
}

async fn schedules(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    Ok(Json(json!({"items":game.doc.schedules,"next_after":null})))
}
async fn set_schedules(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(list): Json<Vec<Schedule>>,
) -> Answer {
    let (actor, game) = games.open(&headers, &id).await?;
    let list = games.set_schedules(&game, list).await?;
    games.record(&actor, "games.schedules", &id).await?;
    Ok(Json(json!({"items":list,"next_after":null})))
}

async fn search(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
    let number = |key: &str, other| get(key).parse().unwrap_or(other);
    let text: String = get("q").chars().take(200).collect();
    let found = games.search_addons(
        &game,
        get("source"),
        get("kind"),
        &text,
        number("offset", 0),
        number("limit", 30),
    );
    Ok(Json(found.await?))
}
async fn versions(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
    Query(page): Query<Page>,
) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    let get = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
    Ok(page.of(games
        .addon_versions(&game, get("source"), get("project"), get("kind"))
        .await?))
}
async fn plan(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(choice): Json<Choice>,
) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    Ok(Json(games.plan(&game, &choice).await?))
}

/// Mods need a folder to go to, which the first installation makes.
fn installed(game: &Game) -> Reply<()> {
    if game.doc.installed {
        Ok(())
    } else {
        Err(Fault::conflict("Wait until the server is installed"))
    }
}

async fn add(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(choice): Json<Choice>,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    installed(&game)?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.addon.add",
        "changing mods",
        20,
        async move { me.add(&game, &choice).await }
    )
}
async fn update_addons(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    installed(&game)?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.addon.update",
        "changing mods",
        20,
        async move { me.update_addons(&game).await }
    )
}
#[derive(Deserialize)]
struct Change {
    enabled: Option<bool>,
    version: Option<String>,
    pinned: Option<bool>,
}
async fn change_addon(
    State(games): State<Games>,
    Path((id, addon)): At<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Change>,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let found = games.addon(&game, &addon).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.addon.change",
        "changing mods",
        20,
        async move {
            if let Some(pinned) = input.pinned {
                let next = crate::addons::Addon {
                    pinned,
                    ..found.2.clone()
                };
                me.store_addon(&game.id, &found.1, &next).await?;
            }
            if let Some(enabled) = input.enabled {
                me.enable_addon(&game, me.addon(&game, &addon).await?, enabled)
                    .await?;
            }
            if let Some(version) = input.version {
                me.move_addon(&game, me.addon(&game, &addon).await?, &version)
                    .await?;
            }
            Ok(())
        }
    )
}
async fn remove_addon(
    State(games): State<Games>,
    Path((id, addon)): At<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let found = games.addon(&game, &addon).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.addon.remove",
        "changing mods",
        20,
        async move { me.delete_addon(&game, found).await }
    )
}

#[derive(Deserialize)]
struct NewUpload {
    path: String,
    size: u64,
    /// For the server's folder or a world, not as a mod or modpack.
    #[serde(default)]
    files: bool,
}
async fn upload(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<NewUpload>,
) -> Answer {
    games.open(&headers, &id).await?;
    let upload = games
        .upload_start(&id, &input.path, input.size, input.files)
        .await?;
    games.upload_json(&id, &upload).await
}
async fn upload_state(
    State(games): State<Games>,
    Path((id, upload)): At<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    games.open(&headers, &id).await?;
    games.upload_json(&id, &upload).await
}
async fn upload_cancel(
    State(games): State<Games>,
    Path((id, upload)): At<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    games.open(&headers, &id).await?;
    // Only an upload of this server.
    let _known = games.upload_json(&id, &upload).await?;
    games.drop_upload(&upload).await;
    Ok(StatusCode::NO_CONTENT)
}
async fn upload_bytes(
    State(games): State<Games>,
    Path((id, upload)): At<(String, String)>,
    headers: HeaderMap,
    data: Bytes,
) -> Answer {
    games.open(&headers, &id).await?;
    let offset = headers
        .get("upload-offset")
        .and_then(|o| o.to_str().ok()?.parse().ok());
    let offset =
        offset.ok_or_else(|| Fault::invalid("Say where the bytes go with Upload-Offset"))?;
    games.upload_bytes(&id, &upload, offset, &data).await?;
    games.upload_json(&id, &upload).await
}
async fn upload_complete(
    State(games): State<Games>,
    Path((id, upload)): At<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    let (actor, _) = games.open(&headers, &id).await?;
    let hash = headers
        .get("jadro-file-sha256")
        .and_then(|h| h.to_str().ok());
    let hash = hash.ok_or_else(|| Fault::invalid("Send the file's SHA-256"))?;
    games.upload_end(&id, &upload, hash).await?;
    games.record(&actor, "games.upload", &id).await?;
    games.upload_json(&id, &upload).await
}
impl Games {
    async fn upload_json(&self, game: &str, id: &str) -> Answer {
        let uploads = self.uploads.lock().await;
        let upload = uploads
            .get(id)
            .filter(|u| u.game == game)
            .ok_or_else(Fault::missing)?;
        Ok(Json(
            json!({"id":id,"offset":upload.offset,"size":upload.size,"path":upload.name}),
        ))
    }
}

async fn modpack(State(games): State<Games>, Path(id): At<String>, headers: HeaderMap) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    Ok(Json(games.modpack(&game).await?))
}
#[derive(Deserialize)]
struct PackChoice {
    #[serde(flatten)]
    choice: Choice,
    #[serde(default = "yes")]
    keep_changes: bool,
}
fn yes() -> bool {
    true
}
async fn install_pack(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<PackChoice>,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    if games.running(&game) {
        return Err(Fault::conflict("Stop the server first"));
    }
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.modpack.install",
        "installing",
        20,
        async move {
            let result = me
                .install_pack(&id, &input.choice, input.keep_changes)
                .await;
            me.explain(&id, result).await
        }
    )
}
async fn detach(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let _busy = games.claim(&id, "changing mods")?;
    games.detach_pack(&game).await?;
    games.record(&actor, "games.modpack.forget", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn undo(
    State(games): State<Games>,
    Path((id, change)): At<(String, String)>,
    headers: HeaderMap,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.modpack.undo",
        "changing mods",
        20,
        async move { me.undo_change(&game, &change).await }
    )
}
async fn export(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
) -> Reply<Response> {
    let (_, game) = games.minecraft(&headers, &id).await?;
    let _busy = games.claim(&id, "changing mods")?;
    let (scratch, path, name) = games.export_pack(&game).await?;
    send(scratch, path, &name, "application/x-modrinth-modpack+zip").await
}

/// A file for the person's Downloads folder.
async fn send(
    scratch: crate::web::Scratch,
    path: std::path::PathBuf,
    name: &str,
    kind: &str,
) -> Reply<Response> {
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(crate::web::disk)?;
    let size = file.metadata().await.map_err(crate::web::disk)?.len();
    // The open file outlives its folder.
    drop(scratch);
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '%') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut exact = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            exact.push(byte.into());
        } else {
            exact.push_str(&format!("%{byte:02X}"));
        }
    }
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::CONTENT_LENGTH, size.to_string()),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{exact}"),
        ),
    ];
    Ok((
        headers,
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
    )
        .into_response())
}

const BINARY: &str = "application/octet-stream";

fn path_of(query: &HashMap<String, String>) -> &str {
    query.get("path").map(String::as_str).unwrap_or_default()
}
async fn files(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    let items = games.folder(&game, path_of(&query)).await?;
    Ok(Json(json!({"items":items,"next_after":null})))
}
async fn text(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Answer {
    let (_, game) = games.open(&headers, &id).await?;
    Ok(Json(games.config(&game, path_of(&query), true).await?))
}
async fn save_text(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Save>,
) -> Answer {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    games.may_change(&game, &input.path)?;
    let saved = games
        .save_config(&game, &input.path, &input.text, &input.revision, true)
        .await?;
    games
        .record(&actor, "games.file.edit", &format!("{id}: {}", input.path))
        .await?;
    Ok(Json(saved))
}
async fn download(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Query(query): Queries,
) -> Reply<Response> {
    let (actor, game) = games.open(&headers, &id).await?;
    let path = path_of(&query);
    let (scratch, file, name) = games.take(&game, path).await?;
    games
        .record(&actor, "games.file.download", &format!("{id}: {path}"))
        .await?;
    send(scratch, file, &name, BINARY).await
}
#[derive(Deserialize)]
struct Folder {
    path: String,
}
async fn make_folder(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Folder>,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    games.make_folder(&game, &input.path).await?;
    games
        .record(
            &actor,
            "games.file.folder",
            &format!("{id}: {}", input.path),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
struct Move {
    from: String,
    to: String,
}
async fn move_file(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Move>,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    games.move_file(&game, &input.from, &input.to).await?;
    let what = format!("{id}: {} to {}", input.from, input.to);
    games.record(&actor, "games.file.move", &what).await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
struct Delete {
    paths: Vec<String>,
}
async fn delete_files(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Delete>,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    let shown: Vec<_> = input.paths.iter().take(10).cloned().collect();
    let what = format!("{id}: {} ({})", shown.join(", "), input.paths.len());
    games.delete_files(&game, input.paths).await?;
    games.record(&actor, "games.file.delete", &what).await?;
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
struct Place {
    upload: String,
    path: String,
    #[serde(default)]
    replace: bool,
}
async fn place_upload(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Place>,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    games
        .place_upload(&game, &input.upload, &input.path, input.replace)
        .await?;
    games
        .record(
            &actor,
            "games.file.upload",
            &format!("{id}: {}", input.path),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn unpack_upload(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<Place>,
) -> Started {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.file.unpack",
        "saving",
        20,
        async move { me.unpack_upload(&game, &input.upload, &input.path).await }
    )
}
async fn check_world(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::files::WorldOrder>,
) -> Answer {
    let (_, game) = games.minecraft(&headers, &id).await?;
    installed(&game)?;
    Ok(Json(games.check_world(&game, &input.upload).await?))
}
async fn bring_world(
    State(games): State<Games>,
    Path(id): At<String>,
    headers: HeaderMap,
    Json(input): Json<crate::files::WorldOrder>,
) -> Started {
    let (actor, game) = games.minecraft(&headers, &id).await?;
    installed(&game)?;
    if games.running(&game) {
        return Err(Fault::conflict("Stop the server first"));
    }
    let me = games.clone();
    job!(
        games,
        actor,
        game,
        "games.world.upload",
        "updating",
        20,
        async move { me.bring_world(&game, &input).await }
    )
}
async fn download_world(
    State(games): State<Games>,
    Path((id, world)): At<(String, String)>,
    headers: HeaderMap,
) -> Reply<Response> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    let (scratch, file, name) = games.take_world(&game, &world).await?;
    games
        .record(&actor, "games.world.download", &format!("{id}: {world}"))
        .await?;
    send(scratch, file, &name, "application/zip").await
}
async fn delete_world(
    State(games): State<Games>,
    Path((id, world)): At<(String, String)>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let (actor, game) = games.open(&headers, &id).await?;
    installed(&game)?;
    games.delete_world(&game, &world).await?;
    games
        .record(&actor, "games.world.delete", &format!("{id}: {world}"))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
