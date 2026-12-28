use super::{Core, audit};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{delete, get, post},
};
use jadro_common::{
    digest,
    http::{Api, ApiError},
    token,
};
use jadro_containers::contract::{Operation, valid_template};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Duration;
use uuid::Uuid;

pub(super) fn router(core: Core) -> Router {
    Router::new()
        .merge(jadro_drive::routes(
            core.drive.clone(),
            core.clone(),
            core.db.clone(),
        ))
        .merge(jadro_drive::workspace_admin_routes(
            core.drive.clone(),
            core.identity.clone(),
            core.db.clone(),
        ))
        .merge(jadro_drive::photo_folder_routes(
            core.drive.clone(),
            core.clone(),
            core.db.clone(),
        ))
        .merge(jadro_drive::copy_job_routes(
            core.drive.clone(),
            core.clone(),
            core.db.clone(),
        ))
        .merge(jadro_backup::request_routes(
            core.identity.clone(),
            core.db.clone(),
            jadro_backup::manual_configured(),
        ))
        .merge(jadro_backup::retention_routes(
            core.identity.clone(),
            core.db.clone(),
            cfg!(target_os = "linux")
                && std::env::var("JADRO_BACKUP_MANAGE_RETENTION").as_deref() == Ok("1"),
        ))
        .merge(jadro_backup::schedule_routes(
            core.identity.clone(),
            core.db.clone(),
            jadro_backup::schedule_configured(),
        ))
        .merge(jadro_backup::restore_routes(
            core.identity.clone(),
            core.db.clone(),
        ))
        .merge(core.identity.clone().routes())
        .merge(jadro_media::routes(core.identity.clone(), core.db.clone()))
        .merge(jadro_media::library_routes(
            core.identity.clone(),
            core.db.clone(),
        ))
        .merge(jadro_media::download_routes(
            core.identity.clone(),
            core.db.clone(),
        ))
        .merge(jadro_media::request_routes(
            core.identity.clone(),
            core.db.clone(),
        ))
        .merge(jadro_containers::routes(
            core.identity.clone(),
            core.jobs(),
            core.hub.clone(),
        ))
        .merge(
            core.games
                .clone()
                .map(jadro_games::routes)
                .unwrap_or_default(),
        )
        .merge(core.tasks().routes())
        .merge(jadro_system::routes(
            core.identity.clone(),
            core.jobs(),
            core.hub.clone(),
            core.clone(),
        ))
        .merge(jadro_backup::destination_routes(core.identity.clone()))
        .merge(jadro_backup::offsite_routes(core.identity.clone()))
        .merge(jadro_backup::routes(
            core.identity.clone(),
            "/var/lib/jadro-backup-status/latest.json".into(),
        ))
        .route("/healthz", get(health))
        .route("/readyz", get(ready))
        .route(
            "/v1/drive/shared/policy/reload",
            post(reload_drive_shared_policy),
        )
        .route("/v1/enrollment", post(enrollment))
        .route("/v1/machines", get(machines))
        .route("/v1/machines/{machine}", delete(remove_machine))
        .route("/v1/identity/capabilities", get(account_capabilities))
        .route("/v1/account", get(account_profile))
        .route("/v1/audit", get(history))
        .route("/v1/grants/{id}", delete(revoke))
        .route("/v1/machines/{machine}/grants", post(grant))
        .route("/v1/machines/{machine}/capabilities", get(capabilities))
        .route("/v1/machines/{machine}/telemetry", get(telemetry))
        .route("/v1/machines/{machine}/jobs", post(queue))
        .route("/v1/machines/{machine}/jobs/{id}", get(job))
        .route("/v1/machines/{machine}/notifications", get(notifications))
        .route("/v1/machines/{machine}/workloads", get(list_workloads))
        .route(
            "/v1/machines/{machine}/workloads/inventory",
            get(container_inventory),
        )
        .route(
            "/v1/machines/{machine}/workloads/{template}/jobs",
            post(queue_workload),
        )
        .route(
            "/v1/machines/{machine}/workload-jobs/{id}",
            get(workload_job),
        )
        .route("/v1/machines/{machine}/events", get(events))
        .layer(DefaultBodyLimit::max(8192))
        .layer(axum::middleware::from_fn_with_state(
            core.identity.clone(),
            jadro_identity::protect_browser,
        ))
        .with_state(core.clone())
}

