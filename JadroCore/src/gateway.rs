use super::{Core, audit};
use crate::background::notify;
use jadro_common::{bearer, digest, valid_token};
use jadro_containers::contract::valid_template;
use jadro_protocol::wire::*;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tonic::{Request, Response as RpcResponse, Status};
use uuid::Uuid;

fn validate_inventory(
    snapshot: jadro_protocol::wire::ContainerInventory,
    templates: &[String],
) -> Result<String, Status> {
    let invalid = || Status::invalid_argument("invalid container inventory");
    if snapshot.entries.len() > 32
        || (!snapshot.available && !snapshot.entries.is_empty())
        || (snapshot.available && snapshot.entries.len() != templates.len())
    {
        return Err(invalid());
    }
    let mut rows = std::collections::BTreeMap::new();
    let mut bindings = std::collections::BTreeSet::new();
    for row in snapshot.entries {
        if templates.binary_search(&row.template).is_err()
            || !matches!(row.engine.as_str(), "docker" | "compose")
            || !matches!(
                row.state.as_str(),
                "created"
                    | "running"
                    | "paused"
                    | "restarting"
                    | "removing"
                    | "exited"
                    | "dead"
                    | "unknown"
                    | "absent"
                    | "conflict"
            )
        {
            return Err(invalid());
        }
        let game = match (row.edition.as_deref(), row.host_port) {
            (None, None) => serde_json::Value::Null,
            (Some("java" | "bedrock"), Some(port))
                if (1024..=65535).contains(&port) && row.engine == "docker" =>
            {
                let edition = row.edition.as_deref().expect("validated edition");
                let transport = if edition == "java" { "tcp" } else { "udp" };
                if !bindings.insert((transport, port)) {
                    return Err(invalid());
                }
                serde_json::json!({"edition":edition,"host_port":port,
                    "transport":transport,"bind":"loopback"})
            }
            _ => return Err(invalid()),
        };
        let template = row.template;
        let value = serde_json::json!({"template":template,"engine":row.engine,"state":row.state,"game":game});
        if rows.insert(template, value).is_some() {
            return Err(invalid());
        }
    }
    Ok(serde_json::json!({"available":snapshot.available,"items":rows.into_values().collect::<Vec<_>>()}).to_string())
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

type Answers<T> = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<T, Status>> + Send>>;

#[tonic::async_trait]
impl agent_gateway_server::AgentGateway for Core {
    type ListenStream = Answers<Call>;
    type ServeStream = Answers<Frame>;

    async fn listen(
        &self,
        request: Request<Hello>,
    ) -> Result<RpcResponse<Self::ListenStream>, Status> {
        let machine = self.authenticate_agent(&request).await?;
        let metadata = request.metadata().clone();
        let text = request.into_inner().capabilities;
        let offered: Value = (text.len() <= 4096)
            .then(|| serde_json::from_str(&text).ok())
            .flatten()
            .filter(Value::is_object)
            .ok_or_else(|| Status::invalid_argument("invalid capabilities"))?;
        jadro_link::record_live(&self.db, &machine, &offered.to_string())
            .await
            .map_err(rpc_error)?;
        use tokio_stream::StreamExt;
        let core = self.clone();
        // A line can stay open for days, so each request is only handed over while the credential
        // is still good.
        let calls = self.hub.listen(&machine, offered).then(move |call| {
            let (core, machine) = (core.clone(), machine.clone());
            let mut check = Request::new(());
            *check.metadata_mut() = metadata.clone();
            async move {
                match core.authenticate_agent(&check).await {
                    Ok(_) => Ok(call),
                    Err(status) => {
                        core.hub.close(&machine);
                        Err(status)
                    }
                }
            }
        });
        Ok(RpcResponse::new(Box::pin(calls)))
    }

    async fn serve(
        &self,
        request: Request<tonic::Streaming<Frame>>,
    ) -> Result<RpcResponse<Self::ServeStream>, Status> {
        let machine = self.authenticate_agent(&request).await?;
        use tokio_stream::StreamExt;
        let frames = self.hub.accept(&machine, request.into_inner()).await?;
        Ok(RpcResponse::new(Box::pin(frames.map(Ok))))
    }

    async fn enroll(
        &self,
        request: Request<Enrollment>,
    ) -> Result<RpcResponse<jadro_protocol::wire::Identity>, Status> {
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
                return Ok(RpcResponse::new(jadro_protocol::wire::Identity {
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
        Ok(RpcResponse::new(jadro_protocol::wire::Identity {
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
        let pause_resume = report.docker_pause_resume && !docker_templates.is_empty();
        docker_templates.sort_unstable();
        docker_templates.dedup();
        let template_json = serde_json::to_string(&docker_templates)
            .map_err(|_| Status::internal("invalid Docker templates"))?;
        let inventory = report
            .container_inventory
            .map(|snapshot| validate_inventory(snapshot, &docker_templates))
            .transpose()?;
        let units = report.units;
        if units.len() > 16
            || units.iter().any(|unit| {
                !jadro_common::valid_unit(&unit.name)
                    || !jadro_common::valid_unit_state(&unit.active_state)
            })
        {
            return Err(Status::invalid_argument("invalid systemd service status"));
        }
        if report
            .hardware
            .as_ref()
            .and_then(|hardware| hardware.memory.as_ref())
            .is_some_and(|memory| {
                memory.total_bytes == 0
                    || report.memory_used_bytes > memory.total_bytes
                    || memory
                        .swap
                        .as_ref()
                        .is_some_and(|swap| swap.used_bytes > swap.total_bytes)
            })
        {
            return Err(Status::invalid_argument("invalid memory metrics"));
        }
        let hardware = report.hardware.map(|hardware| json!({
            "gpus": hardware.gpus.iter().map(|gpu| json!({
                "card": gpu.card, "vendor": gpu.vendor, "device": gpu.device,
                "utilization_percent": gpu.utilization_percent,
                "encoder_percent":gpu.encoder_percent, "decoder_percent":gpu.decoder_percent,
                "vram_used_bytes":gpu.vram_used_bytes, "vram_total_bytes":gpu.vram_total_bytes,
                "driver_sampled_at":gpu.driver_sampled_at,
                "temperatures": temperature_payload(&gpu.temperatures)
            })).collect::<Vec<_>>(),
            "cpu_temperatures": temperature_payload(&hardware.cpu_temperatures),
            "memory": hardware.memory.as_ref().map(|memory| json!({
                "total_bytes": memory.total_bytes,
                "swap": memory.swap.as_ref().map(|swap| json!({
                    "total_bytes": swap.total_bytes, "used_bytes": swap.used_bytes,
                }))
            })),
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
        if report.cpu_cores.len() > 256
            || report.cpu_cores.iter().enumerate().any(|(index, core)| {
                core.index as usize != index
                    || !(0.0..=100.0).contains(&core.utilization_percent)
                    || core.frequency_mhz == Some(0)
            })
        {
            return Err(Status::invalid_argument("invalid per-core CPU telemetry"));
        }
        let mut telemetry = json!({
            "cpu_cores": report.cpu_cores.iter().map(|core| json!({
                "index": core.index,
                "utilization_percent": core.utilization_percent,
                "frequency_mhz": core.frequency_mhz
            })).collect::<Vec<_>>(),
            "uptime_seconds": report.uptime_seconds,
            "sampled_at": report.sampled_at,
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
        sqlx::query(
            "UPDATE machines SET docker_templates=?,docker_pause_resume=?
                    WHERE id=? AND (docker_templates!=? OR docker_pause_resume!=?)",
        )
        .bind(&template_json)
        .bind(pause_resume)
        .bind(&machine)
        .bind(&template_json)
        .bind(pause_resume)
        .execute(&mut *tx)
        .await
        .map_err(rpc_error)?;
        sqlx::query(
            "UPDATE machines SET container_inventory=?,container_inventory_at=
                    CASE WHEN ? IS NULL THEN NULL ELSE unixepoch() END
                    WHERE id=? AND (? IS NOT NULL OR container_inventory IS NOT NULL)",
        )
        .bind(&inventory)
        .bind(&inventory)
        .bind(&machine)
        .bind(&inventory)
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
        let recorded_at = if sample {
            sqlx::query("UPDATE machines SET last_seen=unixepoch() WHERE id=?")
                .bind(&machine)
                .execute(&mut *tx)
                .await
                .map_err(rpc_error)?;
            Some(
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO samples(machine_id,payload) VALUES(?,?) RETURNING recorded_at",
                )
                .bind(&machine)
                .bind(telemetry.to_string())
                .fetch_one(&mut *tx)
                .await
                .map_err(rpc_error)?,
            )
        } else {
            None
        };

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
                AND (? OR (coalesce(workload_action,'') NOT LIKE 'docker:pause:%'
                    AND coalesce(workload_action,'') NOT LIKE 'docker:resume:%'))
                ORDER BY created_at,id LIMIT 1
             ) AND NOT EXISTS (
                SELECT 1 FROM jobs WHERE machine_id=? AND state='running' AND lease_until>unixepoch()
             ) RETURNING id, coalesce(workload_action,action)"
        ).bind(&lease).bind(&machine).bind(&template_json).bind(pause_resume).bind(&machine).fetch_optional(&mut *tx).await.map_err(rpc_error)?;
        if let Some((id, _)) = &job {
            audit(&mut tx, &machine, "job.leased", id)
                .await
                .map_err(rpc_error)?;
        }
        tx.commit().await.map_err(rpc_error)?;
        for notification in notifications {
            self.emit(&machine, "notification.created", notification);
        }
        if let Some(recorded_at) = recorded_at {
            telemetry["recorded_at"] = json!(recorded_at);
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
