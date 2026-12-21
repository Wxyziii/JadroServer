//! Follows a map while it starts: which stage it is in, and how long it still takes.
//!
//! The stages come from the lines the game logs. How long they take is learned from the map's
//! earlier starts on its machine; a map that hasn't started yet borrows from its neighbours.

use crate::{Games, ark::Map, lock};
use jadro_containers::contract::Call;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub const STAGES: [&str; 5] = [
    "Preparing",
    "Loading the game",
    "Loading the world",
    "Opening to players",
    "Finishing",
];
/// What marks the end of each stage in the game's log.
const MARKS: [&str; 5] = [
    "Log file open",
    "Primal Game Data Took",
    "BattlEye successfully started",
    "has successfully started!",
    "Full Startup:",
];
/// After this something is wrong, and the map is shown as it is.
const LONGEST: i64 = 20 * 60;
const REMEMBER: usize = 5;

/// Seconds from the start until each stage ended.
pub type Times = [u32; 5];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Starts(Vec<Times>);

impl Starts {
    pub fn add(&mut self, times: Times) {
        self.0.push(times);
        let extra = self.0.len().saturating_sub(REMEMBER);
        self.0.drain(..extra);
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// How many stages have ended once this line was logged, if it marks one.
pub fn stage_after(line: &str) -> Option<usize> {
    MARKS
        .iter()
        .position(|mark| line.contains(mark))
        .map(|n| n + 1)
}

/// The usual seconds from the end of stage `ended` (0: the start itself) until the map is ready.
pub fn usual_rest(starts: &Starts, ended: usize) -> Option<u32> {
    let mut rest: Vec<u32> = starts
        .0
        .iter()
        .map(|t| t[4].saturating_sub(if ended == 0 { 0 } else { t[ended - 1] }))
        .collect();
    rest.sort_unstable();
    rest.get(rest.len() / 2).copied()
}

/// A start under way.
#[derive(Clone, Debug)]
pub struct Starting {
    pub began: i64,
    /// Stages that have ended.
    pub ended: usize,
    pub at: Times,
    /// When the last stage ended.
    pub since: i64,
    pub usual: Starts,
    /// The times are other maps'.
    pub borrowed: bool,
    pub version: Option<String>,
}

impl Starting {
    pub fn new(now: i64, usual: Starts, borrowed: bool) -> Self {
        Self {
            began: now,
            ended: 0,
            at: [0; 5],
            since: now,
            usual,
            borrowed,
            version: None,
        }
    }
    /// Takes a log line; true when it ended a stage.
    pub fn read(&mut self, line: &str, now: i64) -> bool {
        if let Some((_, version)) = line.split_once("ARK Version: ") {
            let plain = |c: char| c.is_ascii_digit() || c == '.';
            self.version = Some(version.chars().take_while(|c| plain(*c)).take(12).collect());
        }
        match stage_after(line) {
            Some(ended) if ended > self.ended => {
                let passed = u32::try_from(now - self.began).unwrap_or(0);
                for stage in self.ended..ended {
                    self.at[stage] = passed;
                }
                self.ended = ended;
                self.since = now;
                true
            }
            _ => false,
        }
    }
    pub fn ready(&self) -> bool {
        self.ended == STAGES.len()
    }
    /// When it should be ready, as far as earlier starts tell.
    pub fn ready_at(&self) -> Option<i64> {
        usual_rest(&self.usual, self.ended).map(|rest| self.since + i64::from(rest))
    }
    pub fn describe(&self) -> Value {
        json!({
            "stages": STAGES, "stage": self.ended.min(STAGES.len() - 1), "started_at": self.began,
            "ready_at": self.ready_at(), "rough": self.borrowed,
        })
    }
    /// The time left in words, rounded the way people say it.
    pub fn left(&self, now: i64) -> Option<String> {
        let left = self.ready_at()? - now;
        Some(match left {
            ..=9 => "a few seconds".into(),
            10..=54 => format!("{} seconds", (left + 5) / 10 * 10),
            55..=89 => "1 minute".into(),
            _ => format!("{} minutes", (left + 30) / 60),
        })
    }
}

/// How a start ended.
#[derive(Clone, Copy, PartialEq)]
pub enum Outcome {
    Ready,
    Stopped,
    Silent,
}

impl Games {
    pub(crate) fn starting(&self, id: &str) -> Option<Starting> {
        lock(&self.ark).starting.get(id).cloned()
    }

    /// Times to go by: the map's own, or those of the other maps on its machine.
    async fn usual_starts(&self, map: &Map) -> (Starts, bool) {
        if !map.doc.starts.is_empty() {
            return (map.doc.starts.clone(), false);
        }
        let mut others = Starts::default();
        for other in self.ark_maps(None).await.unwrap_or_default() {
            if other.machine == map.machine
                && let Some(last) = other.doc.starts.0.last()
            {
                others.0.push(*last);
            }
        }
        (others, true)
    }

    /// Follows a map that was just started until it is ready, stops or stays silent.
    pub(crate) async fn follow_start(self, map: Map) {
        let now = || chrono::Utc::now().timestamp();
        let (usual, borrowed) = self.usual_starts(&map).await;
        let mut this = Starting::new(now(), usual, borrowed);
        let began = this.began;
        lock(&self.ark)
            .starting
            .insert(map.id.clone(), this.clone());
        self.ark_changed(&map.id);
        let call = Call::ArkLogs {
            id: map.id.clone(),
            tail: 500,
        };
        let mut log = self.hub.open(&map.machine, &call).await.ok();
        let mut look = tokio::time::interval(Duration::from_secs(4));
        let outcome = loop {
            let line = async {
                match &mut log {
                    Some(session) => session.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                line = line => match line {
                    Ok(Some(data)) => {
                        let text = serde_json::from_slice::<Value>(&data).unwrap_or_default();
                        if this.read(text["line"].as_str().unwrap_or_default(), now()) {
                            let mut live = lock(&self.ark);
                            // A newer start has taken over.
                            if live.starting.get(&map.id).is_none_or(|s| s.began != began) {
                                return;
                            }
                            live.starting.insert(map.id.clone(), this.clone());
                            drop(live);
                            self.ark_changed(&map.id);
                            if this.ready() {
                                break Outcome::Ready;
                            }
                        }
                    }
                    // An older Agent, or the connection went; the map is asked instead.
                    _ => log = None,
                },
                _ = look.tick() => {
                    if self.starting(&map.id).is_none_or(|s| s.began != began) {
                        return;
                    }
                    let Ok(current) = self.ark_map(&map.id).await else { break Outcome::Stopped };
                    let gone = now() - began > 20 && !self.map_running(&current);
                    if gone || !current.doc.wanted || current.doc.crashed {
                        break Outcome::Stopped;
                    }
                    // Without stages there is only its answer to go by.
                    if this.ended == 0 && now() - began > 15 && self.rcon(&map, "ListPlayers").await.is_ok() {
                        break Outcome::Ready;
                    }
                    if now() - began > LONGEST {
                        break Outcome::Silent;
                    }
                }
            }
        };
        if this.ready() {
            let _ = self
                .change_map(&map.id, |m| {
                    m.doc.starts.add(this.at);
                    if this.version.is_some() {
                        m.doc.version.clone_from(&this.version);
                    }
                })
                .await;
        }
        let mut live = lock(&self.ark);
        live.starting.remove(&map.id);
        live.outcome.insert(map.id.clone(), (began, outcome));
        drop(live);
        self.ark_changed(&map.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From a real start of The Center, version 361.7.
    const LOG: [(i64, &str); 7] = [
        (
            2,
            "[2026.12.21-21.57.57:268][  0]Log file open, 12/21/26 21:57:57",
        ),
        (2, "[2026.12.21-21.57.57:268][  0]ARK Version: 361.7"),
        (
            58,
            "[2026.12.21-21.58.53:407][  0]Primal Game Data Took 53.20 seconds",
        ),
        (
            69,
            "[2026.12.21-21.59.03:902][  0]BattlEye successfully started.",
        ),
        (
            91,
            "[2026.12.21-21.59.26:164][  0]Server: \"JadroLogTest\" has successfully started!",
        ),
        (
            99,
            "[2026.12.21-21.59.33:940][  0]ADayCycleManager DayCycleManager3, ",
        ),
        (
            101,
            "[2026.12.21-21.59.35:256][  0]Full Startup: 100.02 seconds (BP compile: 0.00 seconds)",
        ),
    ];

    #[test]
    fn follows_a_real_start() {
        let mut first = Starting::new(1000, Starts::default(), true);
        assert_eq!(first.ready_at(), None);
        for (at, line) in LOG {
            first.read(line, 1000 + at);
        }
        assert!(first.ready());
        assert_eq!(first.at, [2, 58, 69, 91, 101]);
        assert_eq!(first.version.as_deref(), Some("361.7"));

        let mut starts = Starts::default();
        starts.add(first.at);
        let mut next = Starting::new(5000, starts, false);
        assert_eq!(next.ready_at(), Some(5101));
        assert_eq!(next.left(5000).unwrap(), "2 minutes");
        // The game took 30 seconds longer to load; the rest is as usual.
        assert!(next.read(LOG[0].1, 5002));
        assert!(!next.read(LOG[1].1, 5002));
        assert!(next.read(LOG[2].1, 5088));
        assert_eq!(next.ready_at(), Some(5131));
        assert_eq!(next.left(5088).unwrap(), "40 seconds");
        assert_eq!(next.left(5300).unwrap(), "a few seconds");
        assert_eq!(next.describe()["stage"], 2);
    }

    #[test]
    fn goes_by_the_middle_of_the_last_starts() {
        let mut starts = Starts::default();
        for total in [500, 90, 100, 300, 110, 95] {
            starts.add([1, 50, 60, 70, total]);
        }
        assert_eq!(starts.0.len(), REMEMBER);
        assert_eq!(usual_rest(&starts, 0), Some(100));
        assert_eq!(usual_rest(&starts, 2), Some(50));
    }
}
