//! What an Agent does with live calls. Off unless the host administrator enables it.

use crate::{
    contract::{Call, Draft, valid_image_id, valid_name, valid_reference},
    engine::{API, Engine, Lines, encode, finish, no_cli},
    host_games::Games,
};
use http_body_util::BodyExt;
use hyper::Method;
use jadro_link::{Fault, Reply, Session};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::IpAddr,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const COMPOSE: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub struct Host(Arc<Inner>);

pub(crate) struct Inner {
    pub engine: Engine,
    manage: bool,
    console: bool,
    publish: IpAddr,
    folders: Vec<PathBuf>,
    games: Option<Games>,
    /// Total CPU time of each container and of the machine, to work out percentages.
    usage: Mutex<HashMap<String, (u64, u64)>>,
}

fn enabled(name: &str) -> bool {
    std::env::var(name).as_deref() == Ok("1")
}

impl Host {
    pub async fn configure() -> anyhow::Result<Option<Self>> {
        let manage = enabled("JADRO_DOCKER_MANAGE");
        let games = Games::configure()?;
        if !manage && games.is_none() {
            return Ok(None);
        }
        anyhow::ensure!(
            cfg!(target_os = "linux"),
            "containers require a Linux Agent"
        );
        let socket = jadro_common::setting("JADRO_DOCKER_SOCKET")?;
        anyhow::ensure!(
            crate::docker::valid_socket(&socket),
            "expected a local rootless Docker socket in /run/user/UID"
        );
        let publish: IpAddr = std::env::var("JADRO_DOCKER_PUBLISH")
            .unwrap_or_else(|_| "127.0.0.1".into())
            .parse()?;
        anyhow::ensure!(!publish.is_unspecified(), "name one address to publish on");
        let folders = std::env::var("JADRO_DOCKER_FOLDERS")
            .unwrap_or_default()
            .split(':')
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            folders
                .iter()
                .all(|path| path.is_absolute() && path.parent().is_some()),
            "JADRO_DOCKER_FOLDERS takes absolute folders"
        );
        let engine = Engine { socket };
        let info = engine.get("/info").await?;
        anyhow::ensure!(
            info["SecurityOptions"]
                .as_array()
                .is_some_and(|o| o.iter().any(|o| o == "name=rootless")),
            "Docker daemon must run rootless"
        );
        for field in ["MemoryLimit", "SwapLimit", "CpuCfsQuota", "PidsLimit"] {
            anyhow::ensure!(info[field] == true, "Docker cannot enforce {field}");
        }
        Ok(Some(Self(Arc::new(Inner {
            engine,
            manage,
            console: manage && enabled("JADRO_DOCKER_CONSOLE"),
            publish,
            folders,
            games,
            usage: Mutex::default(),
        }))))
    }

    /// What Core may offer for this machine.
    pub fn capabilities(&self) -> Value {
        json!({"containers":self.0.manage,"console":self.0.console,
            "games":self.0.games.as_ref().map(Games::offer)})
    }

    /// The running containers' names by ID.
    pub async fn container_names(&self) -> HashMap<String, String> {
        let rows = self.0.engine.get("/containers/json").await;
        let rows = rows.ok().and_then(|r| r.as_array().cloned());
        rows.into_iter()
            .flatten()
            .filter_map(|r| {
                let name = r["Names"][0].as_str()?.trim_start_matches('/').to_owned();
                Some((r["Id"].as_str()?.to_owned(), name))
            })
            .collect()
    }

    pub async fn answer(self, request: Value, mut session: Session) -> (Session, Reply<()>) {
        let result = match serde_json::from_value(request) {
            Ok(call) => self.0.perform(call, &mut session).await,
            Err(_) => Err(Fault::new(501, "This machine's Agent is too old for this")),
        };
        (session, result)
    }
}

fn check(valid: bool) -> Reply<()> {
    if valid { Ok(()) } else { Err(Fault::missing()) }
}

async fn reply(session: &Session, value: &Value) -> Reply<()> {
    session.send(value.to_string().as_bytes()).await
}

/// Seconds since 1970 from the Engine's RFC 3339 times; its zero time means never.
pub(crate) fn seconds(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if y < 1970 {
        return None;
    }
    let (h, min, s) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (m * 306 + 5) / 10 + d - 1 - 719_468;
    Some(days * 86400 + h * 3600 + min * 60 + s)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["pass", "secret", "token", "key", "credential", "auth"]
        .iter()
        .any(|word| name.contains(word))
}

