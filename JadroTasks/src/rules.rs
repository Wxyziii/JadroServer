//! Automation: rules that react to what Jadro notices, with a typed action or a notification.
//!
//! [`Watch`] decides from what is true now and what was true before which rules apply. It does no
//! work itself, so its limits can be tested exactly.

use crate::{Field, Host, Outcome, Tasks, checked, cron::here, find_action, parse_zone};
use chrono::{DateTime, Timelike, Utc};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// After a rule acted on something, what happens to that very thing is taken for its own doing.
const OWN: i64 = 180;
/// How long an approval can be given.
const PATIENCE: i64 = 3600;
/// So many failures in a row switch a rule off.
const TROUBLE: i64 = 3;
const KEEP: i64 = 100;

#[derive(Debug, Serialize)]
pub struct Limit {
    pub unit: &'static str,
    pub least: u32,
    pub most: u32,
    pub usual: u32,
}

#[derive(Debug, Serialize)]
pub struct Trigger {
    pub id: &'static str,
    pub title: &'static str,
    /// What it is about: `server`, `machine` or, for something about Jadro itself, `jadro`.
    pub subject: &'static str,
    pub limit: Option<Limit>,
    /// For something that has to last: how many minutes, usually.
    pub minutes: Option<u32>,
}

const fn event(id: &'static str, title: &'static str, subject: &'static str) -> Trigger {
    Trigger {
        id,
        title,
        subject,
        limit: None,
        minutes: None,
    }
}
const fn level(
    id: &'static str,
    title: &'static str,
    subject: &'static str,
    usual: u32,
    minutes: u32,
) -> Trigger {
    Trigger {
        id,
        title,
        subject,
        limit: Some(Limit {
            unit: "%",
            least: 1,
            most: 100,
            usual,
        }),
        minutes: Some(minutes),
    }
}

pub const TRIGGERS: &[Trigger] = &[
    event("server.crashed", "Crashes", "server"),
    event("server.out_of_memory", "Runs out of memory", "server"),
    event("server.started", "Is ready to play", "server"),
    event("server.stopped", "Is stopped", "server"),
    event("server.joined", "Someone joins", "server"),
    Trigger {
        id: "server.empty",
        title: "Nobody plays",
        subject: "server",
        limit: None,
        minutes: Some(60),
    },
    level("server.memory", "Memory is above", "server", 90, 5),
    event("machine.offline", "Stops reporting", "machine"),
    event("machine.online", "Reports again", "machine"),
    level("machine.cpu", "Processor is above", "machine", 90, 10),
    level("machine.memory", "Memory is above", "machine", 90, 10),
    level("machine.disk", "A disk is fuller than", "machine", 90, 1),
    event("backup.failed", "The nightly backup fails", "jadro"),
    event("backup.overdue", "The nightly backup is overdue", "jadro"),
    event("disk.failing", "A disk is about to fail", "jadro"),
    event("service.failed", "A watched service fails", "jadro"),
    event("task.failed", "A scheduled task keeps failing", "jadro"),
];

pub fn find_trigger(id: &str) -> Option<&'static Trigger> {
    TRIGGERS.iter().find(|t| t.id == id)
}

/// Actions for the very server a rule was triggered by.
pub const SAME: &[(&str, &str)] = &[
    ("server.start", "Start it"),
    ("server.stop", "Stop it"),
    ("server.restart", "Restart it"),
    ("server.backup", "Back it up"),
];

/// Something as it is now.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Fact {
    /// `server` or `machine`.
    pub kind: &'static str,
    /// For a server the kind of its actions: `game` or `ark`.
    pub target: &'static str,
    pub id: String,
    pub name: String,
    pub machine_id: String,
    /// `running`, `stopped`, `crashed` and so on; `online` or `offline` for a machine.
    pub state: String,
    #[serde(skip)]
    pub crashes: i64,
    #[serde(skip)]
    pub out_of_memory: bool,
    #[serde(skip)]
    pub players: Option<u64>,
    /// In percent.
    #[serde(skip)]
    pub cpu: Option<f64>,
    #[serde(skip)]
    pub memory: Option<f64>,
    /// Each disk's place and how full it is, in percent.
    #[serde(skip)]
    pub disks: Vec<(String, f64)>,
}

