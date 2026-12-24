//! Takes what looks like a password out of command lines and logs. A help against showing them by
//! accident, not a guarantee.

const HIDDEN: &str = "•••";

fn telling(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "pass",
        "secret",
        "token",
        "apikey",
        "api-key",
        "api_key",
        "credential",
        "auth",
        "private",
        "claim",
        "-key",
        "_key",
    ]
    .iter()
    .any(|word| name.contains(word))
        || matches!(name.trim_start_matches('-'), "key" | "pw" | "pwd")
}

/// Long and mixed enough to be a key rather than a word.
fn random(text: &str) -> bool {
    text.len() >= 32
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'='))
        && text.bytes().filter(u8::is_ascii_digit).count() >= 6
        && text.bytes().any(|b| b.is_ascii_alphabetic())
}

/// One piece without spaces; `after` says that the piece before announced a secret.
fn piece(text: &str, out: &mut String) {
    let ends = |c: char| matches!(c, '?' | '&' | ';' | ',' | '"' | '\'' | '/');
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(ends).unwrap_or(rest.len());
        let (part, tail) = rest.split_at(end);
        match part.split_once(['=', ':']) {
            Some((name, value)) if !value.is_empty() && telling(name) => {
                out.push_str(&part[..name.len() + 1]);
                out.push_str(HIDDEN);
            }
            // A name and a password before an address.
            Some((name, value)) if value.contains('@') => {
                out.push_str(name);
                out.push(':');
                out.push_str(HIDDEN);
                out.push_str(&value[value.rfind('@').unwrap_or(0)..]);
            }
            Some((name, value)) if random(value) => {
                out.push_str(&part[..name.len() + 1]);
                out.push_str(HIDDEN);
            }
            _ if random(part) => out.push_str(HIDDEN),
            _ => out.push_str(part),
        }
        let mut chars = tail.chars();
        if let Some(c) = chars.next() {
            out.push(c);
        }
        rest = chars.as_str();
    }
}

/// Whether the next word is the secret: `--password hunter2` or `password: hunter2`.
fn announces(word: &str) -> bool {
    (word.starts_with('-') && !word.contains('=') && telling(word))
        || word
            .strip_suffix([':', '='])
            .is_some_and(|name| telling(name) && !name.contains(['/', '=']))
}

/// `whole` are pieces that belong together, such as an argument with spaces in it.
fn words<'a>(whole: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    let mut hide = false;
    for (i, part) in whole.enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if hide && !part.is_empty() && !(part.starts_with('-') && part.len() > 1) {
            out.push_str(HIDDEN);
            hide = false;
            continue;
        }
        for (i, word) in part.split(' ').enumerate() {
            if i > 0 {
                out.push(' ');
            }
            if i > 0 && hide && !word.is_empty() && !(word.starts_with('-') && word.len() > 1) {
                out.push_str(HIDDEN);
                hide = false;
                continue;
            }
            piece(word, &mut out);
            hide = announces(word);
        }
    }
    out
}

/// A command line from its arguments, on one line and at most `most` characters long.
pub fn command<'a>(arguments: impl Iterator<Item = &'a str>, most: usize) -> String {
    words(arguments)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(most)
        .collect()
}

pub fn text(line: &str, most: usize) -> String {
    command(line.split(' '), most)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_dont_show() {
        for (given, shown) in [
            (
                "./valheim -name Deep -password mead12 -port 2456",
                "./valheim -name Deep -password ••• -port 2456",
            ),
            (
                "java -adminusername admin -adminpassword 9f8e",
                "java -adminusername admin -adminpassword •••",
            ),
            (
                "./ark TheIsland?listen?ServerAdminPassword=abc?Port=7777",
                "./ark TheIsland?listen?ServerAdminPassword=•••?Port=7777",
            ),
            ("app --token=abc --port=80", "app --token=••• --port=80"),
            ("env DB_PASSWORD=x run", "env DB_PASSWORD=••• run"),
            (
                "curl https://me:secret@host/path",
                "curl https://me:•••@host/path",
            ),
            (
                "containerd-shim -id d678d35245fed5d1c60e173799c5ae645e0b392adb1d27bb2ced01fb290cf493",
                "containerd-shim -id •••",
            ),
            ("RCON password: hunter2 set", "RCON password: ••• set"),
            (
                "java -Xmx4096m -jar server.jar nogui",
                "java -Xmx4096m -jar server.jar nogui",
            ),
            (
                "/usr/sbin/smbd --foreground --no-process-group",
                "/usr/sbin/smbd --foreground --no-process-group",
            ),
            ("tail -f --key", "tail -f --key"),
        ] {
            assert_eq!(text(given, 300), shown);
        }
    }

    #[test]
    fn arguments_with_spaces_hide_theirs_too() {
        let shown = |all: &[&str]| command(all.iter().copied(), 300);
        assert_eq!(
            shown(&["sh", "-c", "run --password hunter2 || exit"]),
            "sh -c run --password ••• || exit"
        );
        assert_eq!(
            shown(&["run", "--password", "two words", "x"]),
            "run --password ••• x"
        );
    }

    #[test]
    fn lines_are_short_and_plain() {
        assert_eq!(
            command(["a\nb", "\u{1b}[31mred"].into_iter(), 9),
            "a b  [31m"
        );
    }
}