impl Inner {
    async fn perform(&self, call: Call, session: &mut Session) -> Reply<()> {
        use Call::*;
        let game = matches!(
            call,
            GameImage { .. }
                | GamePrepare { .. }
                | GameCreate { .. }
                | GameDelete { .. }
                | GameAction { .. }
                | Games
                | GameLogs { .. }
                | GameCommand { .. }
                | GameInstall { .. }
                | GameFiles { .. }
                | SteamInstall { .. }
                | SteamCreate { .. }
                | Playit { .. }
                | ArkImage
                | ArkInstall { .. }
                | ArkMods { .. }
                | ArkConfig { .. }
                | ArkCreate { .. }
                | ArkAction { .. }
                | ArkDelete { .. }
                | Arks
                | ArkLogs { .. }
                | ArkDoors { .. }
                | ArkWorld { .. }
                | ArkRcon { .. }
                | ArkClusterFiles { .. }
        );
        if game {
            let games = self
                .games
                .as_ref()
                .ok_or_else(|| Fault::new(403, "This machine doesn't host games"))?;
            return games.perform(self, call, session).await;
        }
        if !self.manage {
            return Err(Fault::new(
                403,
                "This machine doesn't allow managing containers",
            ));
        }
        let engine = &self.engine;
        let value = match call {
            Engine => self.describe().await?,
            Containers => self.containers().await?,
            Container { id } => self.container(&id).await?,
            Images => self.images().await?,
            Volumes => self.volumes().await?,
            Networks => self.networks().await?,
            Projects => self.projects().await?,
            ContainerAction { id, action } => self.act(&id, &action).await?,
            ContainerCreate { draft } => self.create(&draft).await?,
            ContainerLogs { id, tail } => {
                self.own(&id).await?;
                let options = Follow {
                    tail,
                    live: true,
                    since: None,
                    levels: false,
                };
                return follow(engine, &id, options, session).await.map(drop);
            }
            ContainerConsole { id, rows, cols } => {
                if !self.console {
                    return Err(Fault::new(403, "This machine doesn't allow a console"));
                }
                self.own(&id).await?;
                return self.console(&id, rows, cols, session).await;
            }
            Events => return self.events(session).await,
            ImagePull { reference } => {
                if !valid_reference(&reference) {
                    return Err(Fault::invalid("Enter an image, such as nginx:1.27-alpine"));
                }
                return engine.pull(&reference, Some(session)).await;
            }
            ImageRemove { id } => {
                check(valid_image_id(&id))?;
                engine.delete(&format!("/images/{id}")).await?
            }
            VolumeRemove { name } => {
                check(valid_name(&name))?;
                if name.starts_with("jadro-") {
                    return Err(Fault::conflict("This volume belongs to Jadro"));
                }
                engine.delete(&format!("/volumes/{name}")).await?
            }
            NetworkRemove { id } => {
                check(valid_name(&id))?;
                engine.delete(&format!("/networks/{id}")).await?
            }
            Prune {
                images,
                build_cache,
                dry_run,
            } => self.prune(images, build_cache, dry_run).await?,
            ProjectCheck { name, compose } => {
                json!({"services": self.compose(&name, &compose).await?["services"]
                    .as_object().map_or(0, |services| services.len())})
            }
            ProjectAction {
                name,
                action,
                compose,
            } => self.project(&name, &action, compose.as_deref()).await?,
            _ => return Err(Fault::internal()),
        };
        reply(session, &value).await
    }

    async fn describe(&self) -> Reply<Value> {
        let (info, disk) =
            tokio::try_join!(self.engine.get("/info"), self.engine.get("/system/df"))?;
        let sum = |list: &str, field: &[&str]| -> Value {
            disk[list].as_array().map_or(json!(0), |items| {
                items
                    .iter()
                    .filter_map(|item| field.iter().try_fold(item, |v, key| v.get(key))?.as_i64())
                    .filter(|size| *size >= 0)
                    .sum::<i64>()
                    .into()
            })
        };
        Ok(json!({
            "engine_version": info["ServerVersion"], "storage_driver": info["Driver"],
            "cpu_count": info["NCPU"], "memory_bytes": info["MemTotal"],
            "disk": {
                "images_bytes": disk["LayersSize"].as_i64().unwrap_or(0),
                "containers_bytes": sum("Containers", &["SizeRw"]),
                "volumes_bytes": sum("Volumes", &["UsageData", "Size"]),
                "build_cache_bytes": sum("BuildCache", &["Size"]),
            },
            "publishes_on": self.publish.to_string(),
        }))
    }

