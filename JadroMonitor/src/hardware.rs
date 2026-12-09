use jadro_protocol::wire::{DiskIo, Gpu, HardwareReport, Temperature};
use std::{fs, path::Path};

pub fn report() -> HardwareReport {
    if !cfg!(target_os = "linux") {
        return HardwareReport::default();
    }
    HardwareReport {
        gpus: gpus(Path::new("/sys/class/drm")),
        cpu_temperatures: cpu_temperatures(Path::new("/sys/class/hwmon")),
        disk_io: disk_io(Path::new("/proc/diskstats")),
        memory: None,
    }
}

fn read(path: impl AsRef<Path>) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

fn entries(path: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
}

fn temperatures(path: &Path) -> impl Iterator<Item = Temperature> {
    entries(path).filter_map(move |entry| {
        let file = entry.file_name().into_string().ok()?;
        let prefix = file.strip_suffix("_input")?;
        if !prefix.strip_prefix("temp").is_some_and(|index| {
            !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            return None;
        }
        let milli_celsius: i32 = read(entry.path())?.parse().ok()?;
        if !(-100_000..=250_000).contains(&milli_celsius) {
            return None;
        }
        let label = read(path.join(format!("{prefix}_label"))).unwrap_or_else(|| prefix.to_owned());
        Some(Temperature {
            label,
            milli_celsius,
        })
    })
}

fn cpu_temperatures(root: &Path) -> Vec<Temperature> {
    entries(root)
        .filter_map(|entry| {
            let path = entry.path();
            let driver = read(path.join("name"))?;
            matches!(
                driver.as_str(),
                "coretemp" | "k10temp" | "zenpower" | "cpu_thermal"
            )
            .then_some(path)
        })
        .flat_map(|path| temperatures(&path).collect::<Vec<_>>())
        .take(64)
        .collect()
}

fn gpus(root: &Path) -> Vec<Gpu> {
    entries(root)
        .filter_map(|entry| {
            let card = entry.file_name().into_string().ok()?;
            if !card.strip_prefix("card").is_some_and(|index| {
                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
            }) {
                return None;
            }
            let device = entry.path().join("device");
            let vendor = read(device.join("vendor"))?;
            let device_id = read(device.join("device"))?;
            let utilization_percent = read(device.join("gpu_busy_percent"))
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|value| *value <= 100);
            let temperatures = entries(&device.join("hwmon"))
                .flat_map(|entry| temperatures(&entry.path()).collect::<Vec<_>>())
                .take(32)
                .collect();
            Some(Gpu {
                card,
                vendor,
                device: device_id,
                utilization_percent,
                temperatures,
                ..Default::default()
            })
        })
        .take(16)
        .collect()
}

fn disk_io(path: &Path) -> Vec<DiskIo> {
    read(path)
        .unwrap_or_default()
        .lines()
        .filter_map(disk_row)
        .take(128)
        .collect()
}

fn disk_row(row: &str) -> Option<DiskIo> {
    let columns: Vec<_> = row.split_ascii_whitespace().collect();
    Some(DiskIo {
        name: columns.get(2)?.to_string(),
        read_bytes: columns.get(5)?.parse::<u64>().ok()?.checked_mul(512)?,
        written_bytes: columns.get(9)?.parse::<u64>().ok()?.checked_mul(512)?,
        busy_millis: columns.get(12)?.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_linux_sectors_to_bytes() {
        let result = disk_row("8 0 sda 1 2 3 4 5 6 7 8 9 10 11").unwrap();
        assert_eq!(result.name, "sda");
        assert_eq!(result.read_bytes, 1536);
        assert_eq!(result.written_bytes, 3584);
        assert_eq!(result.busy_millis, 10);
        assert!(disk_row("8 0 short").is_none());
    }
}
