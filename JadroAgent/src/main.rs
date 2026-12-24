use anyhow::{Result, ensure};
use jadro_common::{digest, initialize, secret_file, setting};
use jadro_containers::{Docker, contract};
use jadro_monitor::Sampler;
use jadro_protocol::wire::*;
use std::time::Duration;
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

async fn execute(job: Assignment, sampler: &Sampler, docker: Option<&Docker>) -> Completion {
    let (success, output) = match job.action.as_str() {
        "system-summary" => (true, sampler.system_summary()),
        action => match (docker, contract::decode(action)) {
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

/// Offers the live work the host administrator enabled: containers, games, processes, services.
#[cfg(unix)]
async fn serve_live_calls(endpoint: &Endpoint, credential: &str) {
    let host = match jadro_containers::Host::configure().await {
        Ok(host) => host,
        Err(error) => {
            tracing::warn!(%error, "live container management disabled");
            None
        }
    };
    #[cfg(target_os = "linux")]
    let system = jadro_system::Host::configure(jadro_monitor::monitored_units());
    // Also without any, or Core would keep offering what this host turned off.
    let mut offers = host
        .as_ref()
        .map_or_else(jadro_link::nothing, jadro_containers::Host::capabilities);
    #[cfg(target_os = "linux")]
    if let Some(system) = &system {
        offers["system"] = system.capabilities();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &mut offers;
    tokio::spawn(jadro_link::serve(
        endpoint.connect_lazy(),
        credential.to_owned(),
        offers,
        move |request, session| {
            let host = host.clone();
            #[cfg(target_os = "linux")]
            let system = system.clone();
            async move {
                #[cfg(target_os = "linux")]
                let mut session = session;
                #[cfg(target_os = "linux")]
                if let Some(system) = system {
                    let names = async {
                        match &host {
                            Some(host) => host.container_names().await,
                            None => Default::default(),
                        }
                    };
                    if let Some(result) = system.answer(&request, names, &mut session).await {
                        return (session, result);
                    }
                }
                match host {
                    Some(host) => host.answer(request, session).await,
                    None => {
                        let refused = jadro_link::Fault::new(403, "This machine doesn't allow it");
                        (session, Err(refused))
                    }
                }
            }
        },
    ));
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    initialize()?;
    let docker = match Docker::configure().await {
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
    let base = Endpoint::from_shared(address)?
        .connect_timeout(Duration::from_secs(10))
        .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca)))?;
    let endpoint = base.clone().timeout(Duration::from_secs(10));
    // Live calls may take as long as they need, so a lost connection is noticed by keep-alives.
    #[cfg(unix)]
    let endpoint_for_calls = base
        .http2_keep_alive_interval(Duration::from_secs(20))
        .keep_alive_timeout(Duration::from_secs(10))
        .keep_alive_while_idle(true);
    let mut client = agent_gateway_client::AgentGatewayClient::new(endpoint.connect_lazy());
    let credential = secret_file("JADRO_AGENT_TOKEN_FILE")?;
    let name = setting("JADRO_MACHINE_NAME")?;
    let seconds: u64 = std::env::var("JADRO_SAMPLE_SECONDS")
        .unwrap_or_else(|_| "10".into())
        .parse()?;
    ensure!(
        (5..=300).contains(&seconds),
        "sample interval must be 5–300 seconds"
    );

    let mut sampler = Sampler::configure()?;
    let enrollment = Enrollment {
        name,
        platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        cpu_model: sampler.cpu_model(),
        logical_cores: sampler.logical_cores().try_into()?,
        memory_bytes: sampler.memory_bytes(),
        credential_sha256: digest(&credential),
    };
    #[cfg(unix)]
    serve_live_calls(&endpoint_for_calls, &credential).await;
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
        let mut report = sampler.report().await;
        report.docker_pause_resume = docker.is_some();
        report.docker_templates = docker.as_ref().map(Docker::names).unwrap_or_default();
        if let Some(docker) = &docker {
            report.container_inventory = Some(match docker.inventory().await {
                Ok(entries) => ContainerInventory {
                    available: true,
                    entries: entries
                        .into_iter()
                        .map(|row| ManagedContainer {
                            template: row.template,
                            engine: row.engine.into(),
                            state: row.state.into(),
                            edition: row.edition.map(str::to_owned),
                            host_port: row.host_port.map(u32::from),
                        })
                        .collect(),
                },
                Err(error) => {
                    tracing::debug!(%error, "Docker inventory unavailable");
                    ContainerInventory {
                        available: false,
                        entries: Vec::new(),
                    }
                }
            });
        }
        match client.poll(authenticated(report, &credential)).await {
            Ok(response) => {
                if !connected {
                    tracing::info!("connected to core");
                    connected = true;
                }
                let job = response.into_inner();
                if !job.job_id.is_empty() {
                    let result = execute(job, &sampler, docker.as_ref()).await;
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
