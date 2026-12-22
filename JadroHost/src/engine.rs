//! Sets the PC up and runs it. Everything lives in a Linux of its own ("JadroHost" in WSL), so
//! nothing is installed in Windows besides WSL itself, and removing it leaves nothing behind.

use crate::invite::Invite;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::Sender,
};

const DISTRO: &str = "JadroHost";
const IMAGES: &str = "https://cloud-images.ubuntu.com/wsl/releases/24.04/current";
/// Tests bring a server of their own.
fn images() -> String {
    #[cfg(test)]
    if let Ok(url) = std::env::var("JADRO_TEST_IMAGES") {
        return url;
    }
    IMAGES.into()
}
const IMAGE: &str = "ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz";
/// Seconds before another try at a download.
const PAUSE: u64 = if cfg!(test) { 0 } else { 5 };
/// WSL 2 with systemd needs at least Windows 10 version 21H2.
const OLDEST_WINDOWS: u32 = 19044;

const FILES: [(&str, &[u8]); 12] = [
    ("jadro-agent", include_bytes!("../payload/jadro-agent")),
    ("release", include_bytes!("../payload/release")),
    ("host-setup.sh", include_bytes!("../linux/host-setup.sh")),
    ("host-stop.sh", include_bytes!("../linux/host-stop.sh")),
    ("host-status.sh", include_bytes!("../linux/host-status.sh")),
    (
        "setup-wsl.sh",
        include_bytes!("../../deploy/windows-pc/setup-wsl.sh"),
    ),
    (
        "jadro-ark-network.sh",
        include_bytes!("../../deploy/ark/jadro-ark-network.sh"),
    ),
    (
        "jadro-ark-network.service",
        include_bytes!("../../deploy/ark/jadro-ark-network.service"),
    ),
    (
        "jadro-ark-network-check.service",
        include_bytes!("../../deploy/ark/jadro-ark-network-check.service"),
    ),
    (
        "jadro-ark-network-check.timer",
        include_bytes!("../../deploy/ark/jadro-ark-network-check.timer"),
    ),
    ("host-home.py", include_bytes!("../linux/host-home.py")),
    ("host-check.sh", include_bytes!("../linux/host-check.sh")),
];

pub const STEPS: [&str; 7] = [
    "Checking Windows",
    "Turning on Linux in Windows",
    "Downloading Linux",
    "Preparing Linux",
    "Installing the map runner",
    "Joining the private network",
    "Connecting to Jadro",
];

/// The steps before this one need no invite.
pub const PREPARED: usize = 5;

/// What the window hears from a running setup.
#[derive(Debug, PartialEq)]
pub enum Event {
    Step(usize),
    /// Of the step under way, from 0 to 1.
    Part(f32),
    Line(String),
    Restart,
    Failed(String),
    /// Everything that needs no invite is there.
    Prepared,
    Ready,
}

/// Kept between starts of the app.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    /// Only until the setup is done.
    pub invite: Option<Invite>,
    pub memory_gb: u64,
    pub name: String,
    pub done: bool,
    /// The files in Linux are from this version of the app.
    pub release: String,
}

/// Differs whenever a file for Linux does.
pub fn release() -> String {
    let mut hash = Sha256::new();
    for (name, data) in FILES {
        hash.update(name);
        hash.update(data);
    }
    hex(&hash.finalize())[..16].to_owned()
}

pub fn folder() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("JadroHost")
}