async fn reload_drive_shared_policy(
    State(core): State<Core>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = core.identity.admin(&headers).await?;
    let drives = core.drive.as_ref().ok_or(ApiError(StatusCode::NOT_FOUND))?;
    drives
        .reload_shared_policy(&core.db, &actor)
        .await
        .map_err(ApiError)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn enrollment(State(core): State<Core>, headers: HeaderMap) -> Api<Json<Value>> {
    let actor = core.identity.admin(&headers).await?;
    let token = token();
    let mut tx = core.db.begin().await?;
    sqlx::query("INSERT INTO enrollment(token_hash,expires_at) VALUES(?,unixepoch()+900)")
        .bind(digest(&token))
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, &actor, "enrollment.issued", "enrollment").await?;
    tx.commit().await?;
    Ok(Json(json!({"token":token,"expires_in_seconds":900})))
}

/// Forgets a machine with its readings, jobs and grants. One that still has servers is refused:
/// their worlds are on it.
async fn remove_machine(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, jadro_link::Fault> {
    let actor = core.identity.admin(&headers).await?;
    let mut tx = core.db.begin().await?;
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM machines WHERE id=?")
        .bind(&machine)
        .fetch_optional(&mut *tx)
        .await?;
    let name = name.ok_or_else(jadro_link::Fault::missing)?;
    let servers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM games WHERE machine_id=?1 AND removed_at IS NULL)
              + (SELECT count(*) FROM ark_maps WHERE machine_id=?1)",
    )
    .bind(&machine)
    .fetch_one(&mut *tx)
    .await?;
    if servers > 0 {
        let what = if servers == 1 { "server" } else { "servers" };
        return Err(jadro_link::Fault::conflict(format!(
            "{name} still has {servers} game {what}. Delete them first"
        )));
    }
    // Every table that points at machines, so a new one can't be forgotten here.
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT m.name, f.\"from\" FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) f
         WHERE m.type='table' AND f.\"table\"='machines'",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (table, column) in tables {
        // Names from the schema itself, never from outside.
        let query = format!("DELETE FROM \"{table}\" WHERE \"{column}\"=?");
        sqlx::query(&query).bind(&machine).execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM machines WHERE id=?")
        .bind(&machine)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        &actor,
        "machine.removed",
        &format!("{name} ({machine})"),
    )
    .await?;
    tx.commit().await?;
    core.hub.close(&machine);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Grant {
    capability: String,
    ttl_seconds: i64,
}

async fn grant(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(grant): Json<Grant>,
) -> Api<Json<Value>> {
    let actor = core.identity.admin(&headers).await?;
    if !matches!(grant.capability.as_str(), "monitor" | "diagnostics")
        || !(1..=86400).contains(&grant.ttl_seconds)
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let token = token();
    let hash = digest(&token);
    let mut tx = core.db.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO grants(token_hash,machine_id,capability,expires_at)
        SELECT ?,id,?,unixepoch()+? FROM machines WHERE id=?",
    )
    .bind(&hash)
    .bind(&grant.capability)
    .bind(grant.ttl_seconds)
    .bind(&machine)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    audit(&mut tx, &actor, "grant.issued", &machine).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"token":token,"grant_id":hash,"expires_in_seconds":grant.ttl_seconds}),
    ))
}

