mod actions;
mod alerts;
mod background;
mod gateway;
mod rest;
mod web;

use anyhow::{Result, ensure};
use jadro_common::{digest, secret_file, setting};
use jadro_database::audit;
use jadro_drive::{DriveAuth, Drives};
use jadro_identity::Identity;
use jadro_network as connection;
use jadro_protocol::wire::agent_gateway_server;
use serde_json::Value;
use sqlx::SqlitePool;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::sync::broadcast;
use tonic::transport::{Identity as TlsIdentity, Server, ServerTlsConfig};

#[derive(Clone)]
struct Core {
    db: SqlitePool,
    identity: Identity,
    events: broadcast::Sender<Event>,
    drive: Option<Drives>,
    games: Option<jadro_games::Games>,
    /// Agents that are connected for live calls.
    hub: jadro_link::Hub,
    /// What the rules of the automation have seen.
    watch: std::sync::Arc<std::sync::Mutex<jadro_tasks::rules::Watch>>,
}

#[derive(Clone)]
struct Event {
    machine: String,
    kind: &'static str,
    data: Value,
}

impl DriveAuth for Core {
    async fn operator_id(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> Result<String, axum::http::StatusCode> {
        self.identity
            .drive_operator(headers)
            .await
            .map_err(|error| error.0)
    }
}

impl Core {
    /// Audited live work on machines.
    fn jobs(&self) -> jadro_link::Jobs {
        let core = self.clone();
        jadro_link::Jobs {
            db: self.db.clone(),
            emit: std::sync::Arc::new(move |machine, kind, data| core.emit(machine, kind, data)),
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

#[tokio::main]
async fn main() -> Result<()> {
    jadro_common::initialize()?;
    let retention_days: i64 = std::env::var("JADRO_RETENTION_DAYS")
        .unwrap_or_else(|_| "14".into())
        .parse()?;
    ensure!(
        (1..=365).contains(&retention_days),
        "invalid telemetry retention"
    );
    let db = jadro_database::connect(&setting("JADRO_DATABASE_URL")?).await?;
    jadro_database::MIGRATOR.run(&db).await?;
    let audit_days: i64 = std::env::var("JADRO_AUDIT_RETENTION_DAYS")
        .unwrap_or_else(|_| "180".into())
        .parse()?;
    ensure!((1..=3650).contains(&audit_days), "invalid audit retention");
    let http: SocketAddr = setting("JADRO_HTTP_BIND")?.parse()?;
    let grpc: SocketAddr = setting("JADRO_GRPC_BIND")?.parse()?;
    let mut core = Core {
        drive: Drives::configure(http, grpc)?.map(|drive| drive.with_managed_database(db.clone())),
        identity: Identity::new(
            db.clone(),
            digest(&secret_file("JADRO_ADMIN_TOKEN_FILE")?),
            std::env::var("JADRO_BROWSER_ORIGIN").ok(),
        )?,
        db,
        events: broadcast::channel(256).0,
        games: None,
        hub: jadro_link::Hub::default(),
        watch: Default::default(),
    };
    let jobs = core.jobs();
    jobs.recover().await?;
    core.games =
        jadro_games::Games::configure(core.identity.clone(), jobs, core.hub.clone()).await?;
    let cert = setting("JADRO_TLS_CERT")?;
    let key = setting("JADRO_TLS_KEY")?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key).await?;
    let identity = TlsIdentity::from_pem(tokio::fs::read(cert).await?, tokio::fs::read(key).await?);
    // The browser client, when the host serves one, on the same origin as the API.
    let router = rest::router(core.clone()).merge(web::routes(web::root()?));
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
    if let Some(drive) = core.drive.clone() {
        tokio::spawn(jadro_drive::run_trash_retention(
            drive.clone(),
            core.db.clone(),
        ));
        tokio::spawn(jadro_drive::run_photo_index(drive.clone(), core.db.clone()));
        tokio::spawn(jadro_drive::run_copy_jobs(drive, core.db.clone()));
    }
    tokio::spawn(background::watch_connections(core.clone(), offline_seconds));
    tokio::spawn(alerts::watch(core.clone()));
    tokio::spawn(core.tasks().keep());
    tokio::spawn(core.tasks().keep_rules());
    tokio::spawn(background::maintain(
        core.db,
        retention_days * 86400,
        audit_days * 86400,
    ));
    tracing::info!(%http,%grpc,"core listening");
    use tokio_stream::StreamExt;
    let limits = connection::Limits::default();
    let incoming =
        tokio_stream::wrappers::TcpListenerStream::new(grpc_listener).filter_map(move |stream| {
            match stream {
                Ok(stream) => limits.admit(stream).ok().map(Ok),
                Err(error) => Some(Err(error)),
            }
        });
    // systemd stops Core with SIGTERM. Let running requests finish for up to ten seconds.
    let handle = axum_server::Handle::new();
    let stopping = handle.clone();
    tokio::spawn(async move {
        stopped().await;
        tracing::info!("core stopping");
        stopping.graceful_shutdown(Some(Duration::from_secs(10)));
    });
    tokio::select! {
        result = axum_server::from_tcp_rustls(http_listener,tls)?.handle(handle).map(|acceptor| acceptor.acceptor(connection::Limits::default())).serve(router.into_make_service()) => result?,
        result = grpc_server.serve_with_incoming_shutdown(incoming, async {
            stopped().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }) => result?,
    }
    Ok(())
}

async fn stopped() {
    #[cfg(unix)]
    {
        let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = terminate.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