impl State {
    pub fn load() -> Self {
        fs::read(folder().join("state.json"))
            .ok()
            .and_then(|t| serde_json::from_slice(&t).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> Result<(), String> {
        fs::create_dir_all(folder()).map_err(|e| e.to_string())?;
        let text = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        fs::write(folder().join("state.json"), text).map_err(|e| format!("Couldn't save: {e}"))
    }
}

fn quiet(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    command.env("WSL_UTF8", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        command.creation_flags(0x0800_0000);
    }
    command
}

fn wsl(arguments: &[&str]) -> Command {
    let mut command = quiet("wsl.exe");
    command.args(arguments);
    command
}

/// A command inside the app's own Linux, as root.
fn inside(script: &str) -> Command {
    wsl(&[
        "-d",
        DISTRO,
        "-u",
        "root",
        "--cd",
        "/",
        "--exec",
        "/bin/bash",
        "-c",
        script,
    ])
}

fn output(mut command: Command) -> (bool, String) {
    match command.stdin(Stdio::null()).output() {
        Ok(out) => {
            let text = [out.stdout, out.stderr].concat();
            (
                out.status.success(),
                String::from_utf8_lossy(&text)
                    .replace('\0', "")
                    .trim()
                    .to_owned(),
            )
        }
        Err(error) => (false, error.to_string()),
    }
}

/// Only what the command itself says: wsl.exe adds warnings of its own to the errors, about a
/// proxy for example.
fn answer(mut command: Command) -> Result<String, String> {
    let out = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let text = |data: &[u8]| {
        String::from_utf8_lossy(data)
            .replace('\0', "")
            .trim()
            .to_owned()
    };
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        Err(text(&[out.stdout, out.stderr].concat()))
    }
}

fn powershell(script: &str) -> (bool, String) {
    let mut command = quiet("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    output(command)
}

fn installed() -> bool {
    let (good, list) = output(wsl(&["--list", "--quiet"]));
    good && list.lines().any(|l| l.trim() == DISTRO)
}

/// Sets `key` in a section of `.wslconfig` and leaves everything else as the user has it.
pub fn set_line(text: &str, section: &str, key: &str, value: &str) -> String {
    let head = format!("[{section}]");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let is_head = |l: &str| l.trim().starts_with('[');
    let at = match lines
        .iter()
        .position(|l| l.trim().eq_ignore_ascii_case(&head))
    {
        Some(at) => at,
        None => {
            lines.push(head);
            lines.len() - 1
        }
    };
    let end = lines[at + 1..]
        .iter()
        .position(|l| is_head(l))
        .map_or(lines.len(), |n| at + 1 + n);
    let line = format!("{key}={value}");
    let same = |l: &String| {
        l.split('=')
            .next()
            .is_some_and(|k| k.trim().eq_ignore_ascii_case(key))
    };
    match lines[at + 1..end].iter().position(same) {
        Some(n) => lines[at + 1 + n] = line,
        None => lines.insert(at + 1, line),
    }
    lines.join("\r\n") + "\r\n"
}

/// The step a line of the setup inside Linux belongs to.
pub fn step_of(line: &str) -> Option<usize> {
    let name = line.strip_prefix("== ")?;
    Some(match name {
        "Preparing Linux" => 3,
        n if n.starts_with("Docker") => 4,
        "Joining the private network" => 5,
        "Jadro Agent" | "Opening the maps to players" => 6,
        _ => return None,
    })
}

/// The checksum of `file` in a list as `sha256sum` writes it.
pub fn listed_sum<'a>(list: &'a str, file: &str) -> Option<&'a str> {
    list.lines().find_map(|line| {
        let (sum, name) = line.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file && sum.len() == 64).then_some(sum)
    })
}

pub struct Engine {
    pub tell: Sender<Event>,
}

impl Engine {
    fn say(&self, event: Event) {
        let _ = self.tell.send(event);
    }

    /// Finds what this PC is missing and gets it, as far as that goes without an invite.
    /// Looks first at every part, so it is quick when all is there.
    pub fn prepare(&self) {
        self.end(self.get_parts(), Event::Prepared);
    }

    /// Joins with the invite once `prepare` is through.
    pub fn join(&self, mut state: State) {
        self.end(self.connect(&mut state).map(|()| true), Event::Ready);
    }

    /// Before each start of a PC that is set up: every part is there and from this app.
    pub fn mend(&self, mut state: State) {
        self.end(self.mend_parts(&mut state), Event::Ready);
    }

