//! Servers that come close to their memory limit or run out of it: a warning before, the reason
//! after, how much to give them, and no start by itself that would end the same way.

use crate::{Games, ark::Map};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Loading a world or saving it may touch the limit for a moment.
const LASTS: Duration = Duration::from_secs(60);

/// How close a server is to its limit.
#[derive(Clone, Default)]
pub struct Pressure {
    since: Option<Instant>,
    pub high: bool,
}

impl Pressure {
    /// Takes a reading; true when the warning appears or goes. Java fills the memory it is given
    /// by design, so it counts as close only later.
    pub fn note(&mut self, used: Option<u64>, limit: Option<u64>, java: bool) -> bool {
        let before = self.high;
        let share = match (used, limit) {
            (Some(used), Some(limit)) if limit > 0 => used as f64 / limit as f64,
            _ => 0.0,
        };
        let line = if java { 0.96 } else { 0.92 };
        if share >= line {
            let since = *self.since.get_or_insert_with(Instant::now);
            self.high |= since.elapsed() >= LASTS;
        } else {
            self.since = None;
            // A little less isn't the end of it, so the two limits differ.
            self.high &= share >= line - 0.04;
        }
        before != self.high
    }
}

/// A limit that should do, in MB; `None` when the machine has no more to give.
pub fn suggest(limit_mb: u64, most_mb: u64) -> Option<u64> {
    let more = (limit_mb * 35).div_ceil(100).max(2048);
    let whole = (limit_mb + more).div_ceil(1024) * 1024;
    let most = most_mb / 1024 * 1024;
    (most > limit_mb).then(|| whole.min(most))
}

fn gb(mb: u64) -> String {
    let tenths = (mb * 10 + 512) / 1024;
    if tenths.is_multiple_of(10) {
        format!("{} GB", tenths / 10)
    } else {
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

fn advice(limit_mb: u64, most_mb: u64) -> String {
    match suggest(limit_mb, most_mb) {
        Some(mb) => format!("Give it {} before starting it again.", gb(mb)),
        None => "Its machine has no more memory for games. Use fewer mods, or a machine with more."
            .into(),
    }
}

/// What happened to a server that ran out. `stopping` when it was saving for a stop.
pub fn ran_out(limit_mb: u64, most_mb: u64, stopping: bool) -> String {
    let what = if stopping {
        "It ran out of memory while it was stopping, so its last save may be missing."
    } else {
        "It ran out of memory and stopped. Anything since its last save is lost."
    };
    format!(
        "{what} Its limit was {}. {}",
        gb(limit_mb),
        advice(limit_mb, most_mb)
    )
}

/// What clients show: `out` after it ran out, `high` while it is close.
pub fn warning(
    out: Option<u64>,
    detail: Option<&str>,
    high: bool,
    used: Option<u64>,
    limit_mb: u64,
    most_mb: u64,
) -> Value {
    let (kind, text) = if starved(out, limit_mb) {
        let text = detail.map_or_else(|| ran_out(limit_mb, most_mb, false), str::to_owned);
        ("out", text)
    } else if high {
        let used = used.map_or(limit_mb, |b| (b >> 20).min(limit_mb));
        let next = suggest(limit_mb, most_mb).map_or_else(
            || "Use fewer mods, or a machine with more memory.".to_owned(),
            |mb| format!("Stop it when it suits you and give it {}.", gb(mb)),
        );
        let text = format!(
            "It uses {} of its {} of memory. If that runs out, it stops and loses what isn't saved. {next}",
            // Rounded down, so it never looks full before it is.
            gb(used * 10 / 1024 * 1024 / 10),
            gb(limit_mb)
        );
        ("high", text)
    } else {
        return Value::Null;
    };
    json!({"kind": kind, "text": text,
        "suggested_bytes": suggest(limit_mb, most_mb).map(|mb| mb << 20)})
}

/// Whether it ran out with at least as much memory as it has now.
pub fn starved(out: Option<u64>, limit_mb: u64) -> bool {
    out.is_some_and(|had| had >= limit_mb)
}

/// The Agent says the container ended because memory ran out. A helper that ran out doesn't
/// count while the server itself ended well.
pub fn ended_so(row: &Value) -> bool {
    row["state"] == "exited" && row["out_of_memory"] == true && row["exit_code"] != 0
}

impl Games {
    pub(crate) async fn most_memory(&self, machine: &str) -> u64 {
        let offers = self.offers().await.unwrap_or_default();
        offers.get(machine).map_or(0, |o| o.memory_mb)
    }

    /// Why a map mustn't be started without a person deciding so.
    pub(crate) fn map_starved(map: &Map) -> Option<String> {
        starved(map.doc.out_of_memory_mb, map.doc.memory_mb).then(|| {
            format!(
                "{} ran out of memory with {}. Give it more in Jadro first",
                map.name,
                gb(map.doc.memory_mb)
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_more_but_never_more_than_there_is() {
        let gb = |limit: u64, most: u64| suggest(limit << 10, most << 10).map(|mb| mb >> 10);
        assert_eq!(gb(7, 12), Some(10));
        assert_eq!(gb(2, 12), Some(4));
        assert_eq!(gb(8, 12), Some(11));
        assert_eq!(gb(10, 12), Some(12));
        assert_eq!(gb(12, 12), None);
        assert_eq!(suggest(1536, 12288), Some(4096));
        // A machine whose share isn't a whole number of GB.
        assert_eq!(suggest(7168, 7900), None);
    }

    #[test]
    fn warns_only_after_a_while_and_not_back_and_forth() {
        let mut p = Pressure::default();
        assert!(!p.note(Some(95), Some(100), false));
        assert!(!p.high);
        p.since = Instant::now().checked_sub(LASTS);
        assert!(p.note(Some(95), Some(100), false) && p.high);
        assert!(!p.note(Some(90), Some(100), false) && p.high);
        assert!(p.note(Some(80), Some(100), false) && !p.high);
        // Java at the same share is only using its heap.
        p.since = Instant::now().checked_sub(LASTS);
        assert!(!p.note(Some(95), Some(100), true) && !p.high);
        // Stopped servers have no reading.
        p.high = true;
        assert!(p.note(None, Some(100), false) && !p.high);
    }

    #[test]
    fn says_why_until_it_has_more() {
        let w = warning(Some(7168), None, false, None, 7168, 12288);
        assert_eq!(w["kind"], "out");
        assert_eq!(w["suggested_bytes"], 10_u64 << 30);
        assert!(w["text"].as_str().unwrap().contains("Give it 10 GB"));
        assert!(warning(Some(7168), None, false, None, 10240, 12288).is_null());
        let w = warning(None, None, true, Some(6_800 << 20), 7168, 12288);
        assert_eq!(w["kind"], "high");
        assert!(
            w["text"]
                .as_str()
                .unwrap()
                .starts_with("It uses 6.6 GB of its 7 GB")
        );
    }

    #[test]
    fn only_the_servers_own_end_counts() {
        let row = |code, oom| json!({"state":"exited","exit_code":code,"out_of_memory":oom});
        assert!(ended_so(&row(137, true)));
        assert!(!ended_so(&row(0, true)));
        assert!(!ended_so(&row(137, false)));
    }
}
