use jadro_helper::{
    Action, Line, Refusal, Request,
    permit::Permit,
    process::{Place, Stat, may_end},
    redact,
};
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::MetadataExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const AT_ONCE: usize = 8;
const PATIENCE: Duration = Duration::from_secs(100);

type Answer = Result<Value, Refusal>;

fn user_id(name: &str) -> io::Result<u32> {
    let users = fs::read_to_string("/etc/passwd")?;
    users
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.first() == Some(&name))
        .and_then(|f| f.get(2)?.parse().ok())
        .ok_or_else(|| io::Error::other(format!("there is no user {name}")))
}

/// Read anew each time, so a change counts at once. A file someone else could have written allows
/// nothing.
fn permit(path: &Path) -> Permit {
    let read = || -> Result<Permit, String> {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let about = file.metadata().map_err(|e| e.to_string())?;
        if !about.is_file() || about.uid() != 0 || about.mode() & 0o022 != 0 {
            return Err("only root may be able to write it".into());
        }
        let mut text = String::new();
        file.take(64 * 1024)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        Permit::parse(&text)
    };
    read().unwrap_or_else(|why| {
        eprintln!("{} allows nothing: {why}", path.display());
        Permit::default()
    })
}

/// Runs one of the two programs below. Nothing from a request becomes an option.
fn program(path: &str, arguments: &[&str]) -> Result<Vec<u8>, Refusal> {
    let failed = |why: &str| Refusal::new(502, why);
    let mut child = Command::new(path)
        .args(arguments)
        .env_clear()
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failed("The system's own program didn't start"))?;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let reader = std::thread::spawn(move || {
        let mut data = Vec::new();
        if let Some(out) = out.as_mut() {
            let _ = out.take(8 << 20).read_to_end(&mut data);
        }
        data
    });
    let since = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if since.elapsed() < PATIENCE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed("It takes too long. Look at the service's state"));
            }
        }
    };
    let data = reader.join().unwrap_or_default();
    if status.success() {
        return Ok(data);
    }
    let mut why = String::new();
    if let Some(err) = err.as_mut() {
        let _ = err.take(2000).read_to_string(&mut why);
    }
    let first = why.lines().next().unwrap_or("The service didn't do it");
    Err(Refusal::new(409, redact::text(first, 300)))
}

fn signal(permit: &Permit, pid: u32, started: u64, force: bool) -> Answer {
    if !permit.processes {
        let why = "Quitting processes is switched off on this machine";
        return Err(Refusal::new(403, why));
    }
    let gone = || Refusal::new(404, "This process has already ended");
    let number = i32::try_from(pid).ok().and_then(Pid::from_raw);
    // Held from here on, so what is checked is what is ended.
    let handle = number
        .and_then(|n| pidfd_open(n, PidfdFlags::empty()).ok())
        .ok_or_else(gone)?;
    let folder = PathBuf::from(format!("/proc/{pid}"));
    let read = |name: &str| fs::read_to_string(folder.join(name)).map_err(|_| gone());
    let stat = Stat::parse(&read("stat")?).ok_or_else(gone)?;
    if stat.started != started {
        return Err(gone());
    }
    let owner = fs::metadata(&folder).map_err(|_| gone())?.uid();
    may_end(pid, &stat, owner, &Place::parse(&read("cgroup")?))?;
    let signal = if force { Signal::KILL } else { Signal::TERM };
    pidfd_send_signal(&handle, signal).map_err(|_| gone())?;
    Ok(json!({"name":stat.name}))
}

fn log(permit: &Permit, unit: &str, lines: u32) -> Answer {
    permit.log(unit)?;
    let (unit, lines) = (
        format!("--unit={unit}"),
        format!("--lines={}", lines.clamp(1, 1000)),
    );
    let fixed = [
        "--output=json",
        "--no-pager",
        "--quiet",
        "--output-fields=MESSAGE,PRIORITY",
    ];
    let mut arguments = vec![unit.as_str(), lines.as_str()];
    arguments.extend(fixed);
    let data = program("/usr/bin/journalctl", &arguments)?;
    let lines: Vec<Line> = data
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let entry: Value = serde_json::from_slice(line).ok()?;
            let text = match &entry["MESSAGE"] {
                Value::String(text) => text.clone(),
                // Bytes that aren't text.
                Value::Array(bytes) => {
                    let bytes: Vec<u8> = bytes
                        .iter()
                        .filter_map(|b| b.as_u64()?.try_into().ok())
                        .collect();
                    String::from_utf8_lossy(&bytes).into_owned()
                }
                _ => return None,
            };
            let level = match entry["PRIORITY"].as_str() {
                Some("0" | "1" | "2" | "3") => "error",
                Some("4") => "warning",
                _ => "info",
            };
            let at: i64 = entry["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
            Some(Line {
                at: at / 1_000_000,
                level: level.into(),
                text: redact::text(&text, 2000),
            })
        })
        .collect();
    Ok(json!(lines))
}

fn service(permit: &Permit, unit: &str, action: Action) -> Answer {
    permit.service(unit)?;
    let arguments = ["--no-ask-password", action.word(), "--", unit];
    program("/usr/bin/systemctl", &arguments).map(|_| Value::Null)
}

fn perform(request: &Request, config: &Path) -> Answer {
    let permit = permit(config);
    match request {
        Request::Offers {} => Ok(json!(permit)),
        Request::Signal {
            pid,
            started,
            force,
        } => signal(&permit, *pid, *started, *force),
        Request::Service { unit, action } => service(&permit, unit, *action),
        Request::Log { unit, lines } => log(&permit, unit, *lines),
    }
}

fn converse(mut stream: UnixStream, config: &Path) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut data = Vec::new();
    let mut byte = [0];
    while data.len() < 4096 && stream.read(&mut byte)? == 1 && byte[0] != b'\n' {
        data.push(byte[0]);
    }
    let answer = match serde_json::from_slice::<Request>(&data) {
        Ok(request) => {
            let answer = perform(&request, config);
            // The helper's own record, which nobody but root can change.
            match (&request, &answer) {
                (Request::Offers {} | Request::Log { .. }, Ok(_)) => {}
                (_, Ok(value)) => println!("done: {request:?} {value}"),
                (_, Err(refusal)) => println!("refused: {request:?} {}", refusal.message),
            }
            answer
        }
        Err(_) => Err(Refusal::new(
            501,
            "The helper on this machine doesn't know this",
        )),
    };
    let body = match answer {
        Ok(value) => json!({"ok":value}),
        Err(refusal) => json!({"refused":refusal}),
    };
    stream.write_all(body.to_string().as_bytes())
}

pub fn run() -> io::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [socket, config, user] = &arguments[..] else {
        return Err(io::Error::other("usage: jadro-helper SOCKET CONFIG USER"));
    };
    let friend = user_id(user)?;
    let (socket, config) = (PathBuf::from(socket), Arc::new(PathBuf::from(config)));
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    println!("ready for {user}: {}", json!(permit(&config)));
    let busy = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        // The folder keeps others out already; this holds even if someone changes it.
        let peer = rustix::net::sockopt::socket_peercred(&stream);
        if !peer.is_ok_and(|p| p.uid.as_raw() == friend) {
            println!("refused: a caller that isn't {user}");
            continue;
        }
        if busy.load(Ordering::SeqCst) >= AT_ONCE {
            continue;
        }
        busy.fetch_add(1, Ordering::SeqCst);
        let (config, busy) = (config.clone(), busy.clone());
        std::thread::spawn(move || {
            let _ = converse(stream, &config);
            busy.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}