    fn end(&self, result: Result<bool, String>, done: Event) {
        self.say(match result {
            Ok(true) => done,
            Ok(false) => Event::Restart,
            Err(problem) => Event::Failed(problem),
        });
    }

    fn get_parts(&self) -> Result<bool, String> {
        self.say(Event::Step(0));
        self.check_windows()?;
        self.say(Event::Step(1));
        if !self.turn_on_wsl()? {
            open_after_restart();
            return Ok(false);
        }
        if !installed() {
            self.say(Event::Step(2));
            let image = self.download_patiently()?;
            self.say(Event::Step(3));
            let disk = folder().join("linux");
            fs::create_dir_all(&disk).map_err(|e| e.to_string())?;
            self.say(Event::Line("Unpacking Linux".into()));
            let (good, text) = output(wsl(&[
                "--import",
                DISTRO,
                &disk.to_string_lossy(),
                &image.to_string_lossy(),
                "--version",
                "2",
            ]));
            if !good {
                self.say(Event::Line(text.clone()));
                // Right after turning Linux on this often only means a restart is due.
                let tried = folder().join("restarted");
                if no_virtual_machine(&text) && !tried.exists() {
                    let _ = fs::write(tried, "");
                    open_after_restart();
                    return Ok(false);
                }
                return Err(explain_import(&text));
            }
            let _ = fs::remove_file(image);
        }
        let _ = fs::remove_file(folder().join("restarted"));
        self.say(Event::Step(3));
        self.settle_linux()?;
        self.put_files()?;
        let missing = missing(true)?;
        if !missing.is_empty() {
            self.say(Event::Line(format!("Missing: {}", missing.join(", "))));
            self.run("exec bash /opt/jadro-host/host-setup.sh prepare 2>&1")?;
        }
        Ok(true)
    }

    fn connect(&self, state: &mut State) -> Result<(), String> {
        let invite = state.invite.clone().ok_or("Paste the invite first")?;
        self.say(Event::Step(PREPARED));
        self.limit_memory(state.memory_gb)?;
        let mut data = serde_json::to_value(&invite).map_err(|e| e.to_string())?;
        // What Linux needs for itself stays free.
        data["games_mb"] = (state.memory_gb * 1024)
            .saturating_sub(1024)
            .max(1024)
            .into();
        self.put("/root/jadro-invite.json", data.to_string().as_bytes())?;
        self.run("exec bash /opt/jadro-host/host-setup.sh 2>&1")?;
        state.invite = None;
        state.done = true;
        state.name = invite.name;
        state.release = release();
        state.save()
    }

    fn mend_parts(&self, state: &mut State) -> Result<bool, String> {
        self.say(Event::Step(1));
        if !self.turn_on_wsl()? {
            open_after_restart();
            return Ok(false);
        }
        if !installed() {
            state.done = false;
            state.save()?;
            return Err(
                "Jadro's Linux is gone from this PC. Ask for a new invite to set it up again"
                    .into(),
            );
        }
        self.say(Event::Step(3));
        self.settle_linux()?;
        let old = state.release != release();
        if old {
            self.put_files()?;
        }
        let missing = missing(false)?;
        if missing.iter().any(|part| part == "invite") {
            return Err(
                "This PC isn't part of the Jadro server any more. Ask for a new invite".into(),
            );
        }
        if old || !missing.is_empty() {
            let why = if missing.is_empty() {
                "A newer version of the app".into()
            } else {
                format!("Missing: {}", missing.join(", "))
            };
            self.say(Event::Line(why));
            self.put_files()?;
            self.run("exec bash /opt/jadro-host/host-setup.sh repair 2>&1")?;
            state.release = release();
            state.save()?;
        }
        Ok(true)
    }

