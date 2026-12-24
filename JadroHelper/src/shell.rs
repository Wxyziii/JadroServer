//! `jadro-shell`: one terminal session. systemd starts it as the user `jadro-shell`, without any
//! rights, with the connection from the Agent as its standard input. See `jadro-shell@.service`.
//!
//! It sends what the terminal shows as plain bytes. What it gets is framed; see
//! [`jadro_helper::terminal`]. When the connection ends the shell is hung up, and systemd ends
//! everything that was started in it.

#[cfg(target_os = "linux")]
mod run {
    use jadro_helper::terminal::{Input, read};
    use rustix::{
        pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt},
        termios::{Winsize, tcsetwinsize},
    };
    use std::{
        fs::File,
        io::{self, Read, Write},
        net::Shutdown,
        os::{fd::AsFd, unix::net::UnixStream},
        process::{Command, ExitCode, Stdio},
    };

    fn size(terminal: &impl AsFd, rows: u16, cols: u16) {
        let size = Winsize {
            ws_row: rows.clamp(2, 500),
            ws_col: cols.clamp(10, 1000),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = tcsetwinsize(terminal, size);
    }

    pub fn run() -> io::Result<ExitCode> {
        let stream = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
        if rustix::process::geteuid().is_root() {
            return Err(io::Error::other("this never runs as root"));
        }
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let ours = openpt(flags)?;
        grantpt(&ours)?;
        unlockpt(&ours)?;
        size(&ours, 24, 80);
        // Without claiming it: this program leads a session of its own under systemd, and the terminal
        // has to belong to the shell's.
        let theirs = ioctl_tiocgptpeer(&ours, flags)?;
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        // `setsid --ctty` makes this the shell's own terminal, so Ctrl+C and sudo work.
        let mut shell = Command::new("/usr/bin/setsid")
            .args(["--ctty", "--wait", "/bin/bash", "--login"])
            .env_clear()
            .env("HOME", &home)
            .env("USER", std::env::var("USER").unwrap_or_default())
            .env("LOGNAME", std::env::var("USER").unwrap_or_default())
            .env("SHELL", "/bin/bash")
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("LANG", "C.UTF-8")
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .current_dir(&home)
            .stdin(Stdio::from(theirs.try_clone()?))
            .stdout(Stdio::from(theirs.try_clone()?))
            .stderr(Stdio::from(theirs))
            .spawn()?;
        let (mut shown, mut keys) = (File::from(ours.try_clone()?), File::from(ours));
        let mut to = stream.try_clone()?;
        std::thread::spawn(move || {
            let mut from = io::BufReader::new(stream);
            while let Ok(Some(input)) = read(&mut from) {
                match input {
                    Input::Keys(data) => {
                        if keys.write_all(&data).is_err() {
                            break;
                        }
                    }
                    Input::Size { rows, cols } => size(&keys, rows, cols),
                }
            }
            // Nobody is there anymore. systemd ends the rest of the session.
            std::process::exit(0);
        });
        // A program left in the background keeps the terminal open, but the session is the shell's.
        std::thread::spawn(move || {
            let mut data = vec![0; 16 * 1024];
            // Reading fails once nothing has the terminal open.
            while let Ok(count @ 1..) = shown.read(&mut data) {
                if to.write_all(&data[..count]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Both);
        });
        shell.wait()?;
        std::thread::sleep(std::time::Duration::from_millis(200));
        Ok(ExitCode::SUCCESS)
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    match run::run() {
        Ok(code) => return code,
        Err(error) => eprintln!("jadro-shell: {error}"),
    }
    #[cfg(not(target_os = "linux"))]
    eprintln!("jadro-shell needs Linux");
    std::process::ExitCode::FAILURE
}