    /// CPU share of one core-second and memory, from two readings apart in time.
    pub async fn usage(&self, id: &str) -> (Option<f64>, Option<u64>, [Option<u64>; 2]) {
        let path = format!("/containers/{id}/stats?stream=false&one-shot=true");
        let Ok(stats) = self.engine.get(&path).await else {
            return (None, None, [None; 2]);
        };
        let total = stats["cpu_stats"]["cpu_usage"]["total_usage"].as_u64();
        let system = stats["cpu_stats"]["system_cpu_usage"].as_u64();
        let cores = stats["cpu_stats"]["online_cpus"].as_f64().unwrap_or(1.0);
        let cpu = total.zip(system).and_then(|now| {
            let mut usage = self.usage.lock().unwrap_or_else(|e| e.into_inner());
            if usage.len() > 512 {
                usage.clear();
            }
            let before = usage.insert(id.to_owned(), now)?;
            let (used, passed) = (now.0.checked_sub(before.0)?, now.1.checked_sub(before.1)?);
            (passed > 0).then(|| (used as f64 / passed as f64 * cores * 1000.0).round() / 10.0)
        });
        let memory = &stats["memory_stats"];
        let used = memory["usage"].as_u64().map(|usage| {
            usage.saturating_sub(memory["stats"]["inactive_file"].as_u64().unwrap_or(0))
        });
        let traffic = ["rx_bytes", "tx_bytes"].map(|field| {
            Some(
                stats["networks"]
                    .as_object()?
                    .values()
                    .filter_map(|n| n[field].as_u64())
                    .sum(),
            )
        });
        (cpu, used, traffic)
    }

    async fn containers(&self) -> Reply<Value> {
        let list = self.engine.get("/containers/json?all=1").await?;
        let mut work = tokio::task::JoinSet::new();
        for (index, row) in list.as_array().into_iter().flatten().enumerate() {
            let Some(id) = row["Id"].as_str().map(str::to_owned) else {
                continue;
            };
            let engine = self.engine.clone();
            work.spawn(async move { (index, engine.get(&format!("/containers/{id}/json")).await) });
        }
        let mut rows = std::collections::BTreeMap::new();
        while let Some(Ok((index, details))) = work.join_next().await {
            // One that was removed meanwhile is simply not there any more.
            if let Ok(details) = details {
                rows.insert(index, details);
            }
        }
        let mut items = Vec::new();
        for details in rows.into_values() {
            items.push(self.row(&details).await);
        }
        Ok(json!(items))
    }

    async fn row(&self, c: &Value) -> Value {
        let id = c["Id"].as_str().unwrap_or_default();
        let state = &c["State"];
        let running = state["Status"] == "running";
        let (cpu, memory, _) = if running {
            self.usage(id).await
        } else {
            (None, None, [None; 2])
        };
        let labels = &c["Config"]["Labels"];
        let managed = if ["org.jadro.game", "org.jadro.playit"]
            .iter()
            .any(|l| labels[*l].is_string())
        {
            Some("games")
        } else if labels["org.jadro.template"].is_string() {
            Some("template")
        } else {
            None
        };
        // Configured ports, so a stopped container shows them too.
        let mut ports = Vec::new();
        let empty = serde_json::Map::new();
        let bindings = c["HostConfig"]["PortBindings"]
            .as_object()
            .unwrap_or(&empty);
        for (key, hosts) in bindings {
            let (port, protocol) = key.split_once('/').unwrap_or((key, "tcp"));
            for host in hosts.as_array().into_iter().flatten() {
                ports.push(
                    json!({"host_ip":host["HostIp"].as_str().filter(|ip| !ip.is_empty()),
                    "host":host["HostPort"].as_str().and_then(|p| p.parse::<u16>().ok()),
                    "container":port.parse::<u16>().unwrap_or(0),"protocol":protocol}),
                );
            }
        }
        let mounts: Vec<_> = c["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| {
                json!({"type":m["Type"],"name":m["Name"].as_str().or(m["Source"].as_str()),
                "target":m["Destination"],"read_only":m["RW"] == false})
            })
            .collect();
        let limit = c["HostConfig"]["Memory"].as_u64().filter(|m| *m > 0);
        let policy = c["HostConfig"]["RestartPolicy"]["Name"].as_str();
        json!({
            "id": id, "name": c["Name"].as_str().unwrap_or_default().trim_start_matches('/'),
            "image": c["Config"]["Image"], "state": state["Status"],
            "health": state["Health"]["Status"].as_str().filter(|h| *h != "none"),
            "exit_code": if matches!(state["Status"].as_str(), Some("exited" | "dead")) { state["ExitCode"].clone() } else { Value::Null },
            "started_at": if running { seconds(&state["StartedAt"]) } else { None },
            "restart_count": c["RestartCount"],
            "restart_policy": policy.filter(|p| !p.is_empty()).unwrap_or("no"),
            "project": labels["com.docker.compose.project"], "managed_by": managed,
            "ports": ports, "mounts": mounts,
            "networks": c["NetworkSettings"]["Networks"].as_object().map(|n| n.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
            "cpu_percent": cpu, "memory_bytes": memory, "memory_limit_bytes": limit,
        })
    }