async fn revoke(
    State(core): State<Core>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = core.identity.admin(&headers).await?;
    let mut tx = core.db.begin().await?;
    let machine: Option<String> =
        sqlx::query_scalar("DELETE FROM grants WHERE token_hash=? RETURNING machine_id")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let machine = machine.ok_or(ApiError(StatusCode::NOT_FOUND))?;
    audit(&mut tx, &actor, "grant.revoked", &machine).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Page {
    limit: Option<u32>,
    after: Option<i64>,
}
impl Page {
    fn limit(&self) -> u32 {
        self.limit.unwrap_or(50).clamp(1, 100)
    }
    fn after(&self) -> i64 {
        self.after.unwrap_or(0).max(0)
    }
}

async fn account_profile(State(core): State<Core>, headers: HeaderMap) -> Api<Json<Value>> {
    let (id, template, infrastructure) = core.identity.account_access(&headers).await?;
    let account_admin = matches!(template.as_str(), "owner" | "administrator");
    let identity = id != "bootstrap-admin";
    let mut capabilities = Vec::new();
    if account_admin {
        capabilities.extend([
            "server.overview",
            "server.admin",
            "machines.manage",
            "workloads.manage",
            "audit.view",
            "backups.manage",
            "tasks.manage",
            "automation.manage",
            "accounts.manage",
            "devices.manage",
        ]);
        if core.drive.is_some() {
            capabilities.push("drive.manageWorkspaces");
            capabilities.extend(["shares.definitions", "shares.accessPreview"]);
        }
        let offered = jadro_containers::capabilities(&core.db).await?;
        let games = core.games.is_some();
        capabilities.extend(offered.iter().filter(|c| games || !c.starts_with("games.")));
        capabilities.extend(jadro_system::capabilities(&core.db).await?);
    }
    if account_admin && jadro_backup::schedule_configured() {
        capabilities.push("backups.schedule");
    }
    if identity && account_admin && jadro_media::downloads_configured() {
        capabilities.push("media.downloads");
    }
    if account_admin && jadro_media::libraries_configured() {
        capabilities.push("media.manage");
    }
    if infrastructure {
        capabilities.extend([
            "machines.view",
            "monitor.view",
            "notifications.infrastructure",
        ]);
        let diagnostics = account_admin
            || sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM operator_machines WHERE operator_id=? AND capability='diagnostics')",
            )
            .bind(&id)
            .fetch_one(&core.db)
            .await?;
        if diagnostics {
            capabilities.push("diagnostics.run");
        }
    }
    let (username, groups) = if identity {
        capabilities.extend(["devices.self", "media.request"]);
        if jadro_media::can_watch(&core.db, &id).await {
            capabilities.push("media.watch");
        }
        if account_admin || jadro_media::can_approve_requests(&core.db, &id).await? {
            capabilities.push("media.approveRequests");
        }
        // Administrators have the pages of `games.manage` instead.
        if !account_admin
            && let Some(games) = &core.games
            && games
                .shared_with(&id)
                .await
                .map_err(|fault| ApiError(fault.status))?
        {
            capabilities.push("games.assigned");
        }
        if core.drive.is_some() && core.identity.drive_allowed(&id).await? {
            capabilities.extend([
                "drive.personal",
                "drive.shared",
                "photos.favorites",
                "photos.albums",
                "photos.heic",
                "photos.changes",
                "drive.archive",
                "drive.sharedEvents",
                "drive.directoryWatch",
            ]);
            if cfg!(target_os = "linux") {
                capabilities.push("drive.sharedPurge");
            }
        }
        let username: String =
            sqlx::query_scalar("SELECT username FROM operators WHERE id=? AND disabled_at IS NULL")
                .bind(&id)
                .fetch_optional(&core.db)
                .await?
                .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        let groups: Vec<String> = sqlx::query_scalar(
            "SELECT group_id FROM identity_group_members WHERE operator_id=? ORDER BY group_id",
        )
        .bind(&id)
        .fetch_all(&core.db)
        .await?;
        (username, groups)
    } else {
        (id.clone(), Vec::new())
    };
    Ok(Json(json!({
        "id":id,
        "username":username,
        "display_name":username,
        "account_type":template,
        "capabilities":capabilities,
        "groups":groups
    })))
}