    /// Windows' files stay out of reach of the maps.
    fn settle_linux(&self) -> Result<(), String> {
        const CONF: &str = "[boot]\nsystemd=true\n[automount]\nenabled=false\n[interop]\nenabled=false\nappendWindowsPath=false\n";
        if answer(inside("cat /etc/wsl.conf 2>/dev/null || true"))? != CONF.trim() {
            self.put("/etc/wsl.conf", CONF.as_bytes())?;
            output(wsl(&["--terminate", DISTRO]));
        }
        Ok(())
    }

    fn check_windows(&self) -> Result<(), String> {
        let (good, text) = powershell(
            "$o=Get-CimInstance Win32_OperatingSystem; $c=Get-CimInstance Win32_ComputerSystem; $p=Get-CimInstance Win32_Processor|Select-Object -First 1; \"$($o.BuildNumber) $($o.OSArchitecture -replace '\\D') $($c.HypervisorPresent) $($p.VirtualizationFirmwareEnabled) $([math]::Floor((Get-PSDrive ($env:LOCALAPPDATA[0])).Free/1GB))\"",
        );
        self.say(Event::Line(format!("Windows: {text}")));
        if !good {
            return Err("Couldn't look at this Windows".into());
        }
        let (_, vpn) =
            powershell("(Get-NetAdapter -Name Tailscale -ErrorAction SilentlyContinue).Status");
        if vpn == "Up" {
            self.say(Event::Line(
                "Tailscale is also on in Windows. If this PC can't connect, disconnect it there"
                    .into(),
            ));
        }
        check(&text, installed())
    }

    /// False when Windows has to restart first.
    fn turn_on_wsl(&self) -> Result<bool, String> {
        let works = || output(wsl(&["--status"])).0 && output(wsl(&["--version"])).0;
        if works() {
            return Ok(true);
        }
        self.say(Event::Line(
            "Windows asks for permission to turn on Linux".into(),
        ));
        let (good, text) = powershell(
            "try { $p = Start-Process cmd.exe -ArgumentList '/c wsl.exe --install --no-distribution & wsl.exe --update' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode } catch { Write-Output 'declined'; exit 223 }",
        );
        if text.contains("declined") {
            return Err(
                "Windows needs your permission for this step. Try again and choose Yes".into(),
            );
        }
        self.say(Event::Line(text));
        if works() {
            return Ok(true);
        }
        if !good {
            // Restarting often finishes it; the check runs again afterwards.
            self.say(Event::Line("Windows wants to restart to finish".into()));
        }
        Ok(false)
    }

    fn download_patiently(&self) -> Result<PathBuf, String> {
        let mut result = self.download();
        for _ in 0..2 {
            let Err(problem) = &result else { break };
            self.say(Event::Line(format!("{problem}. Trying again")));
            std::thread::sleep(std::time::Duration::from_secs(PAUSE));
            result = self.download();
        }
        result
    }