    async fn inspect(&self, id: &str) -> Reply<Value> {
        check(valid_name(id))?;
        self.engine.get(&format!("/containers/{id}/json")).await
    }

    /// Anything but a game server, which is managed with its world on its own page.
    async fn own(&self, id: &str) -> Reply<Value> {
        let details = self.inspect(id).await?;
        let labels = &details["Config"]["Labels"];
        if labels["org.jadro.playit"].is_string() {
            return Err(Fault::conflict(
                "This is playit. Disconnect it in Game Servers instead",
            ));
        }
        if labels["org.jadro.game"].is_string() {
            return Err(Fault::conflict(
                "This is a game server. Use Game Servers instead",
            ));
        }
        Ok(details)
    }

    async fn container(&self, id: &str) -> Reply<Value> {
        let details = self.inspect(id).await?;
        let mut row = self.row(&details).await;
        let env: Vec<_> = strings(&details["Config"]["Env"])
            .iter()
            .map(|line| {
                let (name, value) = line.split_once('=').unwrap_or((line, ""));
                let hidden = secret(name);
                json!({"name":name,"value":(!hidden).then_some(value),"secret":hidden})
            })
            .collect();
        let mut command = strings(&details["Config"]["Entrypoint"]);
        command.extend(strings(&details["Config"]["Cmd"]));
        row["env"] = json!(env);
        row["command"] = json!(command);
        row["labels"] = details["Config"]["Labels"].clone();
        row["created_at"] = json!(seconds(&details["Created"]));
        Ok(row)
    }

    async fn act(&self, id: &str, action: &str) -> Reply<Value> {
        self.own(id).await?;
        let path = match action {
            "start" | "restart" | "pause" => format!("/containers/{id}/{action}"),
            "resume" => format!("/containers/{id}/unpause"),
            "stop" => format!("/containers/{id}/stop"),
            // Named volumes stay; only the container's own anonymous ones go with it.
            "remove" => return self.engine.delete(&format!("/containers/{id}?v=1")).await,
            _ => return Err(Fault::invalid("Unknown action")),
        };
        self.engine.post(&path, None).await
    }

    fn folder_allowed(&self, path: &str) -> bool {
        // Resolve links, so an allowed folder can't point at the rest of the host.
        let Ok(path) = std::fs::canonicalize(path) else {
            return false;
        };
        self.folders.iter().any(|folder| {
            std::fs::canonicalize(folder).is_ok_and(|folder| path.starts_with(folder))
        })
    }

