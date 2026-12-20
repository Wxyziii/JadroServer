//! Reading and changing the text files of a server, without losing what a person wrote.

use jadro_link::{Fault, Reply};
use serde_json::{Value, json};

/// Stands for a secret in every answer. Sent back, it keeps the stored value.
pub const KEPT: &str = "<kept on the server>";

fn escape(value: &str) -> String {
    let mut out = String::new();
    for (index, c) in value.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            ' ' if index == 0 => out.push_str("\\ "),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
    }
    out
}

fn unescape(text: &str) -> String {
    // Escapes are UTF-16, so one character can take two of them.
    let mut units: Vec<u16> = Vec::new();
    let push = |units: &mut Vec<u16>, c: char| units.extend(&*c.encode_utf16(&mut [0; 2]));
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            push(&mut units, c);
            continue;
        }
        match chars.next() {
            Some('u') => {
                let code: String = chars.by_ref().take(4).collect();
                units.extend(u16::from_str_radix(&code, 16).ok());
            }
            Some('n') => push(&mut units, '\n'),
            Some('t') => push(&mut units, '\t'),
            Some('r') => push(&mut units, '\r'),
            Some(other) => push(&mut units, other),
            None => {}
        }
    }
    String::from_utf16_lossy(&units)
}

/// Key and value of a `.properties` line.
fn property(line: &str) -> Option<(String, String)> {
    let line = line.trim_start();
    if line.starts_with(['#', '!']) {
        return None;
    }
    let end = line
        .char_indices()
        .find(|(i, c)| matches!(c, '=' | ':') && !line[..*i].ends_with('\\'))?
        .0;
    let key = unescape(line[..end].trim_end());
    Some((key, unescape(line[end + 1..].trim_start())))
}

pub fn properties(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(property).collect()
}

/// Sets one value and leaves every other line as it is.
pub fn set_property(text: &str, key: &str, value: &str) -> String {
    let line = format!("{}={}", escape(key), escape(value));
    let mut found = false;
    let mut out = String::with_capacity(text.len() + line.len() + 1);
    for old in text.split_inclusive('\n') {
        let body = old.trim_end_matches(['\n', '\r']);
        match property(body) {
            Some((name, _)) if name == key => {
                found = true;
                out.push_str(&line);
                out.push_str(&old[body.len()..]);
            }
            _ => out.push_str(old),
        }
    }
    if !found {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn secret(key: &str) -> bool {
    let key: String = key
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "apikey",
        "privatekey",
        "webhook",
    ]
    .iter()
    .any(|word| key.contains(word))
}

/// Where the value of a secret is in a line: the key, and the value's start and end.
fn secret_value(line: &str) -> Option<(String, usize, usize)> {
    let trimmed = line.trim_start();
    if trimmed.starts_with(['#', '/', '!', ';']) {
        return None;
    }
    let cut = line.find(['=', ':'])?;
    let key = line[..cut]
        .trim()
        .trim_matches(['"', '\'', '-', ' '])
        .to_owned();
    if !secret(&key) {
        return None;
    }
    let start = cut + 1 + (line[cut + 1..].len() - line[cut + 1..].trim_start().len());
    let rest = &line[start..];
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
    let (start, end) = match quote {
        Some(quote) => {
            let mut escaped = false;
            let close = rest[1..].char_indices().find(|(_, c)| {
                let end = *c == quote && !escaped;
                escaped = *c == '\\' && !escaped;
                end
            });
            (start + 1, close.map_or(line.len(), |(i, _)| start + 1 + i))
        }
        None => (start, start + rest.trim_end().trim_end_matches(',').len()),
    };
    let value = &line[start..end];
    let plain =
        value.is_empty() || matches!(value, "true" | "false" | "null" | "{" | "[" | "|" | ">");
    (!plain).then_some((key, start, end))
}

pub fn mask(text: &str) -> String {
    let lines = text.split_inclusive('\n');
    lines
        .map(|line| {
            let body = line.trim_end_matches(['\n', '\r']);
            match secret_value(body) {
                Some((_, start, end)) => format!("{}{KEPT}{}", &line[..start], &line[end..]),
                None => line.to_owned(),
            }
        })
        .collect()
}

/// Puts the stored secrets back where the placeholder still is.
pub fn unmask(sent: &str, stored: &str) -> Reply<String> {
    let mut secrets: Vec<(String, String)> = stored
        .lines()
        .filter_map(|line| secret_value(line).map(|(k, a, b)| (k, line[a..b].to_owned())))
        .collect();
    let mut out = String::with_capacity(sent.len());
    for line in sent.split_inclusive('\n') {
        let Some(at) = line.find(KEPT) else {
            // A changed secret uses up its place, so the next one of the same name keeps its own.
            if let Some((key, _, _)) = secret_value(line.trim_end_matches(['\n', '\r']))
                && let Some(index) = secrets.iter().position(|(k, _)| *k == key)
            {
                secrets.remove(index);
            }
            out.push_str(line);
            continue;
        };
        let key = line.split(['=', ':']).next().unwrap_or_default();
        let key = key.trim().trim_matches(['"', '\'', '-', ' ']);
        let index = secrets.iter().position(|(k, _)| k == key).ok_or_else(|| {
            Fault::invalid(format!(
                "Enter a value for “{key}”. Its place in the file changed"
            ))
        })?;
        out.push_str(&line[..at]);
        out.push_str(&secrets.remove(index).1);
        out.push_str(&line[at + KEPT.len()..]);
    }
    Ok(out)
}

/// Settings that Jadro decides, or that aren't for showing.
const HIDDEN: [&str; 9] = [
    "server-port",
    "server-ip",
    "query.port",
    "enable-query",
    "enable-rcon",
    "rcon.port",
    "level-name",
    "enforce-whitelist",
    "enable-jmx-monitoring",
];

pub fn hidden(key: &str) -> bool {
    HIDDEN.contains(&key)
        || secret(key)
        || key.starts_with("management-server")
        || key.contains("rcon")
}

fn choices(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "difficulty" => &["peaceful", "easy", "normal", "hard"],
        "gamemode" => &["survival", "creative", "adventure", "spectator"],
        "op-permission-level" | "function-permission-level" => &["1", "2", "3", "4"],
        "region-file-compression" => &["deflate", "lz4", "none"],
        _ => return None,
    })
}