async fn account_capabilities(State(core): State<Core>, headers: HeaderMap) -> Api<Json<Value>> {
    let (operator, template, infrastructure) = core.identity.account_access(&headers).await?;
    let admin = matches!(template.as_str(), "owner" | "administrator");
    Ok(Json(json!({
        "operator_id":operator,
        "account_template":template,
        "permissions":{
            "drive":core.drive.is_some() && core.identity.drive_allowed(&operator).await?,
            "media":operator != "bootstrap-admin" && jadro_media::can_watch(&core.db, &operator).await,
            "infrastructure":infrastructure,
            "administration":admin
        }
    })))
}

async fn machines(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    let hash = jadro_identity::Identity::header_hash(&headers)?;
    let (allow_all, actor) = if core.identity.is_admin(&hash) {
        (true, String::new())
    } else {
        let (id, role) = core
            .identity
            .session(&hash)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        (role == "admin", id)
    };
    let rows = sqlx::query(
        "SELECT rowid,* FROM machines WHERE rowid>? AND
        (? OR id IN (SELECT m.machine_id FROM operator_machines m JOIN operators o ON o.id=m.operator_id
            WHERE m.operator_id=? AND o.account_template IS NULL AND o.disabled_at IS NULL))
        ORDER BY rowid LIMIT ?",
    )
    .bind(page.after())
    .bind(allow_all)
    .bind(actor)
    .bind(page.limit())
    .fetch_all(&core.db)
    .await?;
    Ok(Json(
        json!({"next_after":rows.last().map(|row| row.get::<i64,_>("rowid")),
        "items":rows.iter().map(|row| json!({
            "id":row.get::<String,_>("id"), "name":row.get::<String,_>("name"),
            "platform":row.get::<String,_>("platform"),"cpu_model":row.get::<String,_>("cpu_model"),
            "logical_cores":row.get::<i64,_>("logical_cores"), "memory_bytes":row.get::<i64,_>("memory_bytes"),
            "offline_at":row.get::<Option<i64>,_>("offline_at"),
            "last_seen":row.get::<Option<i64>,_>("last_seen"),
            "shows":shows(row.get::<Option<String>,_>("live"))
        })).collect::<Vec<_>>()}),
    ))
}

/// Which pages about the system itself a machine has.
fn shows(live: Option<String>) -> Vec<&'static str> {
    let live: Value = live
        .and_then(|l| serde_json::from_str(&l).ok())
        .unwrap_or_default();
    let all = ["processes", "services", "terminal"].into_iter();
    let mut shown: Vec<_> = all.filter(|w| live["system"][*w] == true).collect();
    if live["containers"] == true {
        shown.push("containers");
    }
    shown
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum HistoryOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Deserialize)]
struct HistoryPage {
    limit: Option<u32>,
    after: Option<i64>,
    #[serde(default)]
    order: HistoryOrder,
    before: Option<i64>,
    since: Option<i64>,
    until: Option<i64>,
    /// For telemetry: only the last reading of each stretch of this many seconds.
    every: Option<i64>,
}

impl HistoryPage {
    fn limit(&self) -> u32 {
        self.limit.unwrap_or(50).clamp(1, 100)
    }