    async fn create(&self, draft: &Draft) -> Reply<Value> {
        if let Some(problem) = draft.problem() {
            return Err(Fault::invalid(problem));
        }
        let mut exposed = serde_json::Map::new();
        let mut bindings = serde_json::Map::new();
        for port in &draft.ports {
            let key = format!("{}/{}", port.container, port.protocol);
            exposed.insert(key.clone(), json!({}));
            if let Some(host) = port.host {
                let list = bindings.entry(key).or_insert_with(|| json!([]));
                if let Some(list) = list.as_array_mut() {
                    list.push(
                        json!({"HostIp":self.publish.to_string(),"HostPort":host.to_string()}),
                    );
                }
            }
        }
        for mount in &draft.mounts {
            if mount.kind == "bind" && !self.folder_allowed(&mount.name) {
                return Err(Fault::invalid(format!(
                    "{} isn't one of the folders this machine allows",
                    mount.name
                )));
            }
        }
        let mounts: Vec<_> = draft
            .mounts
            .iter()
            .map(
                |m| json!({"Type":m.kind,"Source":m.name,"Target":m.target,"ReadOnly":m.read_only}),
            )
            .collect();
        let memory = draft.memory_limit_bytes.unwrap_or(0);
        let network = draft.networks.first().map_or("bridge", String::as_str);
        if network != "bridge" {
            self.engine.get(&format!("/networks/{network}")).await?;
        }
        let body = json!({
            "Image": draft.image,
            "Env": draft.env.iter().map(|v| format!("{}={}", v.name, v.value)).collect::<Vec<_>>(),
            "ExposedPorts": exposed,
            "Labels": {"org.jadro.created": "app"},
            "HostConfig": {
                "PortBindings": bindings, "Mounts": mounts, "NetworkMode": network,
                "RestartPolicy": {"Name": draft.restart_policy},
                "Memory": memory, "MemorySwap": memory,
                "NanoCpus": (draft.cpu_limit.unwrap_or(0.0) * 1e9) as u64,
                "PidsLimit": 2048, "SecurityOpt": ["no-new-privileges"],
                "LogConfig": {"Type":"json-file","Config":{"max-size":"10m","max-file":"3"}},
            },
        });
        let path = format!("/containers/create?name={}", draft.name);
        let created = match self.engine.post(&path, Some(&body)).await {
            Err(fault) if fault.status == 404 => {
                self.engine.pull(&draft.image, None).await?;
                self.engine.post(&path, Some(&body)).await?
            }
            other => other?,
        };
        let id = created["Id"].as_str().unwrap_or_default().to_owned();
        for other in draft.networks.iter().skip(1) {
            let body = json!({"Container": id});
            self.engine
                .post(&format!("/networks/{other}/connect"), Some(&body))
                .await?;
        }
        if draft.start
            && let Err(fault) = self
                .engine
                .post(&format!("/containers/{id}/start"), None)
                .await
        {
            // Don't leave a container behind that the person was told couldn't be made.
            let _ = self
                .engine
                .delete(&format!("/containers/{id}?v=1&force=1"))
                .await;
            return Err(fault);
        }
        Ok(json!({"id": id}))
    }

    async fn images(&self) -> Reply<Value> {
        let (images, containers) = tokio::try_join!(
            self.engine.get("/images/json"),
            self.engine.get("/containers/json?all=1")
        )?;
        let containers = containers.as_array().cloned().unwrap_or_default();
        let items: Vec<_> = images.as_array().into_iter().flatten().map(|image| {
            let used: Vec<_> = containers.iter().filter(|c| c["ImageID"] == image["Id"]).map(|c| &c["Id"]).collect();
            let tags: Vec<_> = strings(&image["RepoTags"]).into_iter().filter(|t| t != "<none>:<none>").collect();
            json!({"id":image["Id"],"tags":tags,
                "digest":strings(&image["RepoDigests"]).first().and_then(|d| d.split_once('@')).map(|d| d.1.to_owned()),
                "size_bytes":image["Size"],"created_at":image["Created"],"used_by":used})
        }).collect();
        Ok(json!(items))
    }

