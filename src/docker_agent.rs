use anyhow::{Context, Result, ensure};
use jadro_server::{
    docker_contract::{Operation, valid_template},
    valid_token,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

const OUTPUT_LIMIT: usize = 8000;
const TOTAL_MEMORY_MB: u64 = 4096;
const TOTAL_MILLI_CPUS: u64 = 2000;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Template {
    image: String,
    memory_mb: u64,
    milli_cpus: u64,
    #[serde(default)]
    restart_unless_stopped: bool,
    #[serde(default)]
    persistent_data: bool,
}

pub struct Docker {
    socket: String,
    templates: BTreeMap<String, Template>,
}

impl Docker {
    pub async fn configure() -> Result<Option<Self>> {
        let Some(file) = std::env::var_os("JADRO_DOCKER_TEMPLATES") else {
            return Ok(None);
        };
        ensure!(
            cfg!(target_os = "linux"),
            "Docker workloads require a Linux Agent"
        );
        let root = PathBuf::from(file);
        let metadata = tokio::fs::metadata(&root).await?;
        ensure!(
            metadata.is_file() && metadata.len() <= 65536,
            "invalid Docker template file"
        );
        let templates: BTreeMap<String, Template> =
            serde_json::from_slice(&tokio::fs::read(root).await?)?;
        ensure!(
            !templates.is_empty() && templates.len() <= 32,
            "expected 1–32 Docker templates"
        );
        for (id, template) in &templates {
            ensure!(
                valid_template(id) && valid_image(&template.image),
                "invalid Docker template identity or image"
            );
            ensure!(
                (32..=TOTAL_MEMORY_MB).contains(&template.memory_mb)
                    && (100..=TOTAL_MILLI_CPUS).contains(&template.milli_cpus),
                "invalid Docker template resource limits"
            );
        }
        ensure!(
            templates
                .values()
                .map(|template| template.memory_mb)
                .sum::<u64>()
                <= TOTAL_MEMORY_MB,
            "Docker template memory exceeds 4096 MiB"
        );
        ensure!(
            templates
                .values()
                .map(|template| template.milli_cpus)
                .sum::<u64>()
                <= TOTAL_MILLI_CPUS,
            "Docker template CPU limits exceed two CPUs"
        );
        let socket = jadro_server::setting("JADRO_DOCKER_SOCKET")?;
        ensure!(
            valid_socket(&socket),
            "expected a local rootless Docker socket in /run/user/UID"
        );
        let docker = Self { socket, templates };
        let options = docker
            .command(
                &["info", "--format", "{{json .SecurityOptions}}"],
                Duration::from_secs(5),
            )
            .await?;
        let options: Vec<String> = serde_json::from_str(&options)?;
        ensure!(
            options.iter().any(|option| option == "name=rootless"),
            "Docker daemon must run rootless"
        );
        for field in ["MemoryLimit", "SwapLimit", "CPUCfsQuota", "PidsLimit"] {
            let format = format!("{{{{json .{field}}}}}");
            let available = docker
                .command(&["info", "--format", &format], Duration::from_secs(5))
                .await?;
            ensure!(
                available.trim() == "true",
                "Docker daemon cannot enforce required limits"
            );
        }
        Ok(Some(docker))
    }

    pub fn names(&self) -> Vec<String> {
        self.templates.keys().cloned().collect()
    }

    pub async fn execute(&self, operation: Operation, template_id: &str) -> Result<String> {
        let template = self
            .templates
            .get(template_id)
            .context("template is unavailable on this Agent")?;
        let name = format!("jadro-{template_id}");
        let fingerprint = jadro_server::digest(&serde_json::to_string(template)?);
        let filter = format!("name=^/{name}$");
        let existing = self
            .command(
                &[
                    "container",
                    "ls",
                    "--all",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.ID}} {{.Names}} {{.Label \"org.jadro.template\"}} {{.Label \"org.jadro.fingerprint\"}}",
                ],
                Duration::from_secs(5),
            )
            .await?;
        let id = if existing.trim().is_empty() {
            None
        } else {
            let row: Vec<_> = existing.split_whitespace().collect();
            ensure!(
                row.len() == 4
                    && row[1] == name
                    && row[2] == template_id
                    && row[3] == fingerprint
                    && row[0].len() == 12
                    && row[0].bytes().all(|byte| byte.is_ascii_hexdigit()),
                "existing container is not owned by this template"
            );
            Some(row[0])
        };
        if matches!(operation, Operation::Create) {
            if let Some(id) = id {
                return Ok(id.to_owned());
            }
            let memory = format!("{}m", template.memory_mb);
            let cpus = format!(
                "{}.{:03}",
                template.milli_cpus / 1000,
                template.milli_cpus % 1000
            );
            let label = format!("org.jadro.template={template_id}");
            let fingerprint_label = format!("org.jadro.fingerprint={fingerprint}");
            let restart = if template.restart_unless_stopped {
                "unless-stopped"
            } else {
                "no"
            };
            let mut create = vec![
                "container",
                "create",
                "--pull=never",
                "--name",
                &name,
                "--label",
                &label,
                "--label",
                &fingerprint_label,
                "--network=none",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--memory",
                &memory,
                "--memory-swap",
                &memory,
                "--cpus",
                &cpus,
                "--pids-limit=128",
                "--read-only",
                "--tmpfs=/tmp:rw,noexec,nosuid,size=32m",
                "--user=65532:65532",
                "--log-driver=json-file",
                "--log-opt=max-size=2m",
                "--log-opt=max-file=2",
                "--restart",
                restart,
            ];
            let mount = if template.persistent_data {
                let volume = format!("{name}-data");
                self.ensure_volume(&volume, template_id).await?;
                Some(format!("type=volume,src={volume},dst=/data"))
            } else {
                None
            };
            if let Some(mount) = &mount {
                create.extend(["--mount", mount]);
            }
            create.extend(["--", &template.image]);
            return self.command(&create, Duration::from_secs(15)).await;
        }
        if id.is_none() && matches!(operation, Operation::Remove | Operation::Stop) {
            return Ok("Container already absent".into());
        }
        let id = id.context("template container is absent")?;
        let arguments: &[&str] = match operation {
            Operation::Create => unreachable!(),
            Operation::Start => &["container", "start", id],
            Operation::Stop => &["container", "stop", "--time", "8", id],
            Operation::Restart => &["container", "restart", "--time", "8", id],
            Operation::Remove => &["container", "rm", "-v", id],
            Operation::Inspect => &["container", "inspect", "--format", "{{json .State}}", id],
            Operation::Logs => &["container", "logs", "--tail", "50", id],
            Operation::Stats => &[
                "container",
                "stats",
                "--no-stream",
                "--format",
                "{{json .}}",
                id,
            ],
        };
        self.command(arguments, Duration::from_secs(18)).await
    }

    async fn ensure_volume(&self, volume: &str, template: &str) -> Result<()> {
        let label = format!("org.jadro.template={template}");
        self.command(
            &[
                "volume", "create", "--driver", "local", "--label", &label, volume,
            ],
            Duration::from_secs(5),
        )
        .await?;
        let metadata = self.command(&["volume","inspect","--format",
            "{{json .Driver}} {{json .Options}} {{json (index .Labels \"org.jadro.template\")}}",volume],
            Duration::from_secs(5)).await?;
        let mut values =
            serde_json::Deserializer::from_str(&metadata).into_iter::<serde_json::Value>();
        let driver = values.next().transpose()?;
        let options = values.next().transpose()?;
        let owner = values.next().transpose()?;
        ensure!(
            driver.as_ref().and_then(serde_json::Value::as_str) == Some("local")
                && options.is_some_and(|options| options.is_null()
                    || options.as_object().is_some_and(|map| map.is_empty()))
                && owner.as_ref().and_then(serde_json::Value::as_str) == Some(template),
            "the named volume is not managed by this template"
        );
        Ok(())
    }

    async fn command(&self, arguments: &[&str], max_duration: Duration) -> Result<String> {
        let host = format!("unix://{}", self.socket);
        let mut child = Command::new("/usr/bin/docker")
            .env_clear()
            .args(["--host", &host])
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("Docker output pipe missing")?;
        let mut output = Vec::new();
        let result = tokio::time::timeout(max_duration, async {
            stdout
                .take(OUTPUT_LIMIT as u64 + 1)
                .read_to_end(&mut output)
                .await?;
            if output.len() > OUTPUT_LIMIT {
                return Ok::<_, std::io::Error>(None);
            }
            child.wait().await.map(Some)
        })
        .await
        .context("Docker command timed out")??;
        let status = result.context("Docker response exceeded limit")?;
        ensure!(status.success(), "Docker command failed");
        let mut output = String::from_utf8_lossy(&output).trim().to_owned();
        if output.len() > OUTPUT_LIMIT {
            output.truncate(output.floor_char_boundary(OUTPUT_LIMIT));
        }
        Ok(output)
    }
}

fn valid_image(image: &str) -> bool {
    image.len() <= 256
        && image.split_once("@sha256:").is_some_and(|(name, digest)| {
            !name.is_empty()
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'-' | b'_' | b'/' | b':')
                })
                && valid_token(digest)
        })
}

fn valid_socket(socket: &str) -> bool {
    socket
        .strip_prefix("/run/user/")
        .and_then(|value| value.strip_suffix("/docker.sock"))
        .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_daemon_and_pins_images() {
        assert!(valid_socket("/run/user/1000/docker.sock"));
        assert!(!valid_socket("/var/run/docker.sock"));
        assert!(!valid_socket("/run/user/1000/../docker.sock"));
        assert!(!valid_image("alpine:latest"));
        let digest = "a".repeat(64);
        assert!(valid_image(&format!("alpine@sha256:{digest}")));
        assert!(!valid_image(&format!("--privileged@sha256:{digest}")));
    }
}
