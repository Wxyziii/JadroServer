#[path = "../backup.rs"]
mod backup;

#[path = "../drive.rs"]
mod drive;

#[path = "../connection.rs"]
mod connection;

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use jadro_server::{
    bearer, digest,
    docker_contract::{Operation, valid_template},
    secret_file, setting, token, valid_token,
    wire::*,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};
use std::{net::SocketAddr, str::FromStr, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use tonic::{
    Request, Response as RpcResponse, Status,
    transport::{Identity as TlsIdentity, Server, ServerTlsConfig},
};
use uuid::Uuid;

#[path = "../operator.rs"]
mod operator;

#[derive(Clone)]
struct Core {
    db: SqlitePool,
    admin_hash: String,
    events: broadcast::Sender<Event>,
    login: operator::LoginState,
    drive: Option<drive::Drive>,
}

#[derive(Clone)]
struct Event {
    machine: String,
    kind: &'static str,
    data: Value,
}

type Api<T> = Result<T, ApiError>;

#[derive(Debug)]
struct ApiError(StatusCode);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.0;
        (
            status,
            Json(json!({"error": {
                "code": status.as_u16(),
                "message": status.canonical_reason().unwrap_or("Request failed")
            }})),
        )
            .into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database operation failed");
        Self(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

impl Core {
    fn header_hash(headers: &HeaderMap) -> Api<String> {
        let credential = match headers.get("authorization") {
            Some(value) => bearer(value.to_str().ok()),
            None => operator::cookie_token(headers),
        };
        credential
            .map(digest)
            .ok_or(ApiError(StatusCode::UNAUTHORIZED))
    }

    fn is_admin(&self, hash: &str) -> bool {
        bool::from(self.admin_hash.as_bytes().ct_eq(hash.as_bytes()))
    }

    async fn session(&self, hash: &str) -> Api<Option<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT o.id,o.role FROM sessions s JOIN operators o ON o.id=s.operator_id
            WHERE s.token_hash=? AND s.expires_at>unixepoch() AND o.disabled_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(&self.db)
        .await?)
    }

    async fn admin(&self, headers: &HeaderMap) -> Api<String> {
        let hash = Self::header_hash(headers)?;
        if self.is_admin(&hash) {
            return Ok("bootstrap-admin".into());
        }
        match self.session(&hash).await? {
            Some((id, role)) if role == "admin" => Ok(id),
            _ => Err(ApiError(StatusCode::FORBIDDEN)),
        }
    }

    async fn authorize(&self, headers: &HeaderMap, machine: &str, write: bool) -> Api<String> {
        let hash = Self::header_hash(headers)?;
        if self.is_admin(&hash) {
            return Ok("bootstrap-admin".into());
        }
        if let Some((id, role)) = self.session(&hash).await? {
            if role == "admin" {
                return Ok(id);
            }
            let capability = sqlx::query_scalar::<_, String>(
                "SELECT capability FROM operator_machines WHERE operator_id=? AND machine_id=?",
            )
            .bind(&id)
            .bind(machine)
            .fetch_optional(&self.db)
            .await?;
            return match capability.as_deref() {
                Some("diagnostics") => Ok(id),
                Some("monitor") if !write => Ok(id),
                _ => Err(ApiError(StatusCode::FORBIDDEN)),
            };
        }
        let grant = sqlx::query_scalar::<_, String>(
            "SELECT capability FROM grants WHERE token_hash=? AND machine_id=? AND expires_at>unixepoch()"
        ).bind(&hash).bind(machine).fetch_optional(&self.db).await?;
        match grant.as_deref() {
            Some("diagnostics") => Ok(format!("grant:{}", &hash[..16])),
            Some("monitor") if !write => Ok(format!("grant:{}", &hash[..16])),
            _ => Err(ApiError(StatusCode::FORBIDDEN)),
        }
    }

    fn emit(&self, machine: &str, kind: &'static str, data: Value) {
        let _ = self.events.send(Event {
            machine: machine.into(),
            kind,
            data,
        });
    }
}

async fn audit(
    db: &mut sqlx::SqliteConnection,
    actor: &str,
    action: &str,
    target: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO audit(actor,action,target) VALUES(?,?,?)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .execute(db)
        .await?;
    Ok(())
}

