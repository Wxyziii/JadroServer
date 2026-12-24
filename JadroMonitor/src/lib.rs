mod hardware;
mod nvidia;
mod service_monitor;
mod smart;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use jadro_protocol::wire::{CpuCore, Disk, Interface, Report};
use sysinfo::{Disks, Networks, System};

pub struct Sampler {
    system: System,
    disks: Disks,
    networks: Networks,
    units: Vec<String>,
    frequency_refreshed_at: Option<Instant>,
    frequencies: Vec<Option<u64>>,
    nvidia: nvidia::Sampler,
}

/// The services this machine's administrator chose to watch; none if the list is wrong.
pub fn monitored_units() -> Vec<String> {
    service_monitor::configure().unwrap_or_default()
}

impl Sampler {
    pub fn configure() -> Result<Self> {
        let units = service_monitor::configure()?;
        let mut system = System::new();
        system.refresh_cpu_all();
        system.refresh_memory();
        Ok(Self {
            system,
            disks: Disks::new(),
            networks: Networks::new(),
            units,
            frequency_refreshed_at: None,
            frequencies: Vec::new(),
            nvidia: nvidia::Sampler::default(),
        })
    }

    pub fn cpu_model(&self) -> String {
        self.system
            .cpus()
            .first()
            .map(|cpu| cpu.brand().to_owned())
            .unwrap_or_default()
    }

    pub fn logical_cores(&self) -> usize {
        self.system.cpus().len()
    }

    pub fn memory_bytes(&self) -> u64 {
        self.system.total_memory()
    }

    pub fn system_summary(&self) -> String {
        serde_json::json!({
            "platform": std::env::consts::OS,
            "logical_cores": self.logical_cores(),
            "memory_total_bytes": self.memory_bytes(),
            "memory_used_bytes": self.system.used_memory(),
            "uptime_seconds": System::uptime()
        })
        .to_string()
    }

    pub async fn report(&mut self) -> Report {
        self.system.refresh_cpu_usage();
        if self
            .frequency_refreshed_at
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(15))
        {
            #[cfg(target_os = "windows")]
            self.system.refresh_cpu_frequency();
            self.frequencies = self
                .system
                .cpus()
                .iter()
                .take(256)
                .map(measured_frequency)
                .collect();
            self.frequency_refreshed_at = Some(Instant::now());
        }
        let sampled_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|value| value.as_secs());
        self.system.refresh_memory();
        self.disks.refresh(true);
        self.networks.refresh(true);

        let mut hardware = hardware::report();
        self.nvidia.populate(&mut hardware.gpus).await;
        let total_bytes = self.system.total_memory();
        hardware.memory = (total_bytes > 0).then_some(jadro_protocol::wire::MemoryMetrics {
            total_bytes,
            swap: cfg!(target_os = "linux").then_some(jadro_protocol::wire::SwapMetrics {
                total_bytes: self.system.total_swap(),
                used_bytes: self.system.used_swap(),
            }),
        });

        Report {
            hardware: Some(hardware),
            container_inventory: None,
            docker_pause_resume: false,
            docker_templates: Vec::new(),
            units: service_monitor::sample(&self.units).await,
            smart_disks: smart::sample(),
            cpu_percent: f64::from(self.system.global_cpu_usage()),
            memory_used_bytes: self.system.used_memory(),
            uptime_seconds: sysinfo::IS_SUPPORTED_SYSTEM.then(System::uptime),
            sampled_at,
            cpu_cores: self
                .system
                .cpus()
                .iter()
                .take(256)
                .enumerate()
                .map(|(index, cpu)| CpuCore {
                    index: index as u32,
                    utilization_percent: f64::from(cpu.cpu_usage()),
                    frequency_mhz: self.frequencies.get(index).copied().flatten(),
                })
                .collect(),
            disks: self
                .disks
                .iter()
                .filter_map(|disk| {
                    let mount = disk.mount_point().to_string_lossy();
                    (mount.len() <= 512).then(|| Disk {
                        mount: mount.into_owned(),
                        total_bytes: disk.total_space(),
                        available_bytes: disk.available_space(),
                    })
                })
                .take(128)
                .collect(),
            interfaces: self
                .networks
                .iter()
                .filter(|(name, _)| name.len() <= 256)
                .take(128)
                .map(|(name, net)| Interface {
                    name: name.clone(),
                    received_bytes: net.total_received(),
                    transmitted_bytes: net.total_transmitted(),
                })
                .collect(),
        }
    }
}

#[cfg(target_os = "linux")]
fn measured_frequency(cpu: &sysinfo::Cpu) -> Option<u64> {
    let id: u32 = cpu.name().strip_prefix("cpu")?.parse().ok()?;
    let raw = std::fs::read_to_string(format!(
        "/sys/devices/system/cpu/cpu{id}/cpufreq/scaling_cur_freq"
    ))
    .ok()?;
    let mhz = raw.trim().parse::<u64>().ok()? / 1000;
    (mhz > 0).then_some(mhz)
}

#[cfg(target_os = "windows")]
fn measured_frequency(cpu: &sysinfo::Cpu) -> Option<u64> {
    let mhz = cpu.frequency();
    (mhz > 0).then_some(mhz)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn measured_frequency(_cpu: &sysinfo::Cpu) -> Option<u64> {
    None
}
