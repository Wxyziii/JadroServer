//! Maps that are off still answer, as asleep, and start when someone tries to join them.

use crate::{
    Games,
    ark::{Cluster, Map},
    lock,
};
use jadro_containers::contract::{ArkDoor, Call};
use serde_json::Value;
use sha2::Digest;
use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

/// After a map couldn't start, how long until a join is tried again.
const REST: Duration = Duration::from_secs(60);

fn text(data: &mut Vec<u8>, text: &str) {
    data.extend(text.bytes().filter(|b| *b != 0));
    data.push(0);
}

/// The answers of a real map (version 361.7), except that it says it is asleep, and that it leaves
/// out `P2PADDR`: with it the game connects through Steam's network, where nobody would notice.
pub fn door(map: &Map, cluster: &Cluster) -> ArkDoor {
    let version = map.doc.version.as_deref().unwrap_or("361.7");
    let name = format!("{} (asleep, join to start) - (v{version})", map.name);
    // Any number of the kind Steam gives game servers will do, the same one each time.
    let hash = sha2::Sha256::digest(map.id.as_bytes());
    let number = u32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]]);
    let steam = (1_u64 << 56) | (4 << 52) | (1 << 32) | u64::from(number);
    let places = map.doc.max_players;

    let mut info = b"\xff\xff\xff\xffI\x11".to_vec();
    text(&mut info, &name);
    text(&mut info, &map.doc.map);
    text(&mut info, "ark_survival_evolved");
    text(&mut info, "ARK: Survival Evolved");
    // App number (left empty by the game), players, places, bots, dedicated, Linux, no password,
    // no VAC.
    info.extend([0, 0, 0, u8::try_from(places).unwrap_or(127), 0]);
    info.extend(b"dl\0\0");
    text(&mut info, "1.0.0.0");
    info.push(0xb1);
    info.extend(map.port.to_le_bytes());
    info.extend(steam.to_le_bytes());
    text(
        &mut info,
        &format!(",OWNINGID:{steam},OWNINGNAME:{steam},NUMOPENPUBCONN:{places},LEGACY_i:0"),
    );
    info.extend(346_110_u64.to_le_bytes());

    let modded = u8::from(!cluster.doc.mods.is_empty()).to_string();
    let first_mod = cluster.doc.mods.first().map_or(0, |id| *id).to_string();
    let (steam, places) = (steam.to_string(), places.to_string());
    let quiet = map.name.to_lowercase();
    let pairs = [
        ("ALLOWDOWNLOADCHARS_i", "1"),
        ("ALLOWDOWNLOADITEMS_i", "1"),
        ("CUSTOMSERVERNAME_s", quiet.as_str()),
        ("DayTime_s", "0"),
        ("GameMode_s", "TestGameMode_C"),
        ("HASACTIVEMODS_i", modded.as_str()),
        ("LEGACY_i", "0"),
        ("MATCHTIMEOUT_f", "120.000000"),
        ("ModId_l", first_mod.as_str()),
        ("Networking_i", "0"),
        ("NUMOPENPUBCONN", places.as_str()),
        ("OFFICIALSERVER_i", "0"),
        ("OWNINGID", steam.as_str()),
        ("OWNINGNAME", steam.as_str()),
        ("SEARCHKEYWORDS_s", "Custom"),
        ("ServerPassword_b", "false"),
        ("SERVERUSESBATTLEYE_b", "true"),
        ("SESSIONFLAGS", "683"),
        ("SESSIONISPVE_i", "0"),
    ];
    let mut rules = b"\xff\xff\xff\xffE".to_vec();
    rules.extend((pairs.len() as u16).to_le_bytes());
    for (key, value) in pairs {
        text(&mut rules, key);
        text(&mut rules, value);
    }
    ArkDoor {
        id: map.id.clone(),
        port: map.port,
        network: map.doc.network.clone(),
        info,
        rules,
    }
}