    fn bounds(&self) -> Api<(i64, i64, i64)> {
        let since = self.since.unwrap_or(i64::MIN);
        let until = self.until.unwrap_or(i64::MAX);
        let cursor = match self.order {
            HistoryOrder::Asc if self.before.is_none() => self.after.unwrap_or(0).max(0),
            HistoryOrder::Desc if self.after.is_none() => match self.before {
                Some(before) if before > 0 => before - 1,
                None => i64::MAX,
                _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
            },
            _ => return Err(ApiError(StatusCode::BAD_REQUEST)),
        };
        if since > until {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        Ok((cursor, since, until))
    }

    fn query(&self, select: &str, timestamp: &str) -> String {
        let (cursor, order) = match self.order {
            HistoryOrder::Asc => (">", "ASC"),
            HistoryOrder::Desc => ("<=", "DESC"),
        };
        format!(
            "{select} AND id {cursor} ? AND {timestamp} BETWEEN ? AND ? ORDER BY id {order} LIMIT ?"
        )
    }

    fn response(&self, items: Vec<Value>, cursor: Option<i64>) -> Json<Value> {
        Json(match self.order {
            HistoryOrder::Asc => json!({"items":items,"next_after":cursor}),
            HistoryOrder::Desc => json!({"items":items,"next_before":cursor}),
        })
    }
}

async fn telemetry(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Query(page): Query<HistoryPage>,
) -> Api<Json<Value>> {
    core.identity.authorize(&headers, &machine, false).await?;
    let (cursor, since, until) = page.bounds()?;
    let every = page.every.unwrap_or(1);
    if !(1..=86400).contains(&every) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    // A long time as a chart needs few of its readings.
    let query = page.query(
        "SELECT id,recorded_at,payload FROM samples WHERE machine_id=?
         AND (?=1 OR id IN (SELECT max(id) FROM samples WHERE machine_id=? AND recorded_at BETWEEN ? AND ? GROUP BY recorded_at/?))",
        "recorded_at",
    );
    let rows = sqlx::query_as::<_, (i64, i64, String)>(&query)
        .bind(&machine)
        .bind(every)
        .bind(&machine)
        .bind(since)
        .bind(until)
        .bind(every)
        .bind(cursor)
        .bind(since)
        .bind(until)
        .bind(page.limit())
        .fetch_all(&core.db)
        .await?;
    let items = rows
        .iter()
        .map(|(id, at, data)| {
            serde_json::from_str::<Value>(data)
                .map(|payload| json!({"id":id,"recorded_at":at,"sample":payload}))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(page.response(items, rows.last().map(|row| row.0)))
}

async fn history(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(page): Query<HistoryPage>,
) -> Api<Json<Value>> {
    core.identity.admin(&headers).await?;
    let (cursor, since, until) = page.bounds()?;
    let query = page.query(
        "SELECT id,at,actor,action,target FROM audit WHERE 1=1",
        "at",
    );
    let rows = sqlx::query_as::<_, (i64, i64, String, String, String)>(&query)
        .bind(cursor)
        .bind(since)
        .bind(until)
        .bind(page.limit())
        .fetch_all(&core.db)
        .await?;
    let items = rows.iter()
        .map(|(id,at,actor,action,target)| json!({"id":id,"at":at,"actor":actor,"action":action,"target":target}))
        .collect();
    Ok(page.response(items, rows.last().map(|row| row.0)))
}

#[derive(Deserialize)]
struct JobInput {
    action: String,
}

async fn queue(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Json(input): Json<JobInput>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = core.identity.authorize(&headers, &machine, true).await?;
    if input.action != "system-summary" {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    enqueue(&core, &machine, &actor, None).await
}

async fn enqueue(
    core: &Core,
    machine: &str,
    actor: &str,
    workload: Option<(Operation, &str)>,
) -> Api<(StatusCode, Json<Value>)> {
    let id = Uuid::new_v4().to_string();
    let mut tx = core.db.begin_with("BEGIN IMMEDIATE").await?;
    let (templates, pause_resume): (String, bool) =
        sqlx::query_as("SELECT docker_templates,docker_pause_resume FROM machines WHERE id=?")
            .bind(machine)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let workload_action = if let Some((operation, template)) = workload {
        let templates: Vec<String> = serde_json::from_str(&templates)
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
        if !templates.iter().any(|candidate| candidate == template) {
            return Err(ApiError(StatusCode::NOT_FOUND));
        }
        if operation.requires_pause_resume() && !pause_resume {
            return Err(ApiError(StatusCode::CONFLICT));
        }
        Some(format!("docker:{}:{template}", operation.name()))
    } else {
        None
    };
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE machine_id=? AND state IN ('queued','running')",
    )
    .bind(machine)
    .fetch_one(&mut *tx)
    .await?;
    if pending >= 100 {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS));
    }
    sqlx::query("INSERT INTO jobs(id,machine_id,workload_action,workload_template,action,state) VALUES(?,?,?,?,'system-summary','queued')")
        .bind(&id)
        .bind(machine)
        .bind(workload_action.as_deref())
        .bind(workload.map(|(_,template)|template))
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        if workload_action.is_some() {
            "docker.job_queued"
        } else {
            "job.queued"
        },
        &id,
    )
    .await?;
    tx.commit().await?;
    core.emit(machine, "job.updated", json!({"id":id,"state":"queued"}));
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id":id,"state":"queued"})),
    ))
}

