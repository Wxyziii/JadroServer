use anyhow::{Result, ensure};
use jadro_protocol::wire::UnitStatus;
use std::time::Duration;

pub fn configure() -> Result<Vec<String>> {
    let Ok(value) = std::env::var("JADRO_MONITORED_UNITS") else {
        return Ok(Vec::new());
    };
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let mut units: Vec<_> = value.split(',').map(str::trim).map(str::to_owned).collect();
    ensure!(
        cfg!(target_os = "linux"),
        "systemd service monitoring requires Linux"
    );
    ensure!(
        units.len() <= 16 && units.iter().all(|unit| jadro_common::valid_unit(unit)),
        "invalid monitored service list"
    );
    units.sort_unstable();
    units.dedup();
    Ok(units)
}

pub async fn sample(units: &[String]) -> Vec<UnitStatus> {
    if units.is_empty() {
        return Vec::new();
    }
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new("/usr/bin/systemctl")
            .args([
                "--system",
                "show",
                "--property=Id",
                "--property=ActiveState",
                "--",
            ])
            .args(units)
            .kill_on_drop(true)
            .output(),
    )
    .await;
    match result {
        Ok(Ok(output)) if output.stdout.len() <= 16384 => {
            parse(&String::from_utf8_lossy(&output.stdout), units)
        }
        _ => Vec::new(),
    }
}

fn parse(output: &str, units: &[String]) -> Vec<UnitStatus> {
    output
        .split("\n\n")
        .filter_map(|block| {
            let name = block.lines().find_map(|line| line.strip_prefix("Id="))?;
            let active_state = block
                .lines()
                .find_map(|line| line.strip_prefix("ActiveState="))?;
            if !units.iter().any(|unit| unit == name)
                || !jadro_common::valid_unit_state(active_state)
            {
                return None;
            }
            Some(UnitStatus {
                name: name.to_owned(),
                active_state: active_state.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_configured_unit_states() {
        let sample = parse(
            "Id=example.service\nActiveState=failed\n\nId=other.service\nActiveState=active\n",
            &["example.service".into()],
        );
        assert_eq!(sample.len(), 1);
        assert_eq!(sample[0].active_state, "failed");
    }
}
