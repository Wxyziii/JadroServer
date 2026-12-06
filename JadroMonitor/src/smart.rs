use jadro_protocol::wire::SmartDisk;
use serde::Deserialize;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
struct Snapshot {
    observed_at: u64,
    disks: Vec<Disk>,
}

#[derive(Deserialize)]
struct Disk {
    label: String,
    passed: bool,
    temperature_celsius: Option<i32>,
    power_on_hours: Option<u64>,
    media_errors: Option<u64>,
}

pub fn sample() -> Vec<SmartDisk> {
    sample_at(std::path::Path::new("/run/jadro-smart/snapshot.json")).unwrap_or_default()
}

fn sample_at(path: &std::path::Path) -> Option<Vec<SmartDisk>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if !(now.saturating_sub(1800)..=now).contains(&snapshot.observed_at) {
        return None;
    }
    Some(
        snapshot
            .disks
            .into_iter()
            .take(8)
            .map(|disk| SmartDisk {
                label: disk.label,
                passed: disk.passed,
                observed_at: snapshot.observed_at,
                temperature_celsius: disk.temperature_celsius,
                power_on_hours: disk.power_on_hours,
                media_errors: disk.media_errors,
            })
            .collect(),
    )
}