/// The command that applies a setting at once, if there is one.
pub fn live_command(key: &str, value: &str) -> Option<String> {
    match key {
        "difficulty" => Some(format!("difficulty {value}")),
        "gamemode" => Some(format!("defaultgamemode {value}")),
        "white-list" if value == "true" => Some("whitelist on".into()),
        "white-list" => Some("whitelist off".into()),
        _ => None,
    }
}

pub fn typed(key: &str, value: &str) -> Value {
    let kind = if choices(key).is_some() {
        "choice"
    } else if matches!(value, "true" | "false") {
        "boolean"
    } else if !value.is_empty() && value.parse::<i64>().is_ok() {
        "number"
    } else {
        "text"
    };
    json!({"key":key,"value":value,"kind":kind,"choices":choices(key),
        "restart_required":live_command(key, value).is_none()})
}

/// Refuses what Minecraft would silently replace with its default.
pub fn check_property(key: &str, old: &str, new: &str) -> Reply<()> {
    if new.len() > 2000 || new.chars().any(char::is_control) {
        return Err(Fault::invalid(format!("The value of “{key}” is invalid")));
    }
    let fits = match typed(key, old)["kind"].as_str() {
        Some("choice") => choices(key).is_some_and(|c| c.contains(&new)),
        Some("boolean") => matches!(new, "true" | "false"),
        Some("number") => new.parse::<i64>().is_ok(),
        _ => true,
    };
    let range = match key {
        "max-players" => new.parse().is_ok_and(|n| (1..=1000).contains(&n)),
        "view-distance" | "simulation-distance" => new.parse().is_ok_and(|n| (2..=32).contains(&n)),
        _ => true,
    };
    if fits && range {
        Ok(())
    } else {
        Err(Fault::invalid(format!("“{new}” doesn't fit “{key}”")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_keep_comments_order_and_odd_characters() {
        let text = "#Comment = x\r\nmotd=A \\u00A7aworld\r\nlevel-name=world\r\npath=C\\:\\\\x\n";
        let values = properties(text);
        assert_eq!(values[0], ("motd".into(), "A §aworld".into()));
        assert_eq!(values[2], ("path".into(), "C:\\x".into()));
        let next = set_property(text, "motd", "Grüße 🎮");
        assert_eq!(
            next,
            text.replace("A \\u00A7aworld", "Gr\\u00FC\\u00DFe \\uD83C\\uDFAE")
        );
        assert_eq!(properties(&next)[0].1, "Grüße 🎮");
        assert_eq!(set_property("a=1", "b", "2"), "a=1\nb=2\n");
        assert_eq!(set_property("", "b", ""), "b=\n");
    }

    #[test]
    fn secrets_never_leave_and_survive_an_edit() {
        let text = "rcon.password=hunter2\nuser: me\n  password: \"a\\\"b\" # note\n{\"token\": \"x\",\n  \"max\": 1}\npassword=two\n#password=old\nrequire-token=false\n";
        let shown = mask(text);
        for value in ["hunter2", "a\\\"b", "\"x\"", "two"] {
            assert!(!shown.contains(value), "{value} in {shown}");
        }
        assert!(shown.contains("#password=old") && shown.contains("require-token=false"));
        assert!(shown.contains("# note"));
        assert_eq!(unmask(&shown, text).unwrap(), text);
        let edited = shown.replacen(&format!("\"{KEPT}\" # note"), "\"new\" # note", 1);
        assert_eq!(
            unmask(&edited, text).unwrap(),
            text.replace("a\\\"b", "new")
        );
        assert!(unmask(&format!("other-secret={KEPT}\n"), text).is_err());
    }

    #[test]
    fn settings_are_typed() {
        assert!(check_property("difficulty", "easy", "extreme").is_err());
        assert!(check_property("pvp", "true", "1").is_err());
        assert!(check_property("view-distance", "10", "64").is_err());
        assert!(check_property("motd", "a", "b\nrcon.password=x").is_err());
        assert!(check_property("motd", "a", "5").is_ok());
        assert!(hidden("rcon.password") && hidden("management-server-secret") && !hidden("pvp"));
    }
}
