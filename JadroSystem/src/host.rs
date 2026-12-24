//! The Agent's side.

use crate::contract::Call;
use jadro_helper::{
    Refusal, Request,
    permit::{Permit, protected, valid_unit},
    process::{Place, Stat, may_end},
    redact, terminal,
};
use jadro_link::{Fault, Reply, Session};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::Command,
};

/// Readings of processor time that are this far apart tell what is used now.
const APART: std::ops::Range<Duration> = Duration::from_millis(700)..Duration::from_secs(12);

/// Whom a terminal belongs to, as in `jadro-shell@.service`.
const SHELL_USER: &str = "jadro-shell";

/// How long a terminal stays open without a key being pressed.
fn idle() -> Duration {
    // Shorter only in tests; it can't be made longer.
    let seconds = std::env::var("JADRO_TERMINAL_IDLE_SECONDS").ok();
    let seconds = seconds.and_then(|s| s.parse().ok()).unwrap_or(900);
    Duration::from_secs(seconds.clamp(5, 900))
}

/// When it was taken, and each process's processor time by number and start.
struct Reading {
    at: Instant,
    busy: HashMap<(u32, u64), u64>,
}

#[derive(Clone)]
pub struct Host(Arc<Inner>);

struct Inner {
    processes: bool,
    monitored: Vec<String>,
    helper: Option<PathBuf>,
    terminal: Option<PathBuf>,
    last: Mutex<Option<Reading>>,
}

struct Process {
    pid: u32,
    owner: u32,
    stat: Stat,
    place: Place,
    command: String,
}

fn read_all() -> Vec<Process> {
    let folders = fs::read_dir("/proc").into_iter().flatten().flatten();
    folders
        .filter_map(|folder| {
            let pid: u32 = folder.file_name().to_str()?.parse().ok()?;
            let path = folder.path();
            // Any of these fails if the process ends meanwhile.
            let stat = Stat::parse(&fs::read_to_string(path.join("stat")).ok()?)?;
            let owner = fs::metadata(&path).ok()?.uid();
            let group = fs::read_to_string(path.join("cgroup")).ok()?;
            let line = fs::read(path.join("cmdline")).unwrap_or_default();
            let line = String::from_utf8_lossy(&line);
            Some(Process {
                pid,
                owner,
                stat,
                place: Place::parse(&group),
                command: redact::command(line.trim_end_matches('\0').split('\0'), 300),
            })
        })
        .collect()
}

fn reading(all: &[Process]) -> Reading {
    Reading {
        at: Instant::now(),
        busy: all
            .iter()
            .map(|p| ((p.pid, p.stat.started), p.stat.busy))
            .collect(),
    }
}

/// The names of the accounts on this machine.
fn users() -> HashMap<u32, String> {
    let text = fs::read_to_string("/etc/passwd").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut fields = l.split(':');
            let name = fields.next()?.to_owned();
            Some((fields.nth(1)?.parse().ok()?, name))
        })
        .collect()
}

/// When the computer started, in seconds since 1970, and how many processor cores it has.
fn computer() -> (i64, usize) {
    let text = fs::read_to_string("/proc/stat").unwrap_or_default();
    let started = text
        .lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok());
    let core = |l: &&str| l.starts_with("cpu") && !l.starts_with("cpu ");
    (
        started.unwrap_or(0),
        text.lines().filter(core).count().max(1),
    )
}

impl From<Broken> for Fault {
    fn from(broken: Broken) -> Self {
        match broken {
            Broken::Refused(r) => Fault::new(r.status, r.message),
            Broken::Silent => Fault::new(503, "Jadro's helper on this machine doesn't answer"),
        }
    }
}
enum Broken {
    Refused(Refusal),
    Silent,
}

impl Host {
    /// `None` if the host's administrator switched nothing on.
    pub fn configure(monitored: Vec<String>) -> Option<Self> {
        let processes = std::env::var("JADRO_PROCESSES").as_deref() == Ok("1");
        let helper = std::env::var_os("JADRO_HELPER_SOCKET").map(PathBuf::from);
        let terminal = std::env::var_os("JADRO_TERMINAL_SOCKET").map(PathBuf::from);
        let any = processes || helper.is_some() || terminal.is_some() || !monitored.is_empty();
        any.then(|| {
            Self(Arc::new(Inner {
                processes,
                monitored,
                helper,
                terminal,
                last: Mutex::default(),
            }))
        })
    }

    pub fn capabilities(&self) -> Value {
        json!({"processes":self.0.processes,"services":true,"terminal":self.0.terminal.is_some()})
    }