/// Something Jadro reported since the last look.
#[derive(Clone, Debug)]
pub struct News {
    pub kind: String,
    pub target: String,
    pub machine_id: String,
}

/// One earlier reading, for the dry run.
#[derive(Clone, Debug)]
pub struct Past {
    pub at: i64,
    /// Where it belongs, such as a disk; one row of readings each.
    pub part: String,
    pub value: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hours {
    /// Minutes after midnight. `to` may be before `from`, for a night.
    pub from: u32,
    pub to: u32,
    pub time_zone: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Then {
    /// `notify`, an action for the same server such as `server.stop`, or any task's action.
    pub action: String,
    /// For any other action than those: a target's id.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub target_name: Option<String>,
    #[serde(default)]
    pub input: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub trigger: String,
    /// One server or machine; any of them without it.
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub subject_name: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub minutes: Option<u32>,
    #[serde(default)]
    pub hours: Option<Hours>,
    pub then: Then,
    /// Someone has to agree first.
    #[serde(default)]
    pub approve: bool,
    /// How long the rule rests for the same server afterwards.
    #[serde(default = "rest")]
    pub pause_minutes: u32,
}
fn rest() -> u32 {
    15
}

impl Rule {
    fn within_hours(&self, now: DateTime<Utc>) -> bool {
        let Some(hours) = &self.hours else {
            return true;
        };
        let zone = hours.time_zone.parse().unwrap_or_else(|_| here());
        let local = now.with_timezone(&zone);
        let minute = local.hour() * 60 + local.minute();
        if hours.from <= hours.to {
            (hours.from..hours.to).contains(&minute)
        } else {
            minute >= hours.from || minute < hours.to
        }
    }

    /// Whether a lasting state holds for this thing now, by part. `None` if nobody can tell.
    fn holds(&self, fact: &Fact) -> Vec<(String, bool, String)> {
        let limit = f64::from(self.limit.unwrap_or(100));
        let one = |value: Option<f64>, what: &str| match value {
            Some(v) => vec![(
                String::new(),
                v > limit,
                format!("{{}}: {what} at {v:.0} %"),
            )],
            None => Vec::new(),
        };
        match self.trigger.as_str() {
            "server.empty" => {
                let empty = fact.state == "running" && fact.players == Some(0);
                let text = format!(
                    "Nobody played on {{}} for {}",
                    span(self.minutes.unwrap_or(0))
                );
                vec![(String::new(), empty, text)]
            }
            "server.memory" if fact.state != "running" => {
                vec![(String::new(), false, String::new())]
            }
            "server.memory" | "machine.memory" => one(fact.memory, "memory"),
            "machine.cpu" => one(fact.cpu, "processor"),
            "machine.disk" => fact
                .disks
                .iter()
                .map(|(place, full)| {
                    (
                        place.clone(),
                        *full > limit,
                        format!("{{}}: {place} is {full:.0} % full"),
                    )
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn span(minutes: u32) -> String {
    match minutes {
        0 => "a moment".into(),
        1 => "1 minute".into(),
        60 => "an hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

/// A rule applies.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub rule: String,
    pub subject: String,
    pub name: String,
    pub machine_id: String,
    /// `game` or `ark`, for an action on the same server.
    pub target: &'static str,
    pub happened: String,
}

/// What was true at the last look, and what each rule did about it.
#[derive(Default)]
pub struct Watch {
    before: HashMap<String, Fact>,
    /// Since when a rule's lasting state holds, by rule, thing and part.
    since: HashMap<(String, String, String), i64>,
    /// Those that were acted on; again only after the state ended.
    done: HashSet<(String, String, String)>,
    last: HashMap<(String, String), i64>,
    /// When a rule's own work on something ended.
    own: HashMap<(String, String), i64>,
}

/// What happened between two looks at a server or machine, with `{}` for its name.
fn events(before: &Fact, now: &Fact) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    let mut say = |id, text: &str| found.push((id, text.to_owned()));
    let turned = |to: &str| now.state == to && before.state != to;
    if now.kind == "machine" {
        if turned("offline") {
            say("machine.offline", "{} stopped reporting");
        } else if turned("online") {
            say("machine.online", "{} reports again");
        }
        return found;
    }
    if now.out_of_memory && !before.out_of_memory {
        say("server.out_of_memory", "{} ran out of memory");
    }
    if turned("crashed") || now.crashes > before.crashes {
        say("server.crashed", "{} crashed");
    }
    // A machine that comes back tells nothing new about its servers.
    if turned("running") && before.state != "unreachable" {
        say("server.started", "{} is ready to play");
    }
    if turned("stopped") && before.state != "unreachable" {
        say("server.stopped", "{} stopped");
    }
    // Someone may join before the first look at a server that just started.
    let was = match before.state.as_str() {
        "running" => before.players,
        "unreachable" => None,
        _ => Some(0),
    };
    if now.state == "running"
        && let (Some(was), Some(is)) = (was, now.players)
        && is > was
    {
        let text = if is == 1 {
            "1 person plays"
        } else {
            "more people play"
        };
        say("server.joined", &format!("Someone joined {{}} ({text})"));
    }
    found
}

impl Watch {
    fn may(&mut self, id: &str, rule: &Rule, subject: &str, now: DateTime<Utc>) -> bool {
        let key = (id.to_owned(), subject.to_owned());
        let rested = self
            .last
            .get(&key)
            .is_none_or(|at| now.timestamp() - at >= i64::from(rule.pause_minutes) * 60);
        if !rested || !rule.within_hours(now) {
            return false;
        }
        self.last.insert(key, now.timestamp());
        true
    }

    /// A rule's action ended, so the changes it caused aren't news to that rule.
    pub fn acted(&mut self, rule: &str, subject: &str, now: i64) {
        self.own.insert((rule.to_owned(), subject.to_owned()), now);
    }

    fn own_doing(&self, rule: &str, subject: &str, now: i64) -> bool {
        self.own
            .get(&(rule.to_owned(), subject.to_owned()))
            .is_some_and(|at| now - at < OWN)
    }

    pub fn look(
        &mut self,
        rules: &[(String, Rule)],
        facts: Vec<Fact>,
        news: &[News],
        now: DateTime<Utc>,
    ) -> Vec<Hit> {
        let mut hits = Vec::new();
        for fact in &facts {
            let happened = self
                .before
                .get(&fact.id)
                .map_or(Vec::new(), |before| events(before, fact));
            for (id, rule) in rules {
                if rule.subject.as_ref().is_some_and(|s| *s != fact.id)
                    || find_trigger(&rule.trigger).is_none_or(|t| t.subject != fact.kind)
                {
                    continue;
                }
                let hit = |text: String| Hit {
                    rule: id.clone(),
                    subject: fact.id.clone(),
                    name: fact.name.clone(),
                    machine_id: fact.machine_id.clone(),
                    target: fact.target,
                    happened: text.replace("{}", &fact.name),
                };
                if let Some((_, text)) = happened.iter().find(|(e, _)| *e == rule.trigger)
                    && !self.own_doing(id, &fact.id, now.timestamp())
                    && self.may(id, rule, &fact.id, now)
                {
                    hits.push(hit(text.clone()));
                }
                for (part, holds, text) in rule.holds(fact) {
                    let key = (id.clone(), fact.id.clone(), part);
                    if !holds {
                        self.since.remove(&key);
                        self.done.remove(&key);
                        continue;
                    }
                    let since = *self.since.entry(key.clone()).or_insert(now.timestamp());
                    let lasted =
                        now.timestamp() - since >= i64::from(rule.minutes.unwrap_or(0)) * 60;
                    if lasted && !self.done.contains(&key) && self.may(id, rule, &fact.id, now) {
                        self.done.insert(key);
                        hits.push(hit(text));
                    }
                }
            }
        }
        for item in news {
            for (id, rule) in rules.iter().filter(|(_, r)| r.trigger == item.kind) {
                if find_trigger(&rule.trigger).is_some_and(|t| t.subject == "jadro")
                    && self.may(id, rule, &item.target, now)
                {
                    let title = find_trigger(&rule.trigger).map_or("", |t| t.title);
                    let detail = if item.target.is_empty() || item.kind == "backup.overdue" {
                        String::new()
                    } else {
                        format!(" ({})", item.target)
                    };
                    hits.push(Hit {
                        rule: id.clone(),
                        subject: item.target.clone(),
                        name: String::new(),
                        machine_id: item.machine_id.clone(),
                        target: "",
                        happened: format!("{title}{detail}"),
                    });
                }
            }
        }
        // What a changed or deleted rule remembered is forgotten.
        let known: HashSet<&String> = rules.iter().map(|r| &r.0).collect();
        self.since.retain(|k, _| known.contains(&k.0));
        self.done.retain(|k| known.contains(&k.0));
        for fact in facts {
            self.before.insert(fact.id.clone(), fact);
        }
        hits
    }

    /// When a rule last applied to something, from before a restart.
    pub fn recall(&mut self, rule: String, subject: String, at: i64) {
        self.last.insert((rule, subject), at);
    }

    pub fn forget(&mut self, rule: &str) {
        self.since.retain(|k, _| k.0 != rule);
        self.done.retain(|k| k.0 != rule);
        self.last.retain(|k, _| k.0 != rule);
        self.own.retain(|k, _| k.0 != rule);
    }
}

/// When a rule about a lasting state would have applied to earlier readings, oldest first.
pub fn would_have(rule: &Rule, readings: &[Past]) -> Vec<i64> {
    // Two readings further apart than this don't belong together.
    const GAP: i64 = 900;
    let above = f64::from(rule.limit.unwrap_or(0));
    let need = i64::from(rule.minutes.unwrap_or(0)) * 60;
    let mut parts: HashMap<&str, (i64, i64, bool)> = HashMap::new();
    let (mut out, mut last) = (Vec::new(), i64::MIN);
    for r in readings {
        let holds = if rule.trigger == "server.empty" {
            r.value == 0.0
        } else {
            r.value > above
        };
        if !holds {
            parts.remove(r.part.as_str());
            continue;
        }
        let state = parts.entry(&r.part).or_insert((r.at, r.at, false));
        if r.at - state.1 > GAP {
            *state = (r.at, r.at, false);
        }
        state.1 = r.at;
        let rested = last == i64::MIN || r.at - last >= i64::from(rule.pause_minutes) * 60;
        let hours = DateTime::from_timestamp(r.at, 0).is_some_and(|at| rule.within_hours(at));
        if !state.2 && r.at - state.0 >= need && rested && hours {
            state.2 = true;
            last = r.at;
            out.push(r.at);
        }
    }
    out
}

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct Stored {
    pub id: String,
    pub revision: i64,
    pub name: String,
    pub enabled: bool,
    pub document: String,
    pub failures: i64,
}

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct RuleRun {
    pub id: i64,
    pub rule_id: String,
    pub at: i64,
    pub finished_at: Option<i64>,
    pub happened: String,
    pub machine_id: String,
    pub action: String,
    pub target: String,
    pub target_name: String,
    pub input: String,
    pub state: String,
    pub message: Option<String>,
    pub actor: Option<String>,
}

impl RuleRun {
    pub(crate) fn shown(&self, rule: &str) -> Value {
        json!({"id":self.id.to_string(),"rule_id":self.rule_id,"rule_name":rule,"at":self.at,
            "finished_at":self.finished_at,"happened":self.happened,"action":self.action,
            "target_name":self.target_name,"input":serde_json::from_str::<Value>(&self.input).unwrap_or_default(),
            "state":self.state,"message":self.message,"actor":self.actor,
            "expires_at":(self.state == "waiting").then_some(self.at + PATIENCE)})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleDraft {
    pub revision: Option<i64>,
    pub name: String,
    #[serde(default = "crate::yes")]
    pub enabled: bool,
    pub rule: Rule,
}

/// Warnings to players for actions on the same server.
pub(crate) fn same_fields(action: &str) -> &'static [Field] {
    let verb = action.split_once('.').map_or("", |a| a.1);
    find_action(&format!("game.{verb}")).map_or(&[], |a| a.fields)
}

impl<H: Host> Tasks<H> {
    pub(crate) async fn check_rule(&self, mut rule: Rule, kept: Option<&Rule>) -> Reply<Rule> {
        let trigger = find_trigger(&rule.trigger)
            .ok_or_else(|| Fault::invalid("Choose what the rule waits for"))?;
        match &trigger.limit {
            Some(limit) => {
                let value = rule.limit.unwrap_or(limit.usual);
                if !(limit.least..=limit.most).contains(&value) {
                    return Err(Fault::invalid(format!(
                        "The limit goes from {} to {} {}",
                        limit.least, limit.most, limit.unit
                    )));
                }
                rule.limit = Some(value);
            }
            None => rule.limit = None,
        }
        rule.minutes = trigger.minutes.map(|usual| rule.minutes.unwrap_or(usual));
        if rule.minutes.is_some_and(|m| m > 1440) {
            return Err(Fault::invalid("It can last at most a day"));
        }
        if !(5..=1440).contains(&rule.pause_minutes) {
            return Err(Fault::invalid(
                "A rule rests between 5 minutes and a day before it acts again",
            ));
        }
        if let Some(hours) = &rule.hours {
            parse_zone(&hours.time_zone)?;
            if hours.from >= 1440 || hours.to >= 1440 || hours.from == hours.to {
                return Err(Fault::invalid("Choose from when to when the rule counts"));
            }
        }
        if trigger.subject == "jadro" {
            rule.subject = None;
        }
        rule.subject_name = None;
        if let Some(subject) = &rule.subject {
            let facts = self.host.facts().await?;
            let found = facts
                .into_iter()
                .find(|f| f.kind == trigger.subject && f.id == *subject);
            rule.subject_name = found
                .map(|f| f.name)
                .or_else(|| {
                    let old = kept.filter(|k| k.subject == rule.subject)?;
                    old.subject_name.clone()
                })
                .map(Some)
                .ok_or_else(|| Fault::invalid("Choose what the rule is about"))?;
        }
        let then = &mut rule.then;
        if then.action == "notify" {
            *then = Then {
                action: "notify".into(),
                target: None,
                target_name: None,
                input: Default::default(),
            };
            rule.approve = false;
            return Ok(rule);
        }
        if SAME.iter().any(|(id, _)| *id == then.action) {
            if trigger.subject != "server" {
                return Err(Fault::invalid("Choose which server this is for"));
            }
            let game = then.action.replace("server.", "game.");
            let action = find_action(&game).ok_or_else(Fault::internal)?;
            then.input = checked(action, &then.input)?;
            (then.target, then.target_name) = (None, None);
            return Ok(rule);
        }
        let action =
            find_action(&then.action).ok_or_else(|| Fault::invalid("Choose what to do"))?;
        then.input = checked(action, &then.input)?;
        let target = then.target.clone().unwrap_or_default();
        let known = match self.host.targets().await {
            Ok(all) => all
                .into_iter()
                .find(|t| t.kind == action.target && t.id == target),
            Err(_) => None,
        };
        if known
            .as_ref()
            .is_some_and(|t| t.without.contains(&action.id))
        {
            return Err(Fault::invalid("This can't be done here"));
        }
        then.target_name = known
            .map(|t| t.name)
            .or_else(|| {
                let old = kept.filter(|k| k.then.target.as_deref() == Some(target.as_str()))?;
                old.then.target_name.clone()
            })
            .map(Some)
            .ok_or_else(|| Fault::invalid("Choose what the action is for"))?;
        Ok(rule)
    }

    /// Writes down that a rule applied and does what it says.
    async fn fire(&self, stored: &Stored, rule: &Rule, hit: Hit) -> Reply<()> {
        let subject = hit.happened.clone();
        let same = SAME.iter().any(|(id, _)| *id == rule.then.action);
        let (action, target, target_name) = if same {
            let action = rule.then.action.replacen("server", hit.target, 1);
            (action, hit.subject.clone(), hit.name.clone())
        } else {
            (
                rule.then.action.clone(),
                rule.then.target.clone().unwrap_or_default(),
                rule.then.target_name.clone().unwrap_or_default(),
            )
        };
        let notify = action == "notify";
        let state = match (notify, rule.approve) {
            (true, _) => "succeeded",
            (_, true) => "waiting",
            _ => "running",
        };
        let run: Option<RuleRun> = sqlx::query_as(
            "INSERT INTO rule_runs(rule_id,subject,happened,machine_id,action,target,target_name,input,state,finished_at)
             VALUES(?,?,?,?,?,?,?,?,?,CASE ? WHEN 'succeeded' THEN unixepoch() END) ON CONFLICT DO NOTHING RETURNING *",
        )
        .bind(&stored.id)
        .bind(&hit.subject)
        .bind(&subject)
        .bind(&hit.machine_id)
        .bind(&action)
        .bind(&target)
        .bind(&target_name)
        .bind(Value::Object(rule.then.input.clone()).to_string())
        .bind(state)
        .bind(state)
        .fetch_optional(&self.db)
        .await?;
        // The same is still going on or waits for an answer.
        let Some(run) = run else {
            return Ok(());
        };
        match state {
            "succeeded" => {
                let text = format!("{}: {subject}", stored.name);
                self.host.tell(&hit.machine_id, "rule.notice", &text).await;
            }
            "waiting" => {
                let text = format!("{}: {subject}", stored.name);
                self.host.tell(&hit.machine_id, "rule.waiting", &text).await;
            }
            _ => self.carry_out(run),
        }
        self.tidy_rule(&stored.id).await
    }

    pub(crate) fn carry_out(&self, run: RuleRun) {
        let me = self.clone();
        tokio::spawn(async move {
            let work = {
                let (host, run) = (me.host.clone(), run.clone());
                tokio::spawn(async move {
                    let action = find_action(&run.action)
                        .ok_or_else(|| Fault::invalid("Jadro doesn't know this action anymore"))?;
                    let input = serde_json::from_str(&run.input).unwrap_or_default();
                    host.run(action.id, &run.target, &input).await
                })
            };
            let result = work.await.unwrap_or_else(|_| Err(Fault::internal()));
            if let Err(error) = me.finish(&run, result).await {
                tracing::error!(%error, "cannot store what a rule did");
            }
        });
    }

    async fn finish(&self, run: &RuleRun, result: Reply<Outcome>) -> Reply<()> {
        let now = Utc::now().timestamp();
        crate::lock(&self.watch).acted(&run.rule_id, &run.target, now);
        let (state, message) = match result {
            Ok(Outcome::Done) => ("succeeded", None),
            Ok(Outcome::Skipped(why)) => ("skipped", Some(why)),
            Err(fault) => ("failed", Some(fault.message)),
        };
        sqlx::query("UPDATE rule_runs SET state=?,message=?,finished_at=? WHERE id=?")
            .bind(state)
            .bind(message.map(|m| m.chars().take(1000).collect::<String>()))
            .bind(now)
            .bind(run.id)
            .execute(&self.db)
            .await?;
        if state == "succeeded" {
            sqlx::query("UPDATE rules SET failures=0 WHERE id=?")
                .bind(&run.rule_id)
                .execute(&self.db)
                .await?;
        }
        if state != "failed" {
            return Ok(());
        }
        let after: Option<(i64, String)> = sqlx::query_as(
            "UPDATE rules SET failures=failures+1,enabled=CASE WHEN failures+1>=? THEN 0 ELSE enabled END,
             revision=revision+1 WHERE id=? RETURNING failures,name",
        )
        .bind(TROUBLE)
        .bind(&run.rule_id)
        .fetch_optional(&self.db)
        .await?;
        if let Some((TROUBLE, name)) = after {
            self.host.tell(&run.machine_id, "rule.failed", &name).await;
        }
        Ok(())
    }

    async fn tidy_rule(&self, rule: &str) -> Reply<()> {
        sqlx::query("DELETE FROM rule_runs WHERE rule_id=? AND state NOT IN ('waiting','running') AND id NOT IN (SELECT id FROM rule_runs WHERE rule_id=? ORDER BY id DESC LIMIT ?)")
            .bind(rule).bind(rule).bind(KEEP).execute(&self.db).await?;
        Ok(())
    }

    pub(crate) async fn stored_rules(&self) -> Reply<Vec<Stored>> {
        Ok(sqlx::query_as("SELECT * FROM rules ORDER BY name, id")
            .fetch_all(&self.db)
            .await?)
    }

    /// One look at everything.
    pub(crate) async fn react(&self, news: &[News]) -> Reply<()> {
        sqlx::query("UPDATE rule_runs SET state='expired',finished_at=unixepoch(),message='Nobody answered within an hour' WHERE state='waiting' AND at<unixepoch()-?")
            .bind(PATIENCE).execute(&self.db).await?;
        let stored: Vec<Stored> = self
            .stored_rules()
            .await?
            .into_iter()
            .filter(|r| r.enabled)
            .collect();
        let rules: Vec<(String, Rule)> = stored
            .iter()
            .filter_map(|s| Some((s.id.clone(), serde_json::from_str(&s.document).ok()?)))
            .collect();
        let facts = self.host.facts().await?;
        let hits = crate::lock(&self.watch).look(&rules, facts, news, Utc::now());
        for hit in hits {
            let stored = stored.iter().find(|s| s.id == hit.rule);
            let rule = rules.iter().find(|r| r.0 == hit.rule);
            if let (Some(stored), Some((_, rule))) = (stored, rule) {
                self.fire(stored, rule, hit).await?;
            }
        }
        Ok(())
    }

    /// A restart doesn't end the rest a rule takes.
    pub(crate) async fn recall(&self) -> Reply<()> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT rule_id,subject,max(at) FROM rule_runs GROUP BY rule_id,subject",
        )
        .fetch_all(&self.db)
        .await?;
        let mut watch = crate::lock(&self.watch);
        for (rule, subject, at) in rows {
            watch.recall(rule, subject, at);
        }
        Ok(())
    }

    /// Watches until Core stops.
    pub async fn keep_rules(self) {
        let closed = sqlx::query("UPDATE rule_runs SET state='failed',finished_at=unixepoch(),message='Jadro restarted meanwhile' WHERE state='running'")
            .execute(&self.db).await;
        if let Err(error) = closed {
            tracing::error!(%error, "cannot close interrupted rules");
        }
        if let Err(error) = self.recall().await {
            tracing::error!(%error, "cannot read when rules last applied");
        }
        // Agents need a moment to connect, or everything would look as if it had just started.
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        let mut after = self.host.news(None).await.map_or(0, |n| n.0);
        loop {
            match self.host.news(Some(after)).await {
                Ok((last, news)) => {
                    after = last;
                    if let Err(error) = self.react(&news).await {
                        tracing::error!(%error, "looking after the rules failed");
                    }
                }
                Err(error) => tracing::error!(%error, "cannot read what was reported"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }
}