    async fn volumes(&self) -> Reply<Value> {
        let (disk, containers) = tokio::try_join!(
            self.engine.get("/system/df?type=volume"),
            self.engine.get("/containers/json?all=1")
        )?;
        let containers = containers.as_array().cloned().unwrap_or_default();
        let items: Vec<_> = disk["Volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|volume| {
                let used: Vec<_> = containers
                    .iter()
                    .filter(|c| {
                        c["Mounts"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|m| m["Name"] == volume["Name"])
                    })
                    .filter_map(|c| c["Names"][0].as_str())
                    .map(|n| n.trim_start_matches('/'))
                    .collect();
                json!({"name":volume["Name"],"driver":volume["Driver"],
                "size_bytes":volume["UsageData"]["Size"].as_i64().filter(|s| *s >= 0),
                "used_by":used,"created_at":seconds(&volume["CreatedAt"])})
            })
            .collect();
        Ok(json!(items))
    }

    async fn networks(&self) -> Reply<Value> {
        let (networks, containers) = tokio::try_join!(
            self.engine.get("/networks"),
            self.engine.get("/containers/json?all=1")
        )?;
        let containers = containers.as_array().cloned().unwrap_or_default();
        let items: Vec<_> = networks
            .as_array()
            .into_iter()
            .flatten()
            .map(|network| {
                let name = network["Name"].as_str().unwrap_or_default();
                let used: Vec<_> = containers
                    .iter()
                    .filter(|c| c["NetworkSettings"]["Networks"].get(name).is_some())
                    .filter_map(|c| c["Names"][0].as_str())
                    .map(|n| n.trim_start_matches('/'))
                    .collect();
                json!({"id":network["Id"],"name":name,"driver":network["Driver"],
                "subnet":network["IPAM"]["Config"][0]["Subnet"],"internal":network["Internal"],
                "containers":used})
            })
            .collect();
        Ok(json!(items))
    }

    /// Compose projects as Docker sees them, whoever started them.
    async fn projects(&self) -> Reply<Value> {
        let list = self.engine.get("/containers/json?all=1").await?;
        let mut projects = std::collections::BTreeMap::<String, Vec<Value>>::new();
        for c in list.as_array().into_iter().flatten() {
            let labels = &c["Labels"];
            if let Some(project) = labels["com.docker.compose.project"].as_str()
                && !labels["org.jadro.template"].is_string()
            {
                projects.entry(project.into()).or_default().push(json!({
                    "name":labels["com.docker.compose.service"],"state":c["State"],"container":c["Id"]}));
            }
        }
        let items: Vec<_> = projects
            .into_iter()
            .map(|(name, services)| {
                let running = services.iter().filter(|s| s["state"] == "running").count();
                let state = if running == 0 {
                    "stopped"
                } else if running == services.len() {
                    "running"
                } else {
                    "partial"
                };
                json!({"name":name,"state":state,"services":services})
            })
            .collect();
        Ok(json!(items))
    }

    async fn prune(&self, images: bool, cache: bool, dry_run: bool) -> Reply<Value> {
        let mut freed = 0;
        if dry_run {
            let disk = self.engine.get("/system/df").await?;
            let free = |list: &str, used: &dyn Fn(&Value) -> bool, size: &str| -> i64 {
                disk[list]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| !used(i))
                    .filter_map(|i| i[size].as_i64())
                    .sum()
            };
            if images {
                freed += free("Images", &|i| i["Containers"].as_i64() != Some(0), "Size");
            }
            if cache {
                freed += free("BuildCache", &|i| i["InUse"] == true, "Size");
            }
        } else {
            let all = encode(r#"{"dangling":["false"]}"#);
            for path in [
                images.then(|| format!("/images/prune?filters={all}")),
                cache.then(|| "/build/prune?all=1".to_owned()),
            ]
            .into_iter()
            .flatten()
            {
                freed += self.engine.post(&path, None).await?["SpaceReclaimed"]
                    .as_i64()
                    .unwrap_or(0);
            }
        }
        Ok(json!({"freed_bytes": freed, "dry_run": dry_run}))
    }

    /// Checks a Compose file and returns it normalized. Only that result is ever started.
    async fn compose(&self, name: &str, text: &str) -> Reply<Value> {
        crate::contract::compose_problem(name, text).map_or(Ok(()), |p| Err(Fault::invalid(p)))?;
        let output = self
            .engine
            .run(
                &[
                    "compose",
                    "--project-name",
                    name,
                    "--project-directory",
                    "/nonexistent",
                    "--env-file",
                    "/dev/null",
                    "-f",
                    "-",
                    "config",
                    "--format",
                    "json",
                ],
                Some(text.as_bytes()),
                4 * 1024 * 1024,
                Duration::from_secs(20),
            )
            .await
            .map_err(|f| {
                if f.status == 409 {
                    Fault::invalid(f.message)
                } else {
                    f
                }
            })?;
        let mut project: Value = serde_json::from_slice(&output)
            .map_err(|_| Fault::invalid("Docker Compose couldn't read the file"))?;
        crate::contract::secure_project(&mut project, &self.publish.to_string(), &|path| {
            self.folder_allowed(path)
        })
        .map_err(Fault::invalid)?;
        Ok(project)
    }

    async fn project(&self, name: &str, action: &str, text: Option<&str>) -> Reply<Value> {
        check(valid_name(name))?;
        let Some(text) = text else {
            // Started elsewhere: there is no file, so act on its containers.
            return self.foreign(name, action).await;
        };
        let project = self.compose(name, text).await?.to_string();
        let tail: &[&str] = match action {
            "up" => &["up", "--detach", "--remove-orphans", "--quiet-pull"],
            "down" => &["down", "--remove-orphans"],
            "restart" => &["restart"],
            "pull" => &["pull", "--quiet"],
            _ => return Err(Fault::invalid("Unknown action")),
        };
        let mut arguments = vec![
            "compose",
            "--project-name",
            name,
            "--project-directory",
            "/nonexistent",
            "--env-file",
            "/dev/null",
            "--progress",
            "quiet",
            "-f",
            "-",
        ];
        arguments.extend(tail);
        self.engine
            .run(&arguments, Some(project.as_bytes()), 1 << 20, COMPOSE)
            .await?;
        Ok(Value::Null)
    }

    async fn foreign(&self, name: &str, action: &str) -> Reply<Value> {
        let projects = self.projects().await?;
        let project = projects
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"] == name)
            .ok_or_else(Fault::missing)?;
        let action = match action {
            "up" => "start",
            "down" => "stop",
            "restart" => "restart",
            _ => return Err(Fault::conflict("This project's file isn't on this server")),
        };
        for service in project["services"].as_array().into_iter().flatten() {
            if let Some(id) = service["container"].as_str() {
                self.act(id, action).await?;
            }
        }
        Ok(Value::Null)
    }

    async fn events(&self, session: &mut Session) -> Reply<()> {
        let filters = encode(r#"{"type":["container","image"]}"#);
        let path = format!("/events?filters={filters}");
        let mut body = self.engine.open(Method::GET, &path, None).await?;
        let mut lines = Lines::default();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = session.closed() => return Ok(()),
                frame = body.frame() => {
                    let Some(Ok(frame)) = frame else { return Ok(()) };
                    let Ok(data) = frame.into_data() else { continue };
                    for line in lines.push(&data) {
                        let Ok(event) = serde_json::from_slice::<Value>(&line) else { continue };
                        let (action, id) = (event["Action"].as_str().unwrap_or(""), &event["Actor"]["ID"]);
                        // Health checks and shells would otherwise cause constant refreshes.
                        if action.starts_with("exec_") { continue; }
                        let message = match event["Type"].as_str() {
                            Some("image") => json!({"type":"image.changed"}),
                            Some("container") if action == "destroy" => json!({"type":"container.removed","id":id}),
                            Some("container") => json!({"type":"container.changed","id":id}),
                            _ => continue,
                        };
                        session.event(&message).await?;
                        if let Some(name) = event["Actor"]["Attributes"]["com.docker.compose.project"].as_str() {
                            session.event(&json!({"type":"project.changed","name":name})).await?;
                        }
                    }
                }
                _ = tick.tick() => {
                    let running = self.engine.get("/containers/json").await?;
                    for c in running.as_array().into_iter().flatten().take(64) {
                        let Some(id) = c["Id"].as_str() else { continue };
                        let (cpu, memory, [rx, tx]) = self.usage(id).await;
                        session.event(&json!({"type":"container.stats","id":id,"cpu_percent":cpu,
                            "memory_bytes":memory,"rx_bytes":rx,"tx_bytes":tx})).await?;
                    }
                }
            }
        }
    }

    /// A shell inside a container. The first byte of each message says what it is: 0 for keys,
    /// 1 for a new size as two big-endian numbers.
    async fn console(&self, id: &str, rows: u16, cols: u16, session: &mut Session) -> Reply<()> {
        let body = json!({"AttachStdin":true,"AttachStdout":true,"AttachStderr":true,"Tty":true,
            "ConsoleSize":[rows, cols],
            "Cmd":["/bin/sh","-c","command -v bash >/dev/null && exec bash || exec sh"]});
        let exec = self
            .engine
            .post(&format!("/containers/{id}/exec"), Some(&body))
            .await?;
        let exec = exec["Id"].as_str().ok_or_else(Fault::internal)?.to_owned();
        let mut stream = tokio::net::UnixStream::connect(&self.engine.socket)
            .await
            .map_err(|_| Fault::new(503, "Docker doesn't answer on this machine"))?;
        let start = r#"{"Detach":false,"Tty":true}"#;
        let request = format!(
            "POST {API}/exec/{exec}/start HTTP/1.1\r\nHost: docker\r\nContent-Type: application/json\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: {}\r\n\r\n{start}",
            start.len()
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| Fault::internal())?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 8192 {
                return Err(Fault::internal());
            }
            head.push(stream.read_u8().await.map_err(|_| Fault::internal())?);
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            return Err(Fault::conflict("The container has no shell"));
        }
        let (mut output, mut input) = stream.into_split();
        let mut buffer = vec![0; 16 * 1024];
        let idle = Duration::from_secs(15 * 60);
        loop {
            tokio::select! {
                read = output.read(&mut buffer) => match read {
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(count) => session.send(&buffer[..count]).await?,
                },
                message = tokio::time::timeout(idle, session.next()) => {
                    let Ok(message) = message else {
                        return Err(Fault::new(408, "The console was idle for 15 minutes"));
                    };
                    match message?.as_deref() {
                        None => return Ok(()),
                        Some([0, keys @ ..]) => input.write_all(keys).await.map_err(|_| Fault::internal())?,
                        Some([1, a, b, c, d]) => {
                            let (rows, cols) = (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]));
                            let _ = self.engine.post(&format!("/exec/{exec}/resize?h={rows}&w={cols}"), None).await;
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Follow {
    pub tail: u32,
    pub live: bool,
    pub since: Option<String>,
    /// Reads Minecraft's log levels.
    pub levels: bool,
}

fn level(line: &str) -> &'static str {
    let head = line.get(..line.len().min(80)).unwrap_or(line);
    if head.contains("ERROR]") || head.contains("FATAL]") {
        "error"
    } else if head.contains("WARN]") {
        "warning"
    } else {
        "info"
    }
}

/// Sends a container's log as `{time, stream, line}`. Lines are dropped, and counted, when the
/// reader can't keep up. True when the reader left.
pub(crate) async fn follow(
    engine: &Engine,
    id: &str,
    options: Follow,
    session: &mut Session,
) -> Reply<bool> {
    let (follow, levels) = (options.live, options.levels);
    let tail = options.tail.min(2000).to_string();
    let mut arguments = vec!["container", "logs", "--timestamps", "--tail", &tail];
    if follow {
        arguments.push("--follow");
    }
    if let Some(since) = &options.since {
        arguments.extend(["--since", since]);
    }
    arguments.push(id);
    let mut child = engine
        .cli(&arguments)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|_| no_cli())?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(2048);
    let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let pump = |source: Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>,
                stream: &'static str| {
        let (tx, dropped) = (tx.clone(), dropped.clone());
        tokio::spawn(async move {
            let Some(mut source) = source else { return };
            let (mut lines, mut buffer) = (Lines::default(), vec![0; 16 * 1024]);
            while let Ok(count @ 1..) = source.read(&mut buffer).await {
                for line in lines.push(&buffer[..count]) {
                    let line = String::from_utf8_lossy(&line);
                    let (time, text) = line.split_once(' ').unwrap_or(("", &line));
                    let text: String = text.chars().take(4000).collect();
                    let mut line =
                        json!({"time":seconds(&json!(time)),"stream":stream,"line":text});
                    if levels {
                        line["level"] = level(&text).into();
                    }
                    if tx.try_send(line).is_err() {
                        dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        })
    };
    let output = pump(child.stdout.take().map(|s| Box::new(s) as _), "stdout");
    let error = pump(child.stderr.take().map(|s| Box::new(s) as _), "stderr");
    drop(tx);
    loop {
        tokio::select! {
            line = rx.recv() => match line {
                Some(line) => {
                    let missed = dropped.swap(0, std::sync::atomic::Ordering::Relaxed);
                    if missed > 0 {
                        session.event(&json!({"dropped": missed})).await?;
                    }
                    session.event(&line).await?;
                }
                None => break,
            },
            () = session.closed(), if follow => return Ok(true),
        }
    }
    let _ = tokio::join!(output, error);
    let _ = finish(&mut child, b"").await;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_engine_times() {
        assert_eq!(seconds(&json!("1970-01-02T00:00:01.5Z")), Some(86401));
        assert_eq!(
            seconds(&json!("2026-12-20T15:43:24.561Z")),
            Some(1_797_781_404)
        );
        assert_eq!(seconds(&json!("0001-01-01T00:00:00Z")), None);
        assert!(secret("MYSQL_ROOT_PASSWORD") && secret("API_KEY") && !secret("TZ"));
    }
}