fn rpc_error(error: sqlx::Error) -> Status {
    tracing::error!(%error, "agent database operation failed");
    Status::internal("database operation failed")
}

fn temperature_payload(values: &[Temperature]) -> Vec<Value> {
    values
        .iter()
        .map(|value| json!({"label":value.label,"milli_celsius":value.milli_celsius}))
        .collect()
}

async fn notify(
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

impl Core {
    async fn authenticate_agent<T>(&self, request: &Request<T>) -> Result<String, Status> {
        let credential = bearer(
            request
                .metadata()
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
        )
        .ok_or_else(|| Status::unauthenticated("agent bearer token required"))?;
        sqlx::query_scalar("SELECT id FROM machines WHERE credential_hash=? AND revoked_at IS NULL")
            .bind(digest(credential))
            .fetch_optional(&self.db)
            .await
            .map_err(rpc_error)?
            .ok_or_else(|| Status::unauthenticated("unknown agent"))
    }
}

#[tonic::async_trait]
impl agent_gateway_server::AgentGateway for Core {
    async fn enroll(
        &self,
        request: Request<Enrollment>,
    ) -> Result<RpcResponse<jadro_server::wire::Identity>, Status> {
        let proof = bearer(
            request
                .metadata()
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
        )
        .map(digest)
        .ok_or_else(|| Status::unauthenticated("enrollment token required"))?;
        let data = request.into_inner();
        if data.name.trim().is_empty()
            || data.name.len() > 128
            || data.platform.len() > 128
            || data.cpu_model.len() > 256
            || data.memory_bytes > i64::MAX as u64
            || !valid_token(&data.credential_sha256)
            || proof == data.credential_sha256
        {
            return Err(Status::invalid_argument("invalid inventory or credential"));
        }
        let id = Uuid::new_v4().to_string();
        let mut tx = self
            .db
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(rpc_error)?;
        let enrollment: Option<Option<String>> = sqlx::query_scalar(
            "SELECT machine_id FROM enrollment WHERE token_hash=? AND expires_at>unixepoch()",
        )
        .bind(&proof)
        .fetch_optional(&mut *tx)
        .await
        .map_err(rpc_error)?;
        match enrollment {
            Some(Some(existing)) => {
                let hash: String =
                    sqlx::query_scalar("SELECT credential_hash FROM machines WHERE id=?")
                        .bind(&existing)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(rpc_error)?;
                if !bool::from(hash.as_bytes().ct_eq(data.credential_sha256.as_bytes())) {
                    return Err(Status::permission_denied("enrollment already consumed"));
                }
                tx.commit().await.map_err(rpc_error)?;
                return Ok(RpcResponse::new(jadro_server::wire::Identity {
                    machine_id: existing,
                }));
            }
            Some(None) => {}
            None => return Err(Status::permission_denied("unknown or expired enrollment")),
        }
        sqlx::query("INSERT INTO machines(id,name,platform,cpu_model,logical_cores,memory_bytes,credential_hash) VALUES(?,?,?,?,?,?,?)")
            .bind(&id).bind(&data.name).bind(&data.platform).bind(&data.cpu_model)
            .bind(data.logical_cores).bind(data.memory_bytes as i64).bind(&data.credential_sha256)
            .execute(&mut *tx).await.map_err(rpc_error)?;
        sqlx::query("UPDATE enrollment SET machine_id=? WHERE token_hash=?")
            .bind(&id)
            .bind(&proof)
            .execute(&mut *tx)
            .await
            .map_err(rpc_error)?;
        audit(&mut tx, &id, "machine.enrolled", &id)
            .await
            .map_err(rpc_error)?;
        tx.commit().await.map_err(rpc_error)?;
        self.emit(&id, "machine.enrolled", json!({"id": id}));
        Ok(RpcResponse::new(jadro_server::wire::Identity {
            machine_id: id,
        }))
    }

    async fn poll(&self, request: Request<Report>) -> Result<RpcResponse<Assignment>, Status> {
        let machine = self.authenticate_agent(&request).await?;
        let report = request.into_inner();
        if !(0.0..=100.0).contains(&report.cpu_percent)
            || report.disks.len() > 128
            || report.interfaces.len() > 128
            || report.disks.iter().any(|disk| disk.mount.len() > 512)
            || report
                .interfaces
                .iter()
                .any(|interface| interface.name.len() > 256)
        {
            return Err(Status::invalid_argument("invalid telemetry"));
        }
        let mut docker_templates = report.docker_templates;
        if docker_templates.len() > 32 || docker_templates.iter().any(|name| !valid_template(name))
        {
            return Err(Status::invalid_argument("invalid Docker templates"));
        }
        docker_templates.sort_unstable();
        docker_templates.dedup();
        let template_json = serde_json::to_string(&docker_templates)
            .map_err(|_| Status::internal("invalid Docker templates"))?;
        let units = report.units;
        if units.len() > 16
            || units.iter().any(|unit| {
                !jadro_server::valid_unit(&unit.name)
                    || !jadro_server::valid_unit_state(&unit.active_state)
            })
        {
            return Err(Status::invalid_argument("invalid systemd service status"));
        }
        let hardware = report.hardware.map(|hardware| json!({
            "gpus": hardware.gpus.iter().map(|gpu| json!({
                "card": gpu.card, "vendor": gpu.vendor, "device": gpu.device,
                "utilization_percent": gpu.utilization_percent,
                "temperatures": temperature_payload(&gpu.temperatures)
            })).collect::<Vec<_>>(),
            "cpu_temperatures": temperature_payload(&hardware.cpu_temperatures),
            "disk_io": hardware.disk_io.iter().map(|disk| json!({
                "name": disk.name, "read_bytes": disk.read_bytes, "written_bytes": disk.written_bytes,
                "busy_millis": disk.busy_millis
            })).collect::<Vec<_>>()
        }));
        if report.smart_disks.len() > 8
            || report.smart_disks.iter().any(|disk| {
                !(1..=32).contains(&disk.label.len())
                    || !disk
                        .label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        {
            return Err(Status::invalid_argument("invalid SMART disk labels"));
        }
        let telemetry = json!({
            "hardware": hardware,
            "smart_disks": report.smart_disks.iter().map(|disk| json!({
                "label":disk.label, "passed":disk.passed, "observed_at":disk.observed_at,
                "temperature_celsius":disk.temperature_celsius, "power_on_hours":disk.power_on_hours,
                "media_errors":disk.media_errors
            })).collect::<Vec<_>>(),
            "units": units.iter().map(|unit| json!({"name":unit.name,"active_state":unit.active_state})).collect::<Vec<_>>(),
            "cpu_percent": report.cpu_percent,
            "memory_used_bytes": report.memory_used_bytes,
            "gpu": null,
            "disks": report.disks.iter().map(|disk| json!({
                "mount": disk.mount, "total_bytes": disk.total_bytes, "available_bytes": disk.available_bytes
            })).collect::<Vec<_>>(),
            "interfaces": report.interfaces.iter().map(|interface| json!({
                "name": interface.name, "received_bytes": interface.received_bytes,
                "transmitted_bytes": interface.transmitted_bytes
            })).collect::<Vec<_>>()
        });
        let mut tx = self
            .db
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(rpc_error)?;
        let (last_seen, offline_at): (Option<i64>, Option<i64>) =
            sqlx::query_as("SELECT last_seen,offline_at FROM machines WHERE id=?")
                .bind(&machine)
                .fetch_one(&mut *tx)
                .await
                .map_err(rpc_error)?;
        sqlx::query("UPDATE machines SET docker_templates=? WHERE id=? AND docker_templates!=?")
            .bind(&template_json)
            .bind(&machine)
            .bind(&template_json)
            .execute(&mut *tx)
            .await
            .map_err(rpc_error)?;
        let mut notifications = Vec::new();
        if offline_at.is_some() {
            sqlx::query("UPDATE machines SET offline_at=NULL WHERE id=?")
                .bind(&machine)
                .execute(&mut *tx)
                .await
                .map_err(rpc_error)?;
            notifications.push(
                notify(&mut tx, &machine, "machine.online", &machine)
                    .await
                    .map_err(rpc_error)?,
            );
        }
        for unit in units {
            let previous: Option<String> = sqlx::query_scalar(
                "SELECT state FROM service_status WHERE machine_id=? AND unit=?",
            )
            .bind(&machine)
            .bind(&unit.name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(rpc_error)?;
            sqlx::query("INSERT INTO service_status(machine_id,unit,state) VALUES(?,?,?)
                ON CONFLICT(machine_id,unit) DO UPDATE SET state=excluded.state,last_seen=unixepoch()")
                .bind(&machine).bind(&unit.name).bind(&unit.active_state)
                .execute(&mut *tx).await.map_err(rpc_error)?;
            if unit.active_state == "failed" && previous.as_deref() != Some("failed") {
                notifications.push(
                    notify(&mut tx, &machine, "service.failed", &unit.name)
                        .await
                        .map_err(rpc_error)?,
                );
            }
        }
        let sample = if let Some(previous) = last_seen {
            sqlx::query_scalar::<_, i64>("SELECT unixepoch()-? >= 5")
                .bind(previous)
                .fetch_one(&mut *tx)
                .await
                .map_err(rpc_error)?
                != 0
        } else {
            true
        };
        if sample {
            sqlx::query("UPDATE machines SET last_seen=unixepoch() WHERE id=?")
                .bind(&machine)
                .execute(&mut *tx)
                .await
                .map_err(rpc_error)?;
            sqlx::query("INSERT INTO samples(machine_id,payload) VALUES(?,?)")
                .bind(&machine)
                .bind(telemetry.to_string())
                .execute(&mut *tx)
                .await
                .map_err(rpc_error)?;
        }

        let expired: Vec<String> = sqlx::query_scalar(
            "UPDATE jobs SET state='failed',output='Agent lease expired',updated_at=unixepoch()
             WHERE machine_id=? AND state='running' AND lease_until<=unixepoch() AND (attempts>=3 OR workload_action LIKE 'docker:restart:%') RETURNING id"
        ).bind(&machine).fetch_all(&mut *tx).await.map_err(rpc_error)?;
        for id in &expired {
            audit(&mut tx, &machine, "job.lease_exhausted", id)
                .await
                .map_err(rpc_error)?;
            notifications.push(
                notify(&mut tx, &machine, "job.failed", id)
                    .await
                    .map_err(rpc_error)?,
            );
        }
        let lease = Uuid::new_v4().to_string();
        let job = sqlx::query_as::<_, (String, String)>(
            "UPDATE jobs SET state='running',lease_id=?,lease_until=unixepoch()+60,
             attempts=attempts+1,updated_at=unixepoch() WHERE id=(
                SELECT id FROM jobs WHERE machine_id=? AND
                (state='queued' OR (state='running' AND lease_until<=unixepoch()))
                AND (workload_action IS NULL OR EXISTS (
                    SELECT 1 FROM json_each(?) WHERE workload_template=value
                ))
                ORDER BY created_at,id LIMIT 1
             ) AND NOT EXISTS (
                SELECT 1 FROM jobs WHERE machine_id=? AND state='running' AND lease_until>unixepoch()
             ) RETURNING id, coalesce(workload_action,action)"
        ).bind(&lease).bind(&machine).bind(&template_json).bind(&machine).fetch_optional(&mut *tx).await.map_err(rpc_error)?;
        if let Some((id, _)) = &job {
            audit(&mut tx, &machine, "job.leased", id)
                .await
                .map_err(rpc_error)?;
        }
        tx.commit().await.map_err(rpc_error)?;
        for notification in notifications {
            self.emit(&machine, "notification.created", notification);
        }
        if sample {
            self.emit(&machine, "telemetry.sample", telemetry);
        }
        for id in expired {
            self.emit(
                &machine,
                "job.updated",
                json!({"id": id, "state": "failed"}),
            );
        }
        if let Some((job_id, action)) = job {
            self.emit(
                &machine,
                "job.updated",
                json!({"id": job_id,"state":"running"}),
            );
            return Ok(RpcResponse::new(Assignment {
                job_id,
                lease_id: lease,
                action,
            }));
        }
        Ok(RpcResponse::new(Assignment::default()))
    }

    async fn complete(
        &self,
        request: Request<Completion>,
    ) -> Result<RpcResponse<Acknowledgement>, Status> {
        let machine = self.authenticate_agent(&request).await?;
        let data = request.into_inner();
        if data.output.len() > 8192 {
            return Err(Status::invalid_argument("output too large"));
        }
        let state = if data.success { "succeeded" } else { "failed" };
        let mut tx = self
            .db
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(rpc_error)?;
        let update = sqlx::query(
            "UPDATE jobs SET state=?,output=?,updated_at=unixepoch() WHERE
            id=? AND machine_id=? AND state='running' AND lease_id=? AND lease_until>unixepoch()",
        )
        .bind(state)
        .bind(&data.output)
        .bind(&data.job_id)
        .bind(&machine)
        .bind(&data.lease_id)
        .execute(&mut *tx)
        .await
        .map_err(rpc_error)?;
        if update.rows_affected() == 0 {
            let replay: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM jobs WHERE id=? AND machine_id=? AND lease_id=? AND state=? AND output=?"
            ).bind(&data.job_id).bind(&machine).bind(&data.lease_id).bind(state).bind(&data.output)
                .fetch_optional(&mut *tx).await.map_err(rpc_error)?;
            return match replay {
                Some(_) => Ok(RpcResponse::new(Acknowledgement {})),
                None => Err(Status::failed_precondition("lease is no longer current")),
            };
        }
        audit(&mut tx, &machine, &format!("job.{state}"), &data.job_id)
            .await
            .map_err(rpc_error)?;
        let notification = if data.success {
            None
        } else {
            Some(
                notify(&mut tx, &machine, "job.failed", &data.job_id)
                    .await
                    .map_err(rpc_error)?,
            )
        };
        tx.commit().await.map_err(rpc_error)?;
        if let Some(notification) = notification {
            self.emit(&machine, "notification.created", notification);
        }
        self.emit(
            &machine,
            "job.updated",
            json!({"id":data.job_id,"state":state}),
        );
        Ok(RpcResponse::new(Acknowledgement {}))
    }
}

async fn enrollment(State(core): State<Core>, headers: HeaderMap) -> Api<Json<Value>> {
    let actor = core.admin(&headers).await?;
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
    let actor = core.admin(&headers).await?;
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
    let actor = core.admin(&headers).await?;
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

async fn machines(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    let hash = Core::header_hash(&headers)?;
    let (allow_all, actor) = if core.is_admin(&hash) {
        (true, String::new())
    } else {
        let (id, role) = core
            .session(&hash)
            .await?
            .ok_or(ApiError(StatusCode::FORBIDDEN))?;
        (role == "admin", id)
    };
    let rows = sqlx::query(
        "SELECT rowid,* FROM machines WHERE rowid>? AND
        (? OR id IN (SELECT machine_id FROM operator_machines WHERE operator_id=?))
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
            "last_seen":row.get::<Option<i64>,_>("last_seen")
        })).collect::<Vec<_>>()}),
    ))
}