    /// Answers a call if it is one of these. `names` tells what containers are called, by ID.
    pub async fn answer(
        &self,
        request: &Value,
        names: impl Future<Output = HashMap<String, String>>,
        session: &mut Session,
    ) -> Option<Reply<()>> {
        let call: Call = serde_json::from_value(request.clone()).ok()?;
        let result = match call {
            Call::Processes => self.processes(names).await,
            Call::ProcessSignal {
                pid,
                started,
                force,
            } => {
                let request = Request::Signal {
                    pid,
                    started,
                    force,
                };
                self.help(&request).await.map_err(Fault::from)
            }
            Call::Services => self.services().await,
            Call::ServiceAction { unit, action } => {
                let request = Request::Service { unit, action };
                self.help(&request).await.map_err(Fault::from)
            }
            Call::ServiceLog { unit, lines } => {
                let request = Request::Log { unit, lines };
                self.help(&request).await.map_err(Fault::from)
            }
            Call::TerminalState => Ok(self.terminal_state()),
            Call::Terminal { rows, cols } => {
                return Some(self.terminal(rows, cols, session).await);
            }
        };
        Some(match result {
            Ok(value) => session.send(value.to_string().as_bytes()).await,
            Err(fault) => Err(fault),
        })
    }

    async fn help(&self, request: &Request) -> Result<Value, Broken> {
        let Some(socket) = &self.0.helper else {
            let why = "This machine doesn't have Jadro's helper, which this needs";
            return Err(Broken::Refused(Refusal::new(403, why)));
        };
        let ask = async {
            let mut stream = UnixStream::connect(socket).await.ok()?;
            let mut line = serde_json::to_vec(request).ok()?;
            line.push(b'\n');
            stream.write_all(&line).await.ok()?;
            let mut answer = Vec::new();
            stream.take(8 << 20).read_to_end(&mut answer).await.ok()?;
            serde_json::from_slice::<Value>(&answer).ok()
        };
        let answer = tokio::time::timeout(Duration::from_secs(110), ask).await;
        let mut answer = answer.ok().flatten().ok_or(Broken::Silent)?;
        match serde_json::from_value(answer["refused"].take()) {
            Ok(refusal) => Err(Broken::Refused(refusal)),
            Err(_) => Ok(answer["ok"].take()),
        }
    }

    fn terminal_state(&self) -> Value {
        let on = self.0.terminal.as_ref().is_some_and(|s| s.exists());
        let id = users().into_iter().find(|(_, name)| name == SHELL_USER);
        json!({"on":on && id.is_some(),"user":SHELL_USER})
    }

    async fn terminal(&self, rows: u16, cols: u16, session: &mut Session) -> Reply<()> {
        let off = || Fault::new(403, "The terminal is switched off on this machine");
        let socket = self.0.terminal.as_ref().ok_or_else(off)?;
        let stream = UnixStream::connect(socket).await.map_err(|_| off())?;
        let gone = |_| Fault::new(502, "The terminal ended unexpectedly");
        let (mut shown, mut keys) = stream.into_split();
        keys.write_all(&terminal::size(rows, cols))
            .await
            .map_err(gone)?;
        let mut buffer = vec![0; 16 * 1024];
        // Only what the person types counts, or a program that keeps writing would keep it open.
        let mut typed = tokio::time::Instant::now();
        let mut any = false;
        loop {
            tokio::select! {
                read = shown.read(&mut buffer) => match read {
                    // systemd takes no more than the socket's unit allows, and hangs up at once.
                    Ok(0) | Err(_) if !any => {
                        return Err(Fault::conflict("Four terminals are open already. Close one first"));
                    }
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(count) => {
                        any = true;
                        session.send(&buffer[..count]).await?;
                    }
                },
                message = tokio::time::timeout_at(typed + idle(), session.next()) => {
                    let Ok(message) = message else {
                        return Err(Fault::new(408, "Closed because nothing was typed for 15 minutes"));
                    };
                    let data = match message?.as_deref() {
                        None => return Ok(()),
                        Some([0, data @ ..]) => {
                            typed = tokio::time::Instant::now();
                            terminal::keys(data)
                        }
                        Some([1, a, b, c, d]) => terminal::size(
                            u16::from_be_bytes([*a, *b]),
                            u16::from_be_bytes([*c, *d]),
                        ),
                        Some(_) => continue,
                    };
                    keys.write_all(&data).await.map_err(gone)?;
                }
            }
        }
    }

    async fn permit(&self) -> Permit {
        if self.0.helper.is_none() {
            return Permit::default();
        }
        let offers = self.help(&Request::Offers {}).await.ok();
        offers
            .and_then(|o| serde_json::from_value(o).ok())
            .unwrap_or_default()
    }

