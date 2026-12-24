//! `jadro-helper SOCKET CONFIG USER`: does the few things Jadro needs root for. See the library.

#[cfg(target_os = "linux")]
mod serve;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    if let Err(error) = serve::run() {
        eprintln!("jadro-helper: {error}");
        return std::process::ExitCode::FAILURE;
    }
    #[cfg(not(target_os = "linux"))]
    eprintln!("jadro-helper needs Linux");
    std::process::ExitCode::SUCCESS
}