    fn download(&self) -> Result<PathBuf, String> {
        let problem = |e: ureq::Error| format!("Couldn't download Linux ({e}). Is this PC online?");
        let list = ureq::get(&format!("{}/SHA256SUMS", images()))
            .call()
            .map_err(problem)?;
        let list = list.into_string().map_err(|e| e.to_string())?;
        let wanted = listed_sum(&list, IMAGE)
            .ok_or("Ubuntu's download has moved. Ask for a newer Jadro Host")?;
        let target = folder().join("linux.tar.gz");
        fs::create_dir_all(folder()).map_err(|e| e.to_string())?;
        if target.exists() && sum_of(&target).is_ok_and(|sum| sum == wanted) {
            return Ok(target);
        }
        let answer = ureq::get(&format!("{}/{IMAGE}", images()))
            .call()
            .map_err(problem)?;
        let total: u64 = answer
            .header("content-length")
            .and_then(|l| l.parse().ok())
            .unwrap_or(0);
        let mut from = answer.into_reader();
        let mut file = fs::File::create(&target).map_err(|e| e.to_string())?;
        let (mut hash, mut done, mut told) = (Sha256::new(), 0_u64, 0_u64);
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let count = from
                .read(&mut buffer)
                .map_err(|e| format!("The download stopped: {e}"))?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
            file.write_all(&buffer[..count])
                .map_err(|e| format!("Couldn't save the download: {e}"))?;
            done += count as u64;
            if total > 0 && done - told > total / 200 {
                told = done;
                self.say(Event::Part(done as f32 / total as f32));
            }
        }
        if hex(&hash.finalize()) != wanted {
            let _ = fs::remove_file(&target);
            return Err("The download was damaged. Try again".into());
        }
        Ok(target)
    }

    /// WSL gives Linux half of the PC's memory unless told otherwise.
    fn limit_memory(&self, gb: u64) -> Result<(), String> {
        let Some(home) = std::env::var_os("USERPROFILE") else {
            return Ok(());
        };
        let path = Path::new(&home).join(".wslconfig");
        let before = fs::read_to_string(&path).unwrap_or_default();
        let after = set_line(&before, "wsl2", "memory", &format!("{gb}GB"));
        if after.replace('\r', "").trim() != before.replace('\r', "").trim() {
            if !before.is_empty() {
                let _ = fs::write(path.with_extension("wslconfig-before-jadro"), &before);
            }
            fs::write(&path, after).map_err(|e| format!("Couldn't set the memory: {e}"))?;
            // Takes effect once every Linux on this PC has stopped.
            output(wsl(&["--shutdown"]));
        }
        Ok(())
    }

    /// Hands a file to Linux over a pipe: it can't see Windows' drives.
    fn put(&self, path: &str, data: &[u8]) -> Result<(), String> {
        let script = format!("umask 077; mkdir -p \"$(dirname {path})\" && cat > {path}");
        let mut child = inside(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Linux didn't start: {e}"))?;
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut pipe| pipe.write_all(data).is_ok());
        let done = child.wait_with_output().map_err(|e| e.to_string())?;
        if sent && done.status.success() {
            return Ok(());
        }
        let why = String::from_utf8_lossy(&done.stderr).replace('\0', "");
        Err(format!("Linux didn't start: {}", why.trim()))
    }

    fn put_files(&self) -> Result<(), String> {
        for (name, data) in FILES {
            self.put(&format!("/opt/jadro-host/{name}"), data)?;
        }
        Ok(())
    }

    fn run(&self, script: &str) -> Result<(), String> {
        let mut child = inside(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Linux didn't start: {e}"))?;
        let mut last = String::new();
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let line = line.replace('\0', "").trim_end().to_owned();
                if let Some(step) = step_of(&line) {
                    self.say(Event::Step(step));
                }
                if !line.trim().is_empty() {
                    last.clone_from(&line);
                    self.say(Event::Line(line));
                }
            }
        }
        match child.wait() {
            Ok(status) if status.success() => Ok(()),
            _ if last.is_empty() => Err("The setup in Linux stopped without a word".into()),
            _ => Err(last),
        }
    }
}

/// The parts Linux lacks, as host-check.sh names them.
fn missing(prepared: bool) -> Result<Vec<String>, String> {
    let kind = if prepared { " prepared" } else { "" };
    let text = answer(inside(&format!(
        "exec bash /opt/jadro-host/host-check.sh{kind}"
    )))
    .map_err(|e| format!("Linux didn't start: {e}"))?;
    Ok(text.lines().map(|l| l.trim().to_owned()).collect())
}

/// Reads what `check_windows` asked for: build, bits, hypervisor, virtualisation, free GB.
/// Without room only what is there already can run.
pub fn check(text: &str, installed: bool) -> Result<(), String> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [build, bits, hypervisor, virtualisation, free] = parts[..] else {
        return Err("Couldn't look at this Windows".into());
    };
    if build.parse::<u32>().unwrap_or(0) < OLDEST_WINDOWS {
        return Err(
            "This Windows is too old. Install the updates in Settings, then try again".into(),
        );
    }
    if bits != "64" {
        return Err("ARK maps need a 64-bit PC".into());
    }
    // With a hypervisor already running, Windows says no to the second question.
    if hypervisor != "True" && virtualisation != "True" {
        return Err("Virtualisation is off. Turn it on in the PC's BIOS (often called SVM or Intel VT-x), then try again".into());
    }
    if !installed && free.parse::<u64>().unwrap_or(0) < 60 {
        return Err(format!(
            "ARK needs about 60 GB, and this drive has {free} GB free"
        ));
    }
    Ok(())
}