async fn telemetry(
    State(core): State<Core>,
    Path(machine): Path<String>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    core.authorize(&headers, &machine, false).await?;
    let rows = sqlx::query_as::<_, (i64,i64,String)>(
        "SELECT id,recorded_at,payload FROM samples WHERE machine_id=? AND id>? ORDER BY id LIMIT ?"
    ).bind(machine).bind(page.after()).bind(page.limit()).fetch_all(&core.db).await?;
    let items = rows
        .iter()
        .map(|(id, at, data)| {
            serde_json::from_str::<Value>(data)
                .map(|payload| json!({"id":id,"recorded_at":at,"sample":payload}))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(
        json!({"items":items,"next_after":rows.last().map(|row| row.0)}),
    ))
}

async fn history(
    State(core): State<Core>,
    headers: HeaderMap,
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    core.admin(&headers).await?;
    let rows = sqlx::query_as::<_, (i64, i64, String, String, String)>(
        "SELECT id,at,actor,action,target FROM audit WHERE id>? ORDER BY id LIMIT ?",
    )
    .bind(page.after())
    .bind(page.limit())
    .fetch_all(&core.db)
    .await?;
    Ok(Json(
        json!({"next_after":rows.last().map(|row| row.0), "items":rows.iter()
        .map(|(id,at,actor,action,target)| json!({"id":id,"at":at,"actor":actor,"action":action,"target":target}))
        .collect::<Vec<_>>()}),
    ))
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
    let actor = core.authorize(&headers, &machine, true).await?;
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
    let templates: String = sqlx::query_scalar("SELECT docker_templates FROM machines WHERE id=?")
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
    core.admin(&headers).await?;
    let templates: String = sqlx::query_scalar("SELECT docker_templates FROM machines WHERE id=?")
        .bind(&machine)
        .fetch_optional(&core.db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let templates: Vec<String> = serde_json::from_str(&templates)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(Json(
        json!({"templates":templates,"operations":Operation::ALL}),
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
    let actor = core.admin(&headers).await?;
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
    core.admin(&headers).await?;
    let (action,state,attempts,output,updated_at): (String,String,i64,Option<String>,i64) = sqlx::query_as(
        "SELECT workload_action,state,attempts,output,updated_at FROM jobs WHERE id=? AND machine_id=? AND workload_action IS NOT NULL"
    ).bind(&id).bind(&machine).fetch_optional(&core.db).await?.ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Ok(Json(
        json!({"id":id,"action":action,"state":state,"attempts":attempts,"output":output,"updated_at":updated_at}),
    ))
}

async fn job(
    State(core): State<Core>,
    Path((machine, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    core.authorize(&headers, &machine, false).await?;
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
    core.authorize(&headers, &machine, false).await?;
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
                    if core.authorize(&headers,&machine,false).await.is_err() { break; }
                },
                event = receiver.recv() => match event {
                    Ok(event) if event.machine == machine => {
                        if core.authorize(&headers,&machine,false).await.is_err() { break; }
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
    core.authorize(&headers, &machine, false).await?;
    let can_run = core.authorize(&headers, &machine, true).await.is_ok();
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
    Query(page): Query<Page>,
) -> Api<Json<Value>> {
    core.authorize(&headers, &machine, false).await?;
    let rows = sqlx::query_as::<_, (i64,i64,String,String)>(
        "SELECT id,recorded_at,kind,target FROM notifications WHERE machine_id=? AND id>? ORDER BY id LIMIT ?"
    ).bind(machine).bind(page.after()).bind(page.limit()).fetch_all(&core.db).await?;
    Ok(Json(json!({"items": rows.iter().map(|(id,at,kind,target)|
        json!({"id":id,"recorded_at":at,"kind":kind,"target":target})).collect::<Vec<_>>(),
        "next_after":rows.last().map(|row|row.0)})))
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

async fn watch_connections(core: Core, timeout: i64) {
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(error) = check_connections(&core, timeout).await {
            tracing::error!(%error, "connectivity check failed");
        }
    }
}

async fn maintain(db: SqlitePool, retention_seconds: i64, audit_seconds: i64) {
    let mut interval = tokio::time::interval(Duration::from_secs(300));
    loop {
        interval.tick().await;
        for statement in [
            "DELETE FROM samples WHERE id IN (SELECT id FROM samples WHERE recorded_at < unixepoch()-? LIMIT 10000)",
            "DELETE FROM enrollment WHERE expires_at<unixepoch()",
            "DELETE FROM grants WHERE expires_at<unixepoch()",
            "DELETE FROM sessions WHERE expires_at<unixepoch()",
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

#[tokio::main]
async fn main() -> Result<()> {
    jadro_server::initialize()?;
    let retention_days: i64 = std::env::var("JADRO_RETENTION_DAYS")
        .unwrap_or_else(|_| "14".into())
        .parse()?;
    ensure!(
        (1..=365).contains(&retention_days),
        "invalid telemetry retention"
    );
    let db = SqlitePool::connect_with(
        SqliteConnectOptions::from_str(&setting("JADRO_DATABASE_URL")?)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5)),
    )
    .await?;
    sqlx::migrate!().run(&db).await?;
    let audit_days: i64 = std::env::var("JADRO_AUDIT_RETENTION_DAYS")
        .unwrap_or_else(|_| "180".into())
        .parse()?;
    ensure!((1..=3650).contains(&audit_days), "invalid audit retention");
    let http: SocketAddr = setting("JADRO_HTTP_BIND")?.parse()?;
    let grpc: SocketAddr = setting("JADRO_GRPC_BIND")?.parse()?;
    let core = Core {
        drive: drive::Drive::configure(http, grpc)?,
        login: operator::LoginState::new(std::env::var("JADRO_BROWSER_ORIGIN").ok())?,
        db,
        admin_hash: digest(&secret_file("JADRO_ADMIN_TOKEN_FILE")?),
        events: broadcast::channel(256).0,
    };
    let cert = setting("JADRO_TLS_CERT")?;
    let key = setting("JADRO_TLS_KEY")?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key).await?;
    let identity = TlsIdentity::from_pem(tokio::fs::read(cert).await?, tokio::fs::read(key).await?);
    let router = Router::new()
        .merge(drive::Drive::routes())
        .route("/v1/operators", post(operator::create))
        .route("/v1/operators/{id}", delete(operator::disable))
        .route(
            "/v1/operators/{id}/machines/{machine}",
            axum::routing::put(operator::assign).delete(operator::unassign),
        )
        .route(
            "/v1/session",
            post(operator::login).delete(operator::logout),
        )
        .route(
            "/v1/machines/{machine}/credential",
            post(operator::credential).delete(operator::revoke_agent),
        )
        .route("/healthz", get(health))
        .route("/readyz", get(ready))
        .route("/v1/enrollment", post(enrollment))
        .route("/v1/machines", get(machines))
        .route("/v1/audit", get(history))
        .route("/v1/backups/status", get(backup::status))
        .route("/v1/grants/{id}", delete(revoke))
        .route("/v1/machines/{machine}/grants", post(grant))
        .route("/v1/machines/{machine}/capabilities", get(capabilities))
        .route("/v1/machines/{machine}/telemetry", get(telemetry))
        .route("/v1/machines/{machine}/jobs", post(queue))
        .route("/v1/machines/{machine}/jobs/{id}", get(job))
        .route("/v1/machines/{machine}/notifications", get(notifications))
        .route("/v1/machines/{machine}/workloads", get(list_workloads))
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
            core.clone(),
            operator::protect_browser,
        ))
        .with_state(core.clone());
    let grpc_server = Server::builder()
        .concurrency_limit_per_connection(16)
        .tls_config(ServerTlsConfig::new().identity(identity))?
        .add_service(
            agent_gateway_server::AgentGatewayServer::new(core.clone())
                .max_decoding_message_size(65536),
        );
    let http_listener = std::net::TcpListener::bind(http)?;
    http_listener.set_nonblocking(true)?;
    let grpc_listener = tokio::net::TcpListener::bind(grpc).await?;
    let offline_seconds: i64 = std::env::var("JADRO_OFFLINE_SECONDS")
        .unwrap_or_else(|_| "360".into())
        .parse()?;
    ensure!(
        (15..=86400).contains(&offline_seconds),
        "invalid offline timeout"
    );
    tokio::spawn(watch_connections(core.clone(), offline_seconds));
    tokio::spawn(maintain(
        core.db,
        retention_days * 86400,
        audit_days * 86400,
    ));
    tracing::info!(%http,%grpc,"core listening");
    use tokio_stream::StreamExt;
    let limits = connection::Limits::new();
    let incoming =
        tokio_stream::wrappers::TcpListenerStream::new(grpc_listener).filter_map(move |stream| {
            match stream {
                Ok(stream) => limits.admit(stream).ok().map(Ok),
                Err(error) => Some(Err(error)),
            }
        });
    tokio::select! {
        result = axum_server::from_tcp_rustls(http_listener,tls)?.map(|acceptor| acceptor.acceptor(connection::Limits::new())).serve(router.into_make_service()) => result?,
        result = grpc_server.serve_with_incoming(incoming) => result?,
        result = tokio::signal::ctrl_c() => result?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_gateway_server::AgentGateway;

    #[tokio::test]
    async fn workload_round_trip_respects_placement() {
        let db = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!().run(&db).await.unwrap();
        let core = Core {
            db,
            admin_hash: digest(&token()),
            events: broadcast::channel(8).0,
            login: operator::LoginState::new(None).unwrap(),
            drive: None,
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
    }
}
