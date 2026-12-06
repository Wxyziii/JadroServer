#[path = "../docker_agent.rs"]
mod docker_agent;
#[path = "../smart.rs"]
mod smart;

#[path = "../service_monitor.rs"]
mod service_monitor;

#[path = "../hardware.rs"]
mod hardware;

use anyhow::{Result, ensure};
use jadro_server::docker_contract;
use jadro_server::{digest, secret_file, setting, wire::*};
use std::time::Duration;
use sysinfo::{Disks, Networks, System};
use tonic::{
    Code, Request, Status,
    transport::{Certificate, ClientTlsConfig, Endpoint},
};

fn authenticated<T>(value: T, token: &str) -> Request<T> {
    let mut request = Request::new(value);
    let mut header = format!("Bearer {token}")
        .parse::<tonic::metadata::MetadataValue<_>>()
        .expect("validated hex token is legal metadata");
    header.set_sensitive(true);
    request.metadata_mut().insert("authorization", header);
    request
}

async fn execute(
    job: Assignment,
    system: &System,
    docker: Option<&docker_agent::Docker>,
) -> Completion {
    let (success, output) = match job.action.as_str() {
        "system-summary" => (
            true,
            serde_json::json!({
                "platform": std::env::consts::OS,
                "logical_cores": system.cpus().len(),
                "memory_total_bytes": system.total_memory(),
                "memory_used_bytes": system.used_memory(),
                "uptime_seconds": System::uptime()
            })
            .to_string(),
        ),
        action => match (docker, docker_contract::decode(action)) {
            (Some(docker), Some((operation, template))) => {
                match docker.execute(operation, template).await {
                    Ok(output) => (true, output),
                    Err(error) => (false, error.to_string()),
                }
            }
            _ => (false, "Action not supported by this agent".into()),
        },
    };
    Completion {
        job_id: job.job_id,
        lease_id: job.lease_id,
        output,
        success,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    jadro_server::initialize()?;
    let docker = match docker_agent::Docker::configure().await {
        Ok(docker) => docker,
        Err(error) => {
            tracing::warn!(%error,"Docker workload capability disabled");
            None
        }
    };
    let address = setting("JADRO_GRPC_URL")?;
    ensure!(
        address.starts_with("https://"),
        "Agent requires an HTTPS gRPC URL"
    );
    let ca = tokio::fs::read(setting("JADRO_TLS_CA")?).await?;
    let endpoint = Endpoint::from_shared(address)?
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(10))
        .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca)))?;
    let mut client = agent_gateway_client::AgentGatewayClient::new(endpoint.connect_lazy());
    let credential = secret_file("JADRO_AGENT_TOKEN_FILE")?;
    let units = service_monitor::configure()?;
    let name = setting("JADRO_MACHINE_NAME")?;
    let seconds: u64 = std::env::var("JADRO_SAMPLE_SECONDS")
        .unwrap_or_else(|_| "10".into())
        .parse()?;
    ensure!(
        (5..=300).contains(&seconds),
        "sample interval must be 5–300 seconds"
    );

    let mut system = System::new();
    system.refresh_cpu_all();
    system.refresh_memory();
    let mut disks = Disks::new();
    let mut networks = Networks::new();
    let enrollment = Enrollment {
        name,
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        cpu_model: system
            .cpus()
            .first()
            .map(|cpu| cpu.brand().to_owned())
            .unwrap_or_default(),
        logical_cores: system.cpus().len().try_into()?,
        memory_bytes: system.total_memory(),
        credential_sha256: digest(&credential),
    };
    let mut interval = tokio::time::interval(Duration::from_secs(seconds));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut completion: Option<Completion> = None;
    let mut connected = false;
    loop {
        interval.tick().await;
        if let Some(pending) = completion.clone() {
            match client.complete(authenticated(pending, &credential)).await {
                Ok(_) => completion = None,
                Err(status) if status.code() == Code::FailedPrecondition => {
                    tracing::warn!("discarding completion for an expired lease");
                    completion = None;
                }
                Err(status) => {
                    log_status(&status);
                    continue;
                }
            }
        }
        system.refresh_cpu_usage();
        system.refresh_memory();
        disks.refresh(true);
        networks.refresh(true);
        let report = Report {
            hardware: Some(hardware::report()),
            docker_templates: docker
                .as_ref()
                .map(docker_agent::Docker::names)
                .unwrap_or_default(),
            units: service_monitor::sample(&units).await,
            smart_disks: smart::sample(),
            cpu_percent: f64::from(system.global_cpu_usage()),
            memory_used_bytes: system.used_memory(),
            disks: disks
                .iter()
                .filter_map(|disk| {
                    let mount = disk.mount_point().to_string_lossy();
                    (mount.len() <= 512).then(|| Disk {
                        mount: mount.into_owned(),
                        total_bytes: disk.total_space(),
                        available_bytes: disk.available_space(),
                    })
                })
                .take(128)
                .collect(),
            interfaces: networks
                .iter()
                .filter(|(name, _)| name.len() <= 256)
                .take(128)
                .map(|(name, net)| Interface {
                    name: name.clone(),
                    received_bytes: net.total_received(),
                    transmitted_bytes: net.total_transmitted(),
                })
                .collect(),
        };
        match client.poll(authenticated(report, &credential)).await {
            Ok(response) => {
                if !connected {
                    tracing::info!("connected to core");
                    connected = true;
                }
                let job = response.into_inner();
                if !job.job_id.is_empty() {
                    let result = execute(job, &system, docker.as_ref()).await;
                    match client
                        .complete(authenticated(result.clone(), &credential))
                        .await
                    {
                        Ok(_) => {}
                        Err(status) => {
                            log_status(&status);
                            if status.code() != Code::FailedPrecondition {
                                completion = Some(result);
                            }
                        }
                    }
                }
            }
            Err(status) if status.code() == Code::Unauthenticated => {
                connected = false;
                let proof = secret_file("JADRO_ENROLL_TOKEN_FILE")?;
                match client
                    .enroll(authenticated(enrollment.clone(), &proof))
                    .await
                {
                    Ok(response) => {
                        tracing::info!(machine_id = %response.into_inner().machine_id, "agent enrolled")
                    }
                    Err(status)
                        if matches!(
                            status.code(),
                            Code::PermissionDenied | Code::InvalidArgument
                        ) =>
                    {
                        anyhow::bail!("enrollment failed: {}", status.message());
                    }
                    Err(status) => log_status(&status),
                }
            }
            Err(status) => {
                connected = false;
                log_status(&status);
            }
        }
    }
}

fn log_status(status: &Status) {
    tracing::warn!(code = ?status.code(), "agent request failed");
}
