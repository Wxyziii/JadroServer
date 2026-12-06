mod background;
mod backup;
mod connection;
mod drive;
mod gateway;
mod operator;
mod rest;

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, Query, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use jadro_server::{
    bearer, digest, secret_file, setting, token, valid_token, wire::agent_gateway_server,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode},
};
use std::{net::SocketAddr, str::FromStr, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use tonic::transport::{Identity as TlsIdentity, Server, ServerTlsConfig};
use uuid::Uuid;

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
    let router = rest::router(core.clone());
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
    tokio::spawn(background::watch_connections(core.clone(), offline_seconds));
    tokio::spawn(background::maintain(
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