fn no_virtual_machine(text: &str) -> bool {
    ["0x80370102", "0x80370114", "HCS_E_"]
        .iter()
        .any(|code| text.contains(code))
}

fn explain_import(text: &str) -> String {
    if no_virtual_machine(text) {
        "Virtualisation is off. Turn it on in the PC's BIOS (often called SVM or Intel VT-x), then try again".into()
    } else {
        format!("Linux couldn't be installed: {text}")
    }
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn sum_of(path: &Path) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(hex(&hash.finalize()))
}

fn this_program() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn open_after_restart() {
    let mut command = quiet("reg.exe");
    command.args([
        "add",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce",
        "/v",
        "JadroHost",
        "/t",
        "REG_SZ",
        "/f",
        "/d",
        &format!("\"{}\"", this_program()),
    ]);
    output(command);
}

pub fn restart_windows() {
    let mut command = quiet("shutdown.exe");
    command.args(["/r", "/t", "0"]);
    output(command);
}

const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub fn starts_with_windows() -> bool {
    let mut command = quiet("reg.exe");
    command.args(["query", RUN, "/v", "JadroHost"]);
    output(command).0
}

pub fn start_with_windows(on: bool) {
    let mut command = quiet("reg.exe");
    if on {
        let program = format!("\"{}\" --background", this_program());
        command.args([
            "add",
            RUN,
            "/v",
            "JadroHost",
            "/t",
            "REG_SZ",
            "/f",
            "/d",
            &program,
        ]);
    } else {
        command.args(["delete", RUN, "/v", "JadroHost", "/f"]);
    }
    output(command);
}

/// There while the friend has paused hosting, so a part of the app without a window stops too.
fn pause_mark() -> PathBuf {
    folder().join("paused")
}

pub fn paused() -> bool {
    pause_mark().exists()
}

pub fn unpause() {
    let _ = fs::remove_file(pause_mark());
}