async fn list_workloads(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.identity.admin(&headers).await?;
    let (templates, pause_resume): (String, bool) =
        sqlx::query_as("SELECT docker_templates,docker_pause_resume FROM machines WHERE id=?")
            .bind(&machine)
            .fetch_optional(&core.db)
            .await?
            .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let templates: Vec<String> = serde_json::from_str(&templates)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let operations: Vec<_> = Operation::supported(pause_resume).collect();
    Ok(Json(json!({"templates":templates,"operations":operations})))
}

async fn container_inventory(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.identity.admin(&headers).await?;
    let (record, observed_at, fresh): (Option<String>, Option<i64>, bool) = sqlx::query_as(
        "SELECT container_inventory,container_inventory_at,
             coalesce(container_inventory_at > unixepoch()-360,0)
             FROM machines WHERE id=?",
    )
    .bind(&machine)
    .fetch_optional(&core.db)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let Some(record) = record else {
        return Ok(Json(
            json!({"status":"unsupported","observed_at":null,"items":[]}),
        ));
    };
    let record: Value =
        serde_json::from_str(&record).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let status = match (fresh, record["available"].as_bool()) {
        (false, _) => "stale",
        (true, Some(true)) => "ready",
        (true, Some(false)) => "unavailable",
        _ => return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR)),
    };
    Ok(Json(
        json!({"status":status,"observed_at":observed_at,"items":record["items"]}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadInput {
    operation: Operation,
}

async fn queue_workload(
    State(core): State<Core>,
    Path((machine, template)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<WorkloadInput>,
) -> Api<(StatusCode, Json<Value>)> {
    let actor = core.identity.admin(&headers).await?;
    if !valid_template(&template) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    enqueue(&core, &machine, &actor, Some((input.operation, &template))).await
}

async fn workload_job(
    State(core): State<Core>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.identity.admin(&headers).await?;
    let row: Option<(String,String,i64,Option<String>,i64)> = sqlx::query_as(
        "SELECT workload_action,state,attempts,output,updated_at FROM jobs WHERE id=? AND machine_id=? AND workload_action IS NOT NULL"
    ).bind(&id).bind(&machine).fetch_optional(&core.db).await?;
    let Some((action, state, attempts, output, updated_at)) = row else {
        let job = core.jobs().find(&machine, &id).await;
        return job.map(Json).map_err(|fault| ApiError(fault.status));
    };
    Ok(Json(
        json!({"id":id,"action":action,"state":state,"attempts":attempts,"output":output,"updated_at":updated_at}),
    ))
}

async fn job(
    State(core): State<Core>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.identity.authorize(&headers, &machine, false).await?;
    let (action, state, attempts, output, updated_at): (String, String, i64, Option<String>, i64) =
        sqlx::query_as(
            "SELECT action,state,attempts,output,updated_at FROM jobs WHERE id=? AND machine_id=? AND workload_action IS NULL",
        )
        .bind(&id)
        .bind(&machine)
        .fetch_optional(&core.db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Ok(Json(
        json!({"id":id,"action":action,"state":state,"attempts":attempts,"output":output,"updated_at":updated_at}),
    ))
}

async fn events(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Api<Response> {
    core.identity.authorize(&headers, &machine, false).await?;
    let mut receiver = core.events.subscribe();
    Ok(ws.max_message_size(1024).max_frame_size(1024).on_upgrade(move |mut socket| async move {
        let mut permission_check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => {}
                },
                _ = permission_check.tick() => {
                    if core.identity.authorize(&headers,&machine,false).await.is_err() { break; }
                },
                event = receiver.recv() => match event {
                    Ok(event) if event.machine == machine => {
                        let Ok(actor) = core.identity.authorize(&headers,&machine,false).await else { break };
                        if event.kind == "notification.created" {
                            match core.identity.infrastructure_notifications(&actor).await {
                                Ok(true) => {}
                                Ok(false) => continue,
                                Err(_) => break,
                            }
                        }
                        let body = json!({"type":event.kind,"machine_id":event.machine,"data":event.data});
                        if !matches!(tokio::time::timeout(Duration::from_secs(5),
                            socket.send(Message::Text(body.to_string().into()))).await, Ok(Ok(()))) { break; }
                    }
                    Ok(_) => {},
                    Err(_) => break,
                }
            }
        }
    }))
}

async fn capabilities(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.identity.authorize(&headers, &machine, false).await?;
    let can_run = core
        .identity
        .authorize(&headers, &machine, true)
        .await
        .is_ok();
    Ok(Json(
        json!({"telemetry":["cpu","memory","disk","network"],"actions":if can_run { vec!["system-summary"] } else { vec![] }}),
    ))
}

async fn health() -> Json<Value> {
    Json(json!({"status":"ok"}))
}

async fn ready(State(core): State<Core>) -> Api<Json<Value>> {
    sqlx::query("SELECT 1 FROM machines LIMIT 1")
        .execute(&core.db)
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    Ok(Json(json!({"status":"ready"})))
}

async fn notifications(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Query(page): Query<HistoryPage>,
) -> Api<Json<Value>> {
    let actor = core.identity.authorize(&headers, &machine, false).await?;
    let (cursor, since, until) = page.bounds()?;
    if !core.identity.infrastructure_notifications(&actor).await? {
        return Ok(page.response(Vec::new(), None));
    }
    let query = page.query(
        "SELECT id,recorded_at,kind,target FROM notifications WHERE machine_id=?",
        "recorded_at",
    );
    let rows = sqlx::query_as::<_, (i64, i64, String, String)>(&query)
        .bind(machine)
        .bind(cursor)
        .bind(since)
        .bind(until)
        .bind(page.limit())
        .fetch_all(&core.db)
        .await?;
    let items = rows
        .iter()
        .map(|(id, at, kind, target)| json!({"id":id,"recorded_at":at,"kind":kind,"target":target}))
        .collect();
    Ok(page.response(items, rows.last().map(|row| row.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_gateway_server::AgentGateway;
    use jadro_protocol::wire::{Completion, Report, agent_gateway_server};
    use tokio::sync::broadcast;
    use tonic::Request;

    #[tokio::test]
    async fn workload_round_trip_respects_placement() {
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        jadro_database::MIGRATOR.run(&db).await.unwrap();
        let core = Core {
            identity: jadro_identity::Identity::new(db.clone(), digest(&token()), None).unwrap(),
            db,
            events: broadcast::channel(8).0,
            drive: None,
            games: None,
            hub: jadro_link::Hub::default(),
            watch: Default::default(),
        };
        let first = token();
        let second = token();
        for (id, key) in [("node-a", &first), ("node-b", &second)] {
            sqlx::query("INSERT INTO machines(id,name,platform,cpu_model,logical_cores,memory_bytes,credential_hash)
                VALUES(?,?, 'test','test',1,512,?)")
                .bind(id).bind(id).bind(digest(key)).execute(&core.db).await.unwrap();
        }
        fn request(key: &str) -> Request<Report> {
            let mut report = Request::new(Report {
                docker_templates: vec!["example".to_owned()],
                ..Default::default()
            });
            report
                .metadata_mut()
                .insert("authorization", format!("Bearer {key}").parse().unwrap());
            report
        }
        core.poll(request(&first)).await.unwrap();
        core.poll(request(&second)).await.unwrap();
        assert!(
            enqueue(
                &core,
                "node-a",
                "operator",
                Some((Operation::Create, "other"))
            )
            .await
            .is_err()
        );
        let (_, queued) = enqueue(
            &core,
            "node-a",
            "operator",
            Some((Operation::Create, "example")),
        )
        .await
        .unwrap();
        assert!(
            core.poll(request(&second))
                .await
                .unwrap()
                .into_inner()
                .job_id
                .is_empty()
        );
        let assignment = core.poll(request(&first)).await.unwrap().into_inner();
        assert_eq!(assignment.action, "docker:create:example");
        assert_eq!(assignment.job_id, queued["id"]);
        let mut completion = Request::new(Completion {
            job_id: assignment.job_id,
            lease_id: assignment.lease_id,
            success: true,
            output: "managed-test".into(),
        });
        completion
            .metadata_mut()
            .insert("authorization", format!("Bearer {first}").parse().unwrap());
        core.complete(completion).await.unwrap();
        let state: String =
            sqlx::query_scalar("SELECT state FROM jobs WHERE workload_action IS NOT NULL")
                .fetch_one(&core.db)
                .await
                .unwrap();
        assert_eq!(state, "succeeded");
        let unsupported = enqueue(
            &core,
            "node-a",
            "operator",
            Some((Operation::Pause, "example")),
        )
        .await;
        assert!(matches!(unsupported, Err(ApiError(StatusCode::CONFLICT))));
        let mut upgraded = request(&first);
        upgraded.get_mut().docker_pause_resume = true;
        core.poll(upgraded).await.unwrap();
        let (_, queued) = enqueue(
            &core,
            "node-a",
            "operator",
            Some((Operation::Pause, "example")),
        )
        .await
        .unwrap();
        assert!(
            core.poll(request(&first))
                .await
                .unwrap()
                .into_inner()
                .job_id
                .is_empty()
        );
        let mut upgraded = request(&first);
        upgraded.get_mut().docker_pause_resume = true;
        let leased = core.poll(upgraded).await.unwrap().into_inner();
        assert_eq!(leased.job_id, queued["id"]);
        assert_eq!(leased.action, "docker:pause:example");
        let mut live = request(&first);
        live.get_mut().container_inventory = Some(jadro_protocol::wire::ContainerInventory {
            available: true,
            entries: vec![jadro_protocol::wire::ManagedContainer {
                template: "example".into(),
                engine: "docker".into(),
                state: "running".into(),
                edition: Some("java".into()),
                host_port: Some(25575),
            }],
        });
        let mut invalid = live.get_ref().clone();
        invalid.container_inventory.as_mut().unwrap().entries[0].template = "other".into();
        let mut bad = request(&first);
        *bad.get_mut() = invalid;
        assert_eq!(
            core.poll(bad).await.unwrap_err().code(),
            tonic::Code::InvalidArgument
        );
        core.poll(live).await.unwrap();
        let persisted: String =
            sqlx::query_scalar("SELECT container_inventory FROM machines WHERE id='node-a'")
                .fetch_one(&core.db)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&persisted).unwrap()["items"][0]["game"]["transport"],
            "tcp"
        );
        let unaffected: Option<String> =
            sqlx::query_scalar("SELECT container_inventory FROM machines WHERE id='node-b'")
                .fetch_one(&core.db)
                .await
                .unwrap();
        assert!(unaffected.is_none());
        core.poll(request(&first)).await.unwrap();
        let removed: Option<String> =
            sqlx::query_scalar("SELECT container_inventory FROM machines WHERE id='node-a'")
                .fetch_one(&core.db)
                .await
                .unwrap();
        assert!(removed.is_none());
    }
}
