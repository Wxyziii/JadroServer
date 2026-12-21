//! Invites for Jadro Host, the app friends use to run maps on their own PC.
//!
//! An invite is one line of text with all the app needs: where Core is, whom to trust, a token to
//! enrol with and a Tailscale key, both good once and for a week. Core makes the Tailscale key
//! itself, with an OAuth client the owner sets up once and that may do nothing else.

use crate::{Games, web::disk};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jadro_common::{digest, token};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

const WEEK: i64 = 7 * 86400;
pub const TAG: &str = "tag:jadro-host";
const PREFIX: &str = "JADRO1.";

#[derive(Clone, Deserialize, Serialize)]
struct Client {
    id: String,
    secret: String,
}

/// What an invite says, as the app reads it.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub struct Invite {
    /// Core's address in the tailnet.
    pub server: String,
    /// The certificate authority that signs Core, in PEM.
    pub ca: String,
    pub name: String,
    pub enroll: String,
    pub tailscale: String,
    pub expires_at: i64,
}

pub fn seal(invite: &Invite) -> Reply<String> {
    let text = serde_json::to_vec(invite).map_err(|_| Fault::internal())?;
    Ok(format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(text)))
}

/// The tailnet's rules for hosts: they reach only Core's Agent port, they may announce their own
/// address, and players reach only the map ports.
pub fn policy(server: &str) -> String {
    format!(
        r#"{{
  "tagOwners": {{ "{TAG}": ["autogroup:admin"] }},
  "autoApprovers": {{ "routes": {{ "0.0.0.0/0": ["{TAG}"] }} }},
  "grants": [
    {{ "src": ["autogroup:member"], "dst": ["*"], "ip": ["*"] }},
    {{ "src": ["{TAG}"], "dst": ["{server}/32"], "ip": ["tcp:8444"] }}
  ]
}}"#
    )
}

struct Setup {
    server: String,
    ca: String,
}

async fn setup() -> Option<Setup> {
    let server = std::env::var("JADRO_HOST_SERVER").ok()?;
    let ca = tokio::fs::read_to_string(std::env::var("JADRO_HOST_CA").ok()?)
        .await
        .ok()?;
    server.parse::<std::net::Ipv4Addr>().ok()?;
    ca.contains("BEGIN CERTIFICATE")
        .then_some(Setup { server, ca })
}

impl Games {
    fn client_file(&self) -> PathBuf {
        self.root.join("tailscale.json")
    }
    async fn client(&self) -> Option<Client> {
        let text = tokio::fs::read(self.client_file()).await.ok()?;
        serde_json::from_slice(&text).ok()
    }
}

pub fn routes(router: Router<Games>) -> Router<Games> {
    router
        .route("/v1/hosts", get(show))
        .route("/v1/hosts/tailscale", put(connect))
        .route("/v1/hosts/invites", post(invite))
}

async fn show(State(games): State<Games>, headers: HeaderMap) -> Reply<Json<Value>> {
    games.identity.admin(&headers).await?;
    let ready = setup().await;
    Ok(Json(json!({
        "available": ready.is_some(), "tailscale": games.client().await.is_some(), "tag": TAG,
        "policy": ready.map(|s| policy(&s.server)),
    })))
}

/// Checked with Tailscale before it is kept, readable for this service only and never returned.
async fn connect(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(client): Json<Client>,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    let path = games.client_file();
    if client.id.is_empty() && client.secret.is_empty() {
        match tokio::fs::remove_file(&path).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(disk(error)),
            _ => {}
        }
        games
            .record(&actor, "hosts.tailscale.remove", "tailscale")
            .await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let plain = |text: &str| {
        (8..=200).contains(&text.len())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if !plain(&client.id) || !plain(&client.secret) {
        return Err(Fault::invalid(
            "Paste the client ID and the client secret from Tailscale",
        ));
    }
    games
        .web
        .tailscale_token(&client.id, &client.secret)
        .await?;
    let text = serde_json::to_vec(&client).map_err(|_| Fault::internal())?;
    crate::web::keep_secret(&path, &text).await?;
    games
        .record(&actor, "hosts.tailscale.set", "tailscale")
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    /// How the PC shows in Jadro.
    name: String,
}

async fn invite(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<Draft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let name = draft.name.trim();
    if name.is_empty()
        || name.len() > 40
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-".contains(c))
    {
        return Err(Fault::invalid(
            "Give the PC a name of letters, digits, spaces, _ and -",
        ));
    }
    let setup = setup()
        .await
        .ok_or_else(|| Fault::conflict("This server isn't set up for hosts yet"))?;
    let client = games
        .client()
        .await
        .ok_or_else(|| Fault::conflict("Connect Tailscale first"))?;
    let tailscale = games
        .web
        .tailscale_key(&client.id, &client.secret, TAG, WEEK, name)
        .await?;
    let enroll = token();
    sqlx::query("INSERT INTO enrollment(token_hash,expires_at) VALUES(?,unixepoch()+?)")
        .bind(digest(&enroll))
        .bind(WEEK)
        .execute(&games.jobs.db)
        .await?;
    games.record(&actor, "hosts.invite", name).await?;
    let expires_at = chrono::Utc::now().timestamp() + WEEK;
    let text = seal(&Invite {
        server: setup.server,
        ca: setup.ca,
        name: name.into(),
        enroll,
        tailscale,
        expires_at,
    })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"invite": text, "expires_at": expires_at})),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invite_is_one_line_and_reads_back() {
        let invite = Invite {
            server: "100.64.0.1".into(),
            ca: "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n".into(),
            name: "Ola PC".into(),
            enroll: "a".repeat(64),
            tailscale: "tskey-auth-x".into(),
            expires_at: 1,
        };
        let text = seal(&invite).unwrap();
        assert!(!text.contains(char::is_whitespace));
        let data = URL_SAFE_NO_PAD
            .decode(text.strip_prefix(PREFIX).unwrap())
            .unwrap();
        assert_eq!(serde_json::from_slice::<Invite>(&data).unwrap(), invite);
    }

    #[test]
    fn hosts_reach_only_the_agent_port() {
        let rules: Value = serde_json::from_str(&policy("100.64.0.1")).unwrap();
        let from_hosts: Vec<&Value> = rules["grants"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["src"][0] == TAG)
            .collect();
        assert_eq!(from_hosts.len(), 1);
        assert_eq!(from_hosts[0]["dst"], json!(["100.64.0.1/32"]));
        assert_eq!(from_hosts[0]["ip"], json!(["tcp:8444"]));
    }
}