    async fn processes(
        &self,
        names: impl Future<Output = HashMap<String, String>>,
    ) -> Reply<Value> {
        if !self.0.processes {
            return Err(Fault::new(403, "This machine doesn't show its processes"));
        }
        let look = || async {
            tokio::task::spawn_blocking(read_all)
                .await
                .map_err(|_| Fault::internal())
        };
        let last = {
            let mut last = self.0.last.lock().unwrap_or_else(PoisonError::into_inner);
            last.take().filter(|r| APART.contains(&r.at.elapsed()))
        };
        let last = match last {
            Some(last) => last,
            None => {
                let first = reading(&look().await?);
                tokio::time::sleep(APART.start).await;
                first
            }
        };
        let all = look().await?;
        let now = reading(&all);
        let ticks = rustix::param::clock_ticks_per_second() as f64;
        let page = rustix::param::page_size() as u64;
        let span = now.at.duration_since(last.at).as_secs_f64() * ticks;
        // Of one processor core, as Activity Monitor and top have it.
        let percent = |p: &Process| {
            let before = last.busy.get(&(p.pid, p.stat.started));
            // One that is new has done everything since the last look.
            let used = p.stat.busy.saturating_sub(before.copied().unwrap_or(0));
            ((used as f64 / span * 1000.0).round() / 10.0).min(100_000.0)
        };
        let (names, permit) = tokio::join!(names, self.permit());
        let (users, (booted, cores)) = (users(), computer());
        let (mut kernel, mut rows) = ((0, 0.0), Vec::new());
        for p in &all {
            if p.stat.kernel {
                kernel = (kernel.0 + 1, kernel.1 + percent(p));
                continue;
            }
            let person = |id: &u32| {
                let name = users.get(id).cloned();
                name.unwrap_or_else(|| id.to_string())
            };
            let (kind, id, name) = match &p.place {
                Place::Container(id) => {
                    let name = names.get(id).cloned();
                    (
                        "container",
                        id[..12].to_owned(),
                        name.unwrap_or_else(|| id[..12].into()),
                    )
                }
                Place::Service(unit) => ("service", unit.clone(), unit.clone()),
                Place::UserService(unit, id) => {
                    ("user_service", format!("{id}/{unit}"), unit.clone())
                }
                Place::Session(id) => ("session", id.to_string(), person(id)),
                Place::System => ("system", String::new(), "System".into()),
            };
            let blocked = match may_end(p.pid, &p.stat, p.owner, &p.place) {
                Err(refusal) => Some(refusal.message),
                Ok(()) if !permit.processes => {
                    Some("Quitting processes is switched off on this machine".into())
                }
                Ok(()) => None,
            };
            rows.push(json!({
                "pid":p.pid,"parent":p.stat.parent,"name":p.stat.name,"state":p.stat.state.to_string(),
                // Accounts inside a container have numbers of their own.
                "user":if p.owner >= 100_000 { None } else { Some(person(&p.owner)) },
                "cpu_percent":percent(p),"memory_bytes":p.stat.pages * page,
                "started":p.stat.started.to_string(),
                "started_at":booted + (p.stat.started as f64 / ticks) as i64,
                "command":p.command,"group":{"kind":kind,"id":id,"name":name},"blocked":blocked,
            }));
        }
        *self.0.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
        Ok(
            json!({"cores":cores,"kernel":{"count":kernel.0,"cpu_percent":(kernel.1 * 10.0).round() / 10.0},
            "can_quit":permit.processes,"items":rows}),
        )
    }

    async fn services(&self) -> Reply<Value> {
        let permit = self.permit().await;
        let units: BTreeSet<&String> = self
            .0
            .monitored
            .iter()
            .chain(&permit.services)
            .chain(&permit.logs)
            .filter(|u| valid_unit(u))
            .collect();
        if units.is_empty() {
            return Ok(json!([]));
        }
        let output = Command::new("/usr/bin/systemctl")
            .args([
                "--system",
                "show",
                "--timestamp=unix",
                "--property=Id,Description,LoadState,ActiveState,SubState,MemoryCurrent,ActiveEnterTimestamp,InactiveEnterTimestamp,Type",
                "--",
            ])
            .args(&units)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(Duration::from_secs(10), output)
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| Fault::new(502, "The machine's services can't be read now"))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let rows: Vec<Value> = units
            .iter()
            .filter_map(|unit| {
                let block = text
                    .split("\n\n")
                    .find(|b| b.lines().any(|l| l.strip_prefix("Id=") == Some(unit.as_str())))?;
                let field = |name: &str| {
                    block
                        .lines()
                        .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                        .unwrap_or_default()
                };
                let state = field("ActiveState");
                let moment = |name: &str| field(name).strip_prefix('@')?.parse::<i64>().ok();
                let since = moment(if state == "active" {
                    "ActiveEnterTimestamp"
                } else {
                    "InactiveEnterTimestamp"
                });
                let known = field("LoadState") == "loaded";
                Some(json!({
                    "name":unit,"title":field("Description"),"state":if known { state } else { "missing" },
                    "detail":field("SubState"),"once":field("Type") == "oneshot",
                    "memory_bytes":field("MemoryCurrent").parse::<u64>().ok().filter(|m| *m < u64::MAX),
                    "since":since,"protected":protected(unit),
                    "can_control":known && permit.services.contains(*unit),
                    "can_read_log":known && permit.logs.contains(*unit),
                }))
            })
            .collect();
        Ok(json!(rows))
    }
}