impl Games {
    /// Keeps a door open for every map that is off, on each machine.
    pub(crate) async fn watch_doors(self) {
        let mut open: HashMap<String, (String, tokio::task::JoinHandle<()>, Instant)> =
            HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (Ok(clusters), Ok(maps)) = (self.clusters().await, self.ark_maps(None).await)
            else {
                continue;
            };
            let mut wanted: BTreeMap<String, Vec<ArkDoor>> = BTreeMap::new();
            for map in &maps {
                let Some(cluster) = clusters.iter().find(|c| c.id == map.cluster) else {
                    continue;
                };
                let doors = wanted.entry(map.machine.clone()).or_default();
                let away = {
                    let live = lock(&self.ark);
                    live.is_busy(&map.id) || live.is_installing(&map.machine, "game")
                };
                // One that ran out of memory waits for a person, so it doesn't invite players.
                let starved = Self::map_starved(map).is_some();
                if !cluster.doc.no_wake && !away && !starved && self.map_known_off(map) {
                    doors.push(door(map, cluster));
                }
            }
            for (machine, doors) in wanted {
                let this = serde_json::to_string(&doors).unwrap_or_default();
                if let Some((before, task, since)) = open.get(&machine) {
                    // A machine that hung up, or an older Agent, is tried again after a while.
                    let ended = task.is_finished() && since.elapsed() > Duration::from_secs(30);
                    if *before == this && !ended {
                        continue;
                    }
                    task.abort();
                }
                let task = if doors.is_empty() {
                    tokio::spawn(async {})
                } else {
                    tokio::spawn(self.clone().listen(machine.clone(), doors))
                };
                open.insert(machine, (this, task, Instant::now()));
            }
        }
    }

    async fn listen(self, machine: String, doors: Vec<ArkDoor>) {
        let Ok(mut session) = self.hub.open(&machine, &Call::ArkDoors { doors }).await else {
            return;
        };
        while let Ok(Some(data)) = session.next().await {
            let event: Value = serde_json::from_slice(&data).unwrap_or_default();
            if let Some(id) = event["knock"].as_str() {
                tokio::spawn(self.clone().wake(id.to_owned()));
            } else if let Some(id) = event["closed"].as_str() {
                tracing::warn!(map = %id, reason = %event["reason"], "couldn't listen for a sleeping map");
            }
        }
    }

    /// Someone tries to join a map that is off.
    async fn wake(self, id: String) {
        {
            let mut live = lock(&self.ark);
            if live.woken.get(&id).is_some_and(|at| at.elapsed() < REST) {
                return;
            }
            live.woken.insert(id.clone(), Instant::now());
        }
        let Ok(map) = self.ark_map(&id).await else {
            return;
        };
        let Ok(cluster) = self.cluster(&map.cluster).await else {
            return;
        };
        if self.map_running(&map) || cluster.doc.no_wake {
            return;
        }
        tracing::info!(map = %id, "someone joins a sleeping map; starting it");
        let outcome = match self.bring_up(&cluster, &map, None).await {
            Ok(_) => {
                // Goes back to sleep when nobody comes, or after they have left.
                let _ = self
                    .change_map(&id, |m| {
                        m.doc.leaving = true;
                        m.doc.woken = true;
                    })
                    .await;
                format!("{} is ready", map.name)
            }
            Err(problem) => problem,
        };
        self.record_command(
            &cluster.id,
            "Someone joining",
            &format!("Join {}", map.name),
            &outcome,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ark::{ClusterDoc, MapDoc};

    #[test]
    fn answers_like_the_real_map_but_asleep() {
        let map = Map {
            id: "abcd".into(),
            cluster: "c".into(),
            machine: "m".into(),
            name: "My cluster Extinction".into(),
            port: 7847,
            revision: 1,
            doc: MapDoc {
                map: "Extinction".into(),
                max_players: 10,
                version: Some("361.8".into()),
                ..Default::default()
            },
        };
        let cluster = Cluster {
            id: "c".into(),
            name: "C".into(),
            revision: 1,
            doc: ClusterDoc {
                mods: vec![731604991],
                ..Default::default()
            },
        };
        let door = door(&map, &cluster);
        let start = b"\xff\xff\xff\xffI\x11My cluster Extinction (asleep, join to start) - (v361.8)\0Extinction\0ark_survival_evolved\0ARK: Survival Evolved\0\0\0\0\x0a\0dl\0\x001.0.0.0\0\xb1\xa7\x1e";
        assert!(door.info.starts_with(start));
        assert!(door.info.ends_with(b"LEGACY_i:0\0\xfeG\x05\0\0\0\0\0"));
        let all = [door.info.as_slice(), &door.rules].concat();
        let shown = String::from_utf8_lossy(&all);
        assert!(!shown.contains("P2P"));
        assert!(shown.contains("HASACTIVEMODS_i\0") && shown.contains("731604991"));
        // One packet each: longer answers would need splitting.
        assert!(door.info.len() < 1200 && door.rules.len() < 1200);
        let pairs = u16::from_le_bytes([door.rules[5], door.rules[6]]) as usize;
        assert_eq!(
            door.rules[7..].iter().filter(|b| **b == 0).count(),
            pairs * 2
        );
    }
}
