//! The one line of text a friend gets.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Invite {
    pub server: String,
    pub ca: String,
    pub name: String,
    pub enroll: String,
    pub tailscale: String,
    pub expires_at: i64,
}

/// Reads an invite however it was copied: with line breaks, spaces or quotes around it.
pub fn read(text: &str, now: i64) -> Result<Invite, &'static str> {
    let text: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
        .collect();
    let start = text
        .find("JADRO1.")
        .ok_or("That isn't a Jadro invite. It starts with JADRO1.")?;
    let data = URL_SAFE_NO_PAD
        .decode(&text[start + 7..])
        .map_err(|_| "The invite is incomplete. Copy all of it")?;
    let invite: Invite =
        serde_json::from_slice(&data).map_err(|_| "The invite is incomplete. Copy all of it")?;
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if invite.server.parse::<std::net::Ipv4Addr>().is_err()
        || !invite.ca.contains("BEGIN CERTIFICATE")
        || !hex(&invite.enroll)
        || !invite.tailscale.starts_with("tskey-")
    {
        return Err("The invite is damaged. Ask for a new one");
    }
    if invite.expires_at < now {
        return Err("The invite has expired. Ask for a new one");
    }
    Ok(invite)
}

#[cfg(test)]
pub fn sample() -> Invite {
    Invite {
        server: "100.64.0.1".into(),
        ca: "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n".into(),
        name: "Ola PC".into(),
        enroll: "a1".repeat(32),
        tailscale: "tskey-auth-x".into(),
        expires_at: 2000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal(invite: &Invite) -> String {
        format!(
            "JADRO1.{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(invite).unwrap())
        )
    }

    #[test]
    fn reads_what_was_copied() {
        let text = seal(&sample());
        assert_eq!(read(&text, 1000).unwrap(), sample());
        let (a, b) = text.split_at(60);
        assert_eq!(
            read(&format!(" \"{a}\r\n  {b}\" "), 1000).unwrap(),
            sample()
        );
        assert_eq!(
            read(&format!("Here it is: {text}"), 1000).unwrap(),
            sample()
        );
    }

    #[test]
    fn says_what_is_wrong() {
        let text = seal(&sample());
        assert!(
            read("hello", 0)
                .unwrap_err()
                .contains("isn't a Jadro invite")
        );
        assert!(read(&text[..80], 0).unwrap_err().contains("incomplete"));
        assert!(read(&text, 3000).unwrap_err().contains("expired"));
        let mut bad = sample();
        bad.server = "example.com".into();
        assert!(read(&seal(&bad), 0).unwrap_err().contains("damaged"));
    }
}
