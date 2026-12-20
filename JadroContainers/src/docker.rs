use crate::contract::{Operation, valid_template};
use anyhow::{Context, Result, ensure};
use jadro_common::valid_token;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const OUTPUT_LIMIT: usize = 8000;
const TOTAL_MEMORY_MB: u64 = 4096;
const TOTAL_MILLI_CPUS: u64 = 2000;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Engine {
    #[default]
    Container,
    Compose,
}

impl Engine {
    fn is_container(&self) -> bool {
        *self == Self::Container
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Template {
    image: String,
    #[serde(default, skip_serializing_if = "Engine::is_container")]
    engine: Engine,
    memory_mb: u64,
    milli_cpus: u64,
    #[serde(default)]
    restart_unless_stopped: bool,
    #[serde(default)]
    persistent_data: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minecraft: Option<Minecraft>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Edition {
    Java,
    Bedrock,
}

impl Edition {
    fn service(self) -> (u16, &'static str) {
        match self {
            Self::Java => (25565, "tcp"),
            Self::Bedrock => (19132, "udp"),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Minecraft {
    edition: Edition,
    eula_accepted: bool,
    host_port: u16,
}

impl Minecraft {
    fn binding(&self) -> String {
        let (port, transport) = self.edition.service();
        format!("127.0.0.1:{}:{port}/{transport}", self.host_port)
    }
}

fn validate_minecraft(templates: &BTreeMap<String, Template>) -> Result<()> {
    let mut ports = std::collections::BTreeSet::new();
    for template in templates.values() {
        if let Some(game) = &template.minecraft {
            ensure!(
                template.engine.is_container()
                    && template.persistent_data
                    && template.memory_mb >= 512
                    && game.eula_accepted
                    && game.host_port >= 1024,
                "Minecraft templates require standalone Docker, persistent data, at least 512 MiB, an unprivileged host port and EULA acceptance"
            );
            ensure!(
                ports.insert((game.host_port, game.edition.service().1)),
                "duplicate Minecraft port and transport"
            );
        }
    }
    Ok(())
}

impl Template {
    fn compose(
        &self,
        template: &str,
        name: &str,
        fingerprint: &str,
        volume: Option<&str>,
    ) -> Value {
        let memory = format!("{}m", self.memory_mb);
        let restart = if self.restart_unless_stopped {
            "unless-stopped"
        } else {
            "no"
        };
        let mut service = json!({
            "image": self.image,
            "container_name": name,
            "network_mode": "none",
            "cap_drop": ["ALL"],
            "security_opt": ["no-new-privileges:true"],
            "mem_limit": memory,
            "memswap_limit": memory,
            "cpus": self.milli_cpus as f64 / 1000.0,
            "pids_limit": 128,
            "read_only": true,
            "tmpfs": ["/tmp:rw,noexec,nosuid,size=32m"],
            "user": "65532:65532",
            "logging": {"driver": "json-file", "options": {"max-size": "2m", "max-file": "2"}},
            "restart": restart,
            "labels": {"org.jadro.template": template, "org.jadro.fingerprint": fingerprint},
        });
        if volume.is_some() {
            service["volumes"] = json!(["data:/data"]);
        }
        let mut project = json!({"services": {"workload": service}});
        if let Some(volume) = volume {
            project["volumes"] = json!({"data": {"external": true, "name": volume}});
        }
        project
    }
}

/// Sanitized row for a configured, locally approved template.
pub struct ContainerRow {
    pub template: String,
    pub engine: &'static str,
    pub state: &'static str,
    pub edition: Option<&'static str>,
    pub host_port: Option<u16>,
}

fn inventory_state(state: &str) -> &'static str {
    match state {
        "created" => "created",
        "running" => "running",
        "paused" => "paused",
        "restarting" => "restarting",
        "removing" => "removing",
        "exited" => "exited",
        "dead" => "dead",
        _ => "unknown",
    }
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
                valid_template(id)
                    && (valid_image(&template.image)
                        || (template.minecraft.is_some() && valid_local_image_id(&template.image))),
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
        validate_minecraft(&templates)?;
        let socket = jadro_common::setting("JADRO_DOCKER_SOCKET")?;
        ensure!(
            valid_socket(&socket),
            "expected a local rootless Docker socket in /run/user/UID"
        );
        let mut docker = Self { socket, templates };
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
        if docker
            .templates
            .values()
            .any(|template| template.minecraft.is_some())
        {
            let version = docker
                .command(
                    &["info", "--format", "{{.ServerVersion}}"],
                    Duration::from_secs(5),
                )
                .await?;
            let major = version
                .trim()
                .split('.')
                .next()
                .and_then(|value| value.parse::<u32>().ok());
            ensure!(
                major.is_some_and(|value| value >= 28),
                "Minecraft templates require Docker Engine 28 or newer"
            );
        }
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
        if docker
            .templates
            .values()
            .any(|template| template.engine == Engine::Compose)
            && docker
                .command(&["compose", "version", "--short"], Duration::from_secs(5))
                .await
                .is_err()
        {
            tracing::warn!("Compose is unavailable; omitting Compose templates");
            docker
                .templates
                .retain(|_, template| template.engine.is_container());
        }
        Ok((!docker.templates.is_empty()).then_some(docker))
    }

    pub fn names(&self) -> Vec<String> {
        self.templates.keys().cloned().collect()
    }

    pub async fn inventory(&self) -> Result<Vec<ContainerRow>> {
        let names = self
            .templates
            .keys()
            .map(|name| format!("jadro-{name}"))
            .collect::<Vec<_>>()
            .join("|");
        let filter = format!("name=^/({names})$");
        let format = r#"{{.Names}} {{.ID}} {{.State}} {{.Label "org.jadro.template"}} {{.Label "org.jadro.fingerprint"}}"#;
        let output = self
            .command(
                &[
                    "container",
                    "ls",
                    "--all",
                    "--no-trunc",
                    "--filter",
                    &filter,
                    "--format",
                    format,
                ],
                Duration::from_secs(5),
            )
            .await?;
        let mut rows = BTreeMap::<&str, &[&str]>::new();
        let fields: Vec<Vec<_>> = output
            .lines()
            .map(|line| line.split_whitespace().collect())
            .collect();
        for row in &fields {
            if let Some(template) = row.first().and_then(|name| name.strip_prefix("jadro-")) {
                ensure!(
                    self.templates.contains_key(template),
                    "unexpected inventory row"
                );
                ensure!(
                    rows.insert(template, row).is_none(),
                    "duplicate inventory row"
                );
            }
        }
        self.templates
            .iter()
            .map(|(name, template)| {
                let state = if let Some(row) = rows.get(name.as_str()) {
                    let fingerprint = jadro_common::digest(&serde_json::to_string(template)?);
                    match row {
                        [_, id, state, owner, metadata]
                            if *owner == name
                                && *metadata == fingerprint
                                && id.len() == 64
                                && id.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                        {
                            inventory_state(state)
                        }
                        _ => "conflict",
                    }
                } else {
                    "absent"
                };
                Ok(ContainerRow {
                    template: name.clone(),
                    engine: if template.engine.is_container() {
                        "docker"
                    } else {
                        "compose"
                    },
                    state,
                    edition: template.minecraft.as_ref().map(|game| match game.edition {
                        Edition::Java => "java",
                        Edition::Bedrock => "bedrock",
                    }),
                    host_port: template.minecraft.as_ref().map(|game| game.host_port),
                })
            })
            .collect()
    }

    pub async fn execute(&self, operation: Operation, template_id: &str) -> Result<String> {
        let template = self
            .templates
            .get(template_id)
            .context("template is unavailable on this Agent")?;
        let name = format!("jadro-{template_id}");
        let fingerprint = jadro_common::digest(&serde_json::to_string(template)?);
        let filter = format!("name=^/{name}$");
        let existing = self
            .command(
                &[
                    "container",
                    "ls",
                    "--all",
                    "--no-trunc",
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
                    && row[0].len() == 64
                    && row[0].bytes().all(|byte| byte.is_ascii_hexdigit()),
                "existing container is not owned by this template"
            );
            Some(row[0])
        };
        if matches!(operation, Operation::Create) {
            if let Some(id) = id {
                return Ok(id.to_owned());
            }
            let volume = if template.persistent_data {
                let volume = format!("{name}-data");
                self.ensure_volume(&volume, template_id).await?;
                Some(volume)
            } else {
                None
            };
            if template.engine == Engine::Compose {
                let project = template.compose(template_id, &name, &fingerprint, volume.as_deref());
                return self
                    .compose_create(&name, template_id, &fingerprint, &project)
                    .await;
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
            let binding = template.minecraft.as_ref().map(Minecraft::binding);
            let network = if let Some(binding) = &binding {
                let network = format!("{name}-network");
                self.ensure_game_network(&network, template_id).await?;
                Some((network, binding))
            } else {
                None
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
            if let Some((network, binding)) = &network {
                create.extend([
                    "--network",
                    network,
                    "--publish",
                    binding,
                    "--env",
                    "EULA=TRUE",
                    "--stop-timeout",
                    "35",
                ]);
            } else {
                create.push("--network=none");
            }
            let mount = volume.map(|volume| format!("type=volume,src={volume},dst=/data"));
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
        // Leave enough of the 60-second Agent lease for lookup and completion.
        let game_shutdown = template.minecraft.is_some()
            && matches!(operation, Operation::Stop | Operation::Restart);
        let (stop_timeout, command_timeout) = if game_shutdown {
            ("35", Duration::from_secs(43))
        } else {
            ("8", Duration::from_secs(18))
        };
        if operation.requires_pause_resume() {
            return self
                .set_paused(id, matches!(operation, Operation::Pause))
                .await;
        }
        let arguments: &[&str] = match operation {
            Operation::Create | Operation::Pause | Operation::Resume => unreachable!(),
            Operation::Start => &["container", "start", id],
            Operation::Stop => &["container", "stop", "--time", stop_timeout, id],
            Operation::Restart => &["container", "restart", "--time", stop_timeout, id],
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
        self.command(arguments, command_timeout).await
    }

    async fn set_paused(&self, id: &str, pause: bool) -> Result<String> {
        #[derive(Deserialize)]
        struct State {
            #[serde(rename = "Running")]
            running: bool,
            #[serde(rename = "Paused")]
            paused: bool,
        }

        let state = self
            .command(
                &["container", "inspect", "--format", "{{json .State}}", id],
                Duration::from_secs(5),
            )
            .await?;
        let state: State = serde_json::from_str(&state)?;
        ensure!(state.running, "template container is not running");
        if state.paused != pause {
            let command = if pause { "pause" } else { "unpause" };
            self.command(&["container", command, id], Duration::from_secs(12))
                .await?;
        }
        Ok(serde_json::json!({"paused": pause}).to_string())
    }

    async fn compose_create(
        &self,
        name: &str,
        template: &str,
        fingerprint: &str,
        project: &Value,
    ) -> Result<String> {
        let input = serde_json::to_vec(project)?;
        let compose = [
            "compose",
            "--project-name",
            name,
            "--project-directory",
            "/",
            "--env-file",
            "/dev/null",
            "-f",
            "-",
        ];
        let validate = [compose.as_slice(), &["config", "--quiet"]].concat();
        self.command_with_input(&validate, Some(&input), Duration::from_secs(5))
            .await?;
        let create = [
            compose.as_slice(),
            &["create", "--no-build", "--pull", "never", "--no-recreate"],
        ]
        .concat();
        self.command_with_input(&create, Some(&input), Duration::from_secs(15))
            .await?;
        let metadata = self.command(
            &["container", "inspect", "--format",
              "{{.Id}} {{index .Config.Labels \"org.jadro.template\"}} {{index .Config.Labels \"org.jadro.fingerprint\"}}", name],
            Duration::from_secs(5),
        ).await?;
        let fields: Vec<_> = metadata.split_whitespace().collect();
        ensure!(
            fields.len() == 3
                && fields[1] == template
                && fields[2] == fingerprint
                && fields[0].len() == 64
                && fields[0].bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Compose container is not owned by this template"
        );
        Ok(fields[0].to_owned())
    }

    async fn ensure_game_network(&self, network: &str, template: &str) -> Result<()> {
        let filter = format!("name=^{network}$");
        let networks = self
            .command(
                &[
                    "network",
                    "ls",
                    "--filter",
                    &filter,
                    "--format",
                    "{{.Name}}",
                ],
                Duration::from_secs(5),
            )
            .await?;
        if networks.trim().is_empty() {
            let owner = format!("org.jadro.template={template}");
            self.command(
                &[
                    "network", "create", "--driver", "bridge", "--label", &owner, network,
                ],
                Duration::from_secs(5),
            )
            .await?;
        }
        let format =
            r#"{{json .Driver}} {{json (index .Labels "org.jadro.template")}} {{json .Options}}"#;
        let metadata = self
            .command(
                &["network", "inspect", "--format", format, network],
                Duration::from_secs(5),
            )
            .await?;
        let fields = serde_json::Deserializer::from_str(&metadata)
            .into_iter::<Value>()
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            fields.len() == 3
                && fields[0] == "bridge"
                && fields[1] == template
                && fields[2]
                    .as_object()
                    .is_some_and(|options| options.is_empty()),
            "the network is not managed by this template"
        );
        Ok(())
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
        self.command_with_input(arguments, None, max_duration).await
    }

    async fn command_with_input(
        &self,
        arguments: &[&str],
        input: Option<&[u8]>,
        max_duration: Duration,
    ) -> Result<String> {
        let host = format!("unix://{}", self.socket);
        let mut child = Command::new("/usr/bin/docker")
            .env_clear()
            .args(["--host", &host])
            .args(arguments)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("Docker output pipe missing")?;
        let mut output = Vec::new();
        let result = tokio::time::timeout(max_duration, async {
            if let Some(input) = input {
                let mut stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| std::io::Error::other("Docker input pipe missing"))?;
                stdin.write_all(input).await?;
            }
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

fn valid_local_image_id(image: &str) -> bool {
    image.strip_prefix("sha256:").is_some_and(valid_token)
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

pub(crate) fn valid_socket(socket: &str) -> bool {
    socket
        .strip_prefix("/run/user/")
        .and_then(|value| value.strip_suffix("/docker.sock"))
        .is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_configuration_preserves_isolation_and_existing_template_fingerprints() {
        let old = serde_json::json!({
            "image":"test@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "memory_mb":64,"milli_cpus":200,"restart_unless_stopped":false,"persistent_data":true,
        });
        let direct: super::Template = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(&direct).unwrap(), old);
        let project = direct.compose("test", "jadro-test", "known", Some("jadro-test-data"));
        let service = &project["services"]["workload"];
        assert_eq!(service["network_mode"], "none");
        assert_eq!(service["read_only"], true);
        assert!(service.get("build").is_none() && service.get("ports").is_none());
        assert_eq!(project["volumes"]["data"]["external"], true);
    }

    #[test]
    fn minecraft_transport_eula_and_capacity_are_explicit() {
        let value = json!({
            "image":"test@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "memory_mb":1024,"milli_cpus":500,"persistent_data":true,
            "minecraft":{"edition":"java","eula_accepted":true,"host_port":25575}
        });
        let java: Template = serde_json::from_value(value.clone()).unwrap();
        let mut bedrock: Template = serde_json::from_value(value).unwrap();
        let game = bedrock.minecraft.as_mut().unwrap();
        game.edition = Edition::Bedrock;
        assert_eq!(
            java.minecraft.as_ref().unwrap().binding(),
            "127.0.0.1:25575:25565/tcp"
        );
        assert_eq!(game.binding(), "127.0.0.1:25575:19132/udp");
        let mut templates = BTreeMap::from([("a".to_owned(), java), ("b".to_owned(), bedrock)]);
        assert!(validate_minecraft(&templates).is_ok());
        let game = templates.get_mut("b").unwrap().minecraft.as_mut().unwrap();
        game.edition = Edition::Java;
        assert!(validate_minecraft(&templates).is_err());
        let game = templates.get_mut("b").unwrap().minecraft.as_mut().unwrap();
        game.edition = Edition::Bedrock;
        game.eula_accepted = false;
        assert!(validate_minecraft(&templates).is_err());
    }

    #[test]
    fn restricts_daemon_and_pins_images() {
        assert!(valid_socket("/run/user/1000/docker.sock"));
        assert!(!valid_socket("/var/run/docker.sock"));
        assert!(!valid_socket("/run/user/1000/../docker.sock"));
        assert!(!valid_image("alpine:latest"));
        assert!(valid_local_image_id(&format!("sha256:{}", "a".repeat(64))));
        assert!(!valid_local_image_id("sha256:latest"));
        assert!(!valid_local_image_id("local:tag"));
        let digest = "a".repeat(64);
        assert!(valid_image(&format!("alpine@sha256:{digest}")));
        assert!(!valid_image(&format!("--privileged@sha256:{digest}")));
    }
}
