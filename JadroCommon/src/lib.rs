//! Shared backend configuration, credential primitives, and runtime initialization.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tracing_subscriber::EnvFilter;

pub fn initialize() -> Result<()> {
    // The ring-backed provider keeps the transport build portable across both agents.
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("cannot install TLS provider"))?;
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    Ok(())
}

pub fn setting(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is required"))
}

pub fn secret_file(name: &str) -> Result<String> {
    let secret = std::fs::read_to_string(setting(name)?)?;
    let secret = secret.trim();
    ensure!(
        valid_token(secret),
        "{name} must point to a file containing 64 lowercase hex characters"
    );
    Ok(secret.to_owned())
}

pub fn valid_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

pub fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn bearer(value: Option<&str>) -> Option<&str> {
    value?
        .strip_prefix("Bearer ")
        .filter(|token| valid_token(token))
}

#[cfg(feature = "http")]
pub mod http;

pub fn valid_unit(name: &str) -> bool {
    (9..=128).contains(&name.len())
        && name.ends_with(".service")
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@' | b':')
        })
}

pub fn valid_unit_state(state: &str) -> bool {
    matches!(
        state,
        "active"
            | "reloading"
            | "inactive"
            | "failed"
            | "activating"
            | "deactivating"
            | "maintenance"
            | "refreshing"
    )
}