/// Linux runs as long as this process does.
pub fn host() -> Result<Child, String> {
    let mut command = inside("systemctl start jadro-agent.service; exec sleep infinity");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map_err(|e| format!("Linux didn't start: {e}"))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub struct Status {
    pub agent: bool,
    pub maps: u32,
}

pub fn status() -> Option<Status> {
    let text = answer(inside("exec bash /opt/jadro-host/host-status.sh")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Saves every map, then shuts Linux down.
pub fn pause() -> Result<(), String> {
    let _ = fs::write(pause_mark(), "");
    let (good, text) = output(inside("exec bash /opt/jadro-host/host-stop.sh"));
    output(wsl(&["--terminate", DISTRO]));
    if good {
        Ok(())
    } else {
        Err(format!("The maps may not have been saved: {text}"))
    }
}

/// Deletes the app's Linux with everything in it, the worlds too.
pub fn remove() -> Result<(), String> {
    start_with_windows(false);
    let (good, text) = output(wsl(&["--unregister", DISTRO]));
    if !good && installed() {
        return Err(text);
    }
    let _ = fs::remove_dir_all(folder());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_pc() {
        assert_eq!(
            check("22631 64 True  120", false),
            Err("Couldn't look at this Windows".into())
        );
        assert!(check("22631 64 True False 120", false).is_ok());
        assert!(check("22631 64 False True 120", false).is_ok());
        assert!(
            check("22631 64 False False 120", false)
                .unwrap_err()
                .contains("BIOS")
        );
        assert!(
            check("17763 64 True True 120", false)
                .unwrap_err()
                .contains("too old")
        );
        assert!(
            check("22631 64 True True 20", false)
                .unwrap_err()
                .contains("20 GB free")
        );
    }

    #[test]
    fn keeps_other_wsl_settings() {
        let text = "[wsl2]\r\nprocessors=4\r\nMemory = 4GB\r\n\r\n[experimental]\r\nmemory=x\r\n";
        assert_eq!(
            set_line(text, "wsl2", "memory", "16GB"),
            "[wsl2]\r\nprocessors=4\r\nmemory=16GB\r\n\r\n[experimental]\r\nmemory=x\r\n"
        );
        assert_eq!(
            set_line("", "wsl2", "memory", "8GB"),
            "[wsl2]\r\nmemory=8GB\r\n"
        );
        assert_eq!(
            set_line("[a]\nb=1", "wsl2", "memory", "8GB"),
            "[a]\r\nb=1\r\n[wsl2]\r\nmemory=8GB\r\n"
        );
    }

    #[test]
    fn follows_the_setup() {
        assert_eq!(step_of("== Joining the private network"), Some(5));
        assert_eq!(step_of("== Docker (rootless)"), Some(4));
        assert_eq!(step_of("== Ready"), None);
        assert_eq!(step_of("Rootless Docker 29"), None);
        // Every heading the scripts print is known, so the window never stands still.
        for script in [FILES[2].1, FILES[5].1] {
            for line in String::from_utf8_lossy(script).lines() {
                if let Some(name) = line.trim().strip_prefix("echo \"== ") {
                    let line = format!("== {}", name.trim_end_matches('"'));
                    assert!(
                        step_of(&line).is_some() || ["== Ready", "== Prepared"].contains(&&*line),
                        "{line}"
                    );
                }
            }
        }
    }

    #[test]
    fn finds_a_checksum() {
        let sum = "a".repeat(64);
        let list = format!("{} *other\n{sum} *{IMAGE}\n", "b".repeat(64));
        assert_eq!(listed_sum(&list, IMAGE), Some(sum.as_str()));
        assert_eq!(listed_sum(&list, "none"), None);
    }

    #[test]
    fn scripts_have_linux_line_ends() {
        for (name, data) in FILES.iter().filter(|(n, _)| !n.ends_with("agent")) {
            assert!(!data.contains(&b'\r'), "{name}");
        }
    }

    /// Plays Windows with small scripts for its commands: from a PC with nothing on it to one that
    /// hosts, then one that lost parts again.
    #[cfg(unix)]
    #[test]
    fn gets_whatever_is_missing() {
        use std::{io::Write as _, net::TcpListener, os::unix::fs::PermissionsExt, sync::mpsc};
        let root = std::env::temp_dir().join(format!("jadro-host-{}", std::process::id()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = |name: &str, text: &str| {
            let path = bin.join(name);
            fs::write(&path, format!("#!/bin/bash\nR={}\n{text}", root.display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(
            "powershell.exe",
            r#"case "$*" in *NetAdapter*) echo Up;; *RunAs*) echo asked >> $R/log; [ -e $R/needs-restart ] || touch $R/wsl;; *) echo "22631 64 True False $(cat $R/free)";; esac"#,
        );
        script("reg.exe", r#"echo "reg $*" >> $R/log"#);
        script(
            "wsl.exe",
            r#"echo "wsl: a warning about a proxy" >&2
[ -e $R/wsl ] || exit 1
case "$1" in
--status|--version) exit 0;;
--list) cat $R/distros 2>/dev/null; exit 0;;
--import) echo import >> $R/log; [ "$(cat "$4")" = "a small linux" ] || exit 1; echo JadroHost >> $R/distros; exit 0;;
--terminate|--shutdown) echo "$1" >> $R/log; exit 0;;
esac
s="${@: -1}"
case "$s" in
"cat /etc/wsl.conf"*) cat $R/wsl.conf 2>/dev/null; exit 0;;
*"cat > /etc/wsl.conf") cat > $R/wsl.conf;;
*"cat > /root/jadro-invite.json") cat > $R/invite;;
*"cat > "*) cat > /dev/null;;
*host-check.sh*) cat $R/missing;;
*host-setup.sh*) a=${s#*setup.sh}; echo setup ${a%2>&1} >> $R/log; echo "== Docker (rootless)"; : > $R/missing;;
esac"#,
        );
        let good = "a small linux";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut images = 0;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let body = if line.contains("SHA256SUMS") {
                    format!("{} *{IMAGE}\n", hex(&Sha256::digest(good)))
                } else {
                    images += 1;
                    if images == 1 {
                        "damaged".into()
                    } else {
                        good.to_owned()
                    }
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        // No other test reads these.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("LOCALAPPDATA", &root);
            std::env::set_var("USERPROFILE", &root);
            std::env::set_var("JADRO_TEST_IMAGES", format!("http://127.0.0.1:{port}"));
        }
        let put = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
        let log = || {
            let text = fs::read_to_string(root.join("log")).unwrap_or_default();
            let _ = fs::remove_file(root.join("log"));
            text.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        let last = |work: &dyn Fn(Engine)| {
            let (tell, hear) = mpsc::channel();
            work(Engine { tell });
            hear.iter()
                .filter(|e| !matches!(e, Event::Line(_) | Event::Part(_)))
                .last()
                .unwrap()
        };
        put("missing", "Tailscale\nmap runner\n");

        // Too little room is said before anything is downloaded.
        put("free", "20");
        assert!(matches!(last(&|e| e.prepare()), Event::Failed(t) if t.contains("20 GB free")));
        assert!(log().is_empty());
        // Windows wants a restart; the app opens again after it.
        put("free", "200");
        put("needs-restart", "");
        assert_eq!(last(&|e| e.prepare()), Event::Restart);
        assert!(log().iter().any(|l| l.contains("RunOnce")));
        fs::remove_file(root.join("needs-restart")).unwrap();
        // All of it, although the first download arrives damaged.
        assert_eq!(last(&|e| e.prepare()), Event::Prepared);
        assert_eq!(log(), ["asked", "import", "--terminate", "setup prepare"]);
        // Nothing is missing now, so nothing is done; ARK may have filled the drive meanwhile.
        put("free", "5");
        assert_eq!(last(&|e| e.prepare()), Event::Prepared);
        assert!(log().is_empty());
        // The invite.
        let state = State {
            invite: Some(crate::invite::sample()),
            memory_gb: 16,
            ..State::default()
        };
        assert_eq!(last(&|e| e.join(state.clone())), Event::Ready);
        assert_eq!(log(), ["--shutdown", "setup"]);
        let state = State::load();
        assert!(state.done && state.invite.is_none() && state.name == "Ola PC");
        let sent = fs::read_to_string(root.join("invite")).unwrap();
        assert!(sent.contains("\"games_mb\":15360"));
        // A start with everything there leaves running maps alone.
        assert_eq!(last(&|e| e.mend(State::load())), Event::Ready);
        assert!(log().is_empty());
        // A part broke, then a newer app.
        put("missing", "map runner\n");
        assert_eq!(last(&|e| e.mend(State::load())), Event::Ready);
        assert_eq!(log(), ["setup repair"]);
        let mut older = State::load();
        older.release = "older".into();
        assert_eq!(last(&|e| e.mend(older.clone())), Event::Ready);
        assert_eq!(log(), ["setup repair"]);
        // What only a new invite can mend.
        put("missing", "invite\n");
        assert!(
            matches!(last(&|e| e.mend(State::load())), Event::Failed(t) if t.contains("new invite"))
        );
        assert!(log().is_empty());
        put("distros", "");
        assert!(matches!(last(&|e| e.mend(State::load())), Event::Failed(t) if t.contains("gone")));
        assert!(!State::load().done);
        fs::remove_dir_all(&root).unwrap();
    }
}
