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
const IMAGE: &str = "ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz";
/// WSL 2 with systemd needs at least Windows 10 version 21H2.
const OLDEST_WINDOWS: u32 = 19044;

const FILES: [(&str, &[u8]); 11] = [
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
];

pub const STEPS: [&str; 7] = [
    "Checking Windows",
    "Turning on Linux in Windows",
    "Downloading Linux",
    "Preparing Linux",
    "Joining the private network",
    "Installing the map runner",
    "Connecting to Jadro",
];

/// What the window hears from a running setup.
#[derive(Debug, PartialEq)]
pub enum Event {
    Step(usize),
    /// Of the step under way, from 0 to 1.
    Part(f32),
    Line(String),
    Restart,
    Failed(String),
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
    /// The files in Linux are from this release.
    pub release: String,
}

pub fn release() -> String {
    String::from_utf8_lossy(FILES[1].1).trim().to_owned()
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
        "Joining the private network" => 4,
        n if n.starts_with("Docker") => 5,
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

    /// The whole setup; it goes on where an earlier one stopped.
    pub fn set_up(&self, mut state: State) {
        match self.steps(&mut state) {
            Ok(true) => self.say(Event::Ready),
            Ok(false) => self.say(Event::Restart),
            Err(problem) => self.say(Event::Failed(problem)),
        }
    }

    fn steps(&self, state: &mut State) -> Result<bool, String> {
        let invite = state.invite.clone().ok_or("Paste the invite first")?;
        state.save()?;
        self.say(Event::Step(0));
        self.check_windows()?;
        self.say(Event::Step(1));
        if !self.turn_on_wsl()? {
            open_after_restart();
            return Ok(false);
        }
        if !installed() {
            self.say(Event::Step(2));
            let image = self.download()?;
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
                return Err(explain_import(&text));
            }
            let _ = fs::remove_file(image);
        }
        self.say(Event::Step(3));
        self.limit_memory(state.memory_gb)?;
        // Windows' files stay out of reach of the maps.
        let conf = "[boot]\nsystemd=true\n[automount]\nenabled=false\n[interop]\nenabled=false\nappendWindowsPath=false\n";
        self.put("/etc/wsl.conf", conf.as_bytes())?;
        output(wsl(&["--terminate", DISTRO]));
        self.put_files()?;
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
        state.save()?;
        Ok(true)
    }

    fn check_windows(&self) -> Result<(), String> {
        let (good, text) = powershell(
            "$o=Get-CimInstance Win32_OperatingSystem; $c=Get-CimInstance Win32_ComputerSystem; $p=Get-CimInstance Win32_Processor|Select-Object -First 1; \"$($o.BuildNumber) $($o.OSArchitecture -replace '\\D') $($c.HypervisorPresent) $($p.VirtualizationFirmwareEnabled) $([math]::Floor((Get-PSDrive ($env:LOCALAPPDATA[0])).Free/1GB))\"",
        );
        self.say(Event::Line(format!("Windows: {text}")));
        if !good {
            return Err("Couldn't look at this Windows".into());
        }
        check(&text)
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
            "try { $p = Start-Process wsl.exe -ArgumentList '--install','--no-distribution' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode } catch { Write-Output 'declined'; exit 223 }",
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

    fn download(&self) -> Result<PathBuf, String> {
        let problem = |e: ureq::Error| format!("Couldn't download Linux ({e}). Is this PC online?");
        let list = ureq::get(&format!("{IMAGES}/SHA256SUMS"))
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
        let answer = ureq::get(&format!("{IMAGES}/{IMAGE}"))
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

    /// After an update of the app: new files for the same machine.
    pub fn update(&self, state: &mut State) -> Result<(), String> {
        self.put_files()?;
        self.run("set -e; r=$(cat /opt/jadro-host/release); install -D -m 755 /opt/jadro-host/jadro-agent /opt/jadro/releases/$r/jadro-agent; ln -sfn /opt/jadro/releases/$r /opt/jadro/current; systemctl restart jadro-agent; echo updated")?;
        state.release = release();
        state.save()
    }
}

/// Reads what `check_windows` asked for: build, bits, hypervisor, virtualisation, free GB.
pub fn check(text: &str) -> Result<(), String> {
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
    if free.parse::<u64>().unwrap_or(0) < 60 {
        return Err(format!(
            "ARK needs about 60 GB, and this drive has {free} GB free"
        ));
    }
    Ok(())
}

fn explain_import(text: &str) -> String {
    if text.contains("0x80370102") || text.contains("0x80370114") {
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
    let (good, text) = output(inside("exec bash /opt/jadro-host/host-status.sh"));
    good.then(|| serde_json::from_str(&text).ok()).flatten()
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
            check("22631 64 True  120"),
            Err("Couldn't look at this Windows".into())
        );
        assert!(check("22631 64 True False 120").is_ok());
        assert!(check("22631 64 False True 120").is_ok());
        assert!(
            check("22631 64 False False 120")
                .unwrap_err()
                .contains("BIOS")
        );
        assert!(
            check("17763 64 True True 120")
                .unwrap_err()
                .contains("too old")
        );
        assert!(
            check("22631 64 True True 20")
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
        assert_eq!(step_of("== Joining the private network"), Some(4));
        assert_eq!(step_of("== Docker (rootless)"), Some(5));
        assert_eq!(step_of("== Ready"), None);
        assert_eq!(step_of("Rootless Docker 29"), None);
        // Every heading the scripts print is known, so the window never stands still.
        for script in [FILES[2].1, FILES[5].1] {
            for line in String::from_utf8_lossy(script).lines() {
                if let Some(name) = line.trim().strip_prefix("echo \"== ") {
                    let line = format!("== {}", name.trim_end_matches('"'));
                    assert!(step_of(&line).is_some() || line == "== Ready", "{line}");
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
}
