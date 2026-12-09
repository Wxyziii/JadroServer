use jadro_protocol::wire::Gpu;
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{process::Command, time::timeout};

#[derive(Default)]
pub(super) struct Sampler {
    refreshed: Option<Instant>,
    sampled_at: Option<u64>,
    values: Vec<Reading>,
}

struct Reading {
    slot: String,
    gpu: Option<u32>,
    encoder: Option<u32>,
    decoder: Option<u32>,
    used: Option<u64>,
    total: Option<u64>,
}

impl Sampler {
    pub(super) async fn populate(&mut self, gpus: &mut [Gpu]) {
        if !cfg!(target_os = "linux") || !gpus.iter().any(|gpu| gpu.vendor == "0x10de") {
            return;
        }
        if self
            .refreshed
            .is_none_or(|time| time.elapsed() >= Duration::from_secs(15))
        {
            self.refreshed = Some(Instant::now());
            self.values = read().await;
            self.sampled_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|time| time.as_secs());
        }
        for gpu in gpus.iter_mut().filter(|gpu| gpu.vendor == "0x10de") {
            let path = Path::new("/sys/class/drm").join(&gpu.card).join("device");
            let Ok(device) = std::fs::canonicalize(path) else {
                continue;
            };
            let Some(slot) = device
                .file_name()
                .and_then(|v| v.to_str())
                .and_then(normalize_slot)
            else {
                continue;
            };
            let Some(row) = self.values.iter().find(|reading| reading.slot == slot) else {
                continue;
            };
            gpu.utilization_percent = row.gpu.or(gpu.utilization_percent);
            gpu.encoder_percent = row.encoder;
            gpu.decoder_percent = row.decoder;
            gpu.vram_used_bytes = row.used;
            gpu.vram_total_bytes = row.total;
            gpu.driver_sampled_at = self.sampled_at;
        }
    }
}

async fn read() -> Vec<Reading> {
    let output = timeout(Duration::from_secs(2), Command::new("/usr/bin/nvidia-smi")
        .args(["--query-gpu=pci.bus_id,utilization.gpu,utilization.encoder,utilization.decoder,memory.used,memory.total",
            "--format=csv,noheader,nounits"])
        .kill_on_drop(true).output()).await;
    match output {
        Ok(Ok(output)) if output.status.success() && output.stdout.len() <= 8192 => {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(parse)
                .take(16)
                .collect()
        }
        _ => Vec::new(),
    }
}

fn normalize_slot(slot: &str) -> Option<String> {
    let (domain, address) = slot.split_once(':')?;
    let domain = u32::from_str_radix(domain, 16).ok()?;
    Some(format!("{domain:04x}:{}", address.to_ascii_lowercase()))
}

fn percent(value: &str) -> Option<u32> {
    value.parse().ok().filter(|value| *value <= 100)
}

fn bytes(value: &str) -> Option<u64> {
    value.parse::<u64>().ok()?.checked_mul(1024 * 1024)
}

fn parse(line: &str) -> Option<Reading> {
    let mut fields = line.split(',').map(str::trim);
    let slot = normalize_slot(fields.next()?)?;
    let gpu = percent(fields.next()?);
    let encoder = percent(fields.next()?);
    let decoder = percent(fields.next()?);
    let used = bytes(fields.next()?);
    let total = bytes(fields.next()?);
    if fields.next().is_some() || matches!((used, total), (Some(used), Some(total)) if used > total)
    {
        return None;
    }
    Some(Reading {
        slot,
        gpu,
        encoder,
        decoder,
        used,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_driver_metrics_without_turning_unsupported_values_into_zero() {
        let sample = parse("00000000:01:00.0, 24, 18, [N/A], 512, 8192").unwrap();
        assert_eq!(sample.slot, "0000:01:00.0");
        assert_eq!(sample.gpu, Some(24));
        assert_eq!(sample.encoder, Some(18));
        assert_eq!(sample.decoder, None);
        assert_eq!(sample.used, Some(512 * 1024 * 1024));
        assert!(parse("00000000:01:00.0, 24, 18, 12, 8193, 8192").is_none());
    }
}
