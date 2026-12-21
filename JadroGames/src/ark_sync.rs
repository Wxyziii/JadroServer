//! Keeps a cluster's folder the same on every machine that runs its maps.
//!
//! ARK writes a player's uploaded character, creatures and items into the cluster folder when
//! they travel, and the map they arrive on reads that file and deletes it. With maps on several
//! machines, every two seconds Jadro lists the folder on each one and, for each file that changed
//! since the last round, copies the newest version to the others, or deletes it everywhere when
//! the change was a deletion. Copies keep the file's modification time, so a copy is never taken
//! for a new change. A machine that doesn't answer stops the round: nothing is deleted on a guess.

use crate::{Games, lock, transfer::sha512};
use jadro_containers::contract::{ArkFile, Call};
use jadro_link::{Fault, Reply};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

/// Size and whole-second modification time.
pub type Stamp = (u64, i64);

pub fn parse_list(text: &str) -> BTreeMap<String, Stamp> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let size = parts.next()?.parse().ok()?;
            let mtime = parts.next()?.split('.').next()?.parse().ok()?;
            let path = parts.next()?;
            (!path.is_empty()).then(|| (path.to_owned(), (size, mtime)))
        })
        .collect()
}

/// What to do with one file.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Copy from this machine to these, with this stamp.
    Copy {
        from: String,
        to: Vec<String>,
        stamp: Stamp,
    },
    /// Delete on these machines.
    Remove { on: Vec<String> },
}

/// One file across machines, against how it was when last the same everywhere.
pub fn plan(base: Option<Stamp>, seen: &BTreeMap<String, Option<Stamp>>) -> Option<Step> {
    let changed: Vec<(&String, &Option<Stamp>)> =
        seen.iter().filter(|(_, s)| **s != base).collect();
    if changed.is_empty() {
        return None;
    }
    let newest = changed
        .iter()
        .filter_map(|(m, s)| s.map(|s| (*m, s)))
        .max_by_key(|(m, s)| (s.1, s.0, std::cmp::Reverse((*m).clone())));
    match newest {
        Some((from, stamp)) => {
            let to: Vec<String> = seen
                .iter()
                .filter(|(_, s)| **s != Some(stamp))
                .map(|(m, _)| m.clone())
                .collect();
            (!to.is_empty()).then(|| Step::Copy {
                from: from.clone(),
                to,
                stamp,
            })
        }
        None => {
            let on: Vec<String> = seen
                .iter()
                .filter(|(_, s)| s.is_some())
                .map(|(m, _)| m.clone())
                .collect();
            (!on.is_empty()).then_some(Step::Remove { on })
        }
    }
}

impl Games {
    async fn cluster_call(
        &self,
        machine: &str,
        key: &str,
        image: &str,
        file: ArkFile,
        data: Option<&[u8]>,
    ) -> Reply<Vec<u8>> {
        let call = Call::ArkClusterFiles {
            cluster: key.into(),
            image: image.into(),
            file,
        };
        let work = async {
            let mut session = self.hub.open(machine, &call).await?;
            if let Some(data) = data {
                session.send(data).await?;
            }
            session.finish().await?;
            session.collect(64 << 20).await
        };
        tokio::time::timeout(Duration::from_secs(60), work)
            .await
            .map_err(|_| Fault::new(504, "The machine took too long"))?
    }

    pub(crate) async fn sync_clusters(self) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (Ok(clusters), Ok(maps)) = (self.clusters().await, self.ark_maps(None).await)
            else {
                continue;
            };
            for cluster in clusters {
                let machines: BTreeSet<String> = maps
                    .iter()
                    .filter(|m| m.cluster == cluster.id)
                    .map(|m| m.machine.clone())
                    .collect();
                if machines.len() < 2 {
                    continue;
                }
                if let Err(fault) = self
                    .sync_cluster(&cluster.id, &cluster.doc.key, &machines)
                    .await
                {
                    tracing::warn!(cluster = %cluster.id, error = %fault.message, "couldn't copy the cluster's files this round");
                }
            }
        }
    }

    async fn sync_cluster(&self, id: &str, key: &str, machines: &BTreeSet<String>) -> Reply<()> {
        let mut images = HashMap::new();
        for machine in machines {
            match self.machine_doc(machine).await?.image {
                Some(image) => images.insert(machine.clone(), image),
                None => return Ok(()),
            };
        }
        let mut lists = HashMap::new();
        for machine in machines {
            let text = self
                .cluster_call(machine, key, &images[machine], ArkFile::List, None)
                .await?;
            lists.insert(machine.clone(), parse_list(&String::from_utf8_lossy(&text)));
        }
        let base = lock(&self.ark).synced.get(id).cloned().unwrap_or_default();
        let paths: BTreeSet<String> = lists
            .values()
            .flat_map(|l| l.keys().cloned())
            .chain(base.keys().cloned())
            .collect();
        let mut next = base.clone();
        for path in paths {
            let seen: BTreeMap<String, Option<Stamp>> = machines
                .iter()
                .map(|m| (m.clone(), lists[m].get(&path).copied()))
                .collect();
            match plan(base.get(&path).copied(), &seen) {
                None => {
                    if let Some(stamp) = seen.values().next().copied().flatten() {
                        next.insert(path.clone(), stamp);
                    } else {
                        next.remove(&path);
                    }
                }
                Some(Step::Copy { from, to, stamp }) => {
                    let data = self
                        .cluster_call(
                            &from,
                            key,
                            &images[&from],
                            ArkFile::Read { path: path.clone() },
                            None,
                        )
                        .await?;
                    if data.len() as u64 != stamp.0 {
                        // Being written right now; the next round copies it whole.
                        continue;
                    }
                    let file = ArkFile::Write {
                        path: path.clone(),
                        sha512: sha512(&data),
                        mtime: stamp.1,
                    };
                    for machine in &to {
                        self.cluster_call(
                            machine,
                            key,
                            &images[machine],
                            file.clone(),
                            Some(&data),
                        )
                        .await?;
                    }
                    tracing::info!(cluster = %id, path = %path, from = %from, "copied a cluster file to the other machines");
                    next.insert(path, stamp);
                }
                Some(Step::Remove { on }) => {
                    for machine in &on {
                        self.cluster_call(
                            machine,
                            key,
                            &images[machine],
                            ArkFile::Remove { path: path.clone() },
                            None,
                        )
                        .await?;
                    }
                    tracing::info!(cluster = %id, path = %path, "removed a cluster file on every machine");
                    next.remove(&path);
                }
            }
        }
        lock(&self.ark).synced.insert(id.to_owned(), next);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(list: &[(&str, Option<Stamp>)]) -> BTreeMap<String, Option<Stamp>> {
        list.iter().map(|(m, s)| ((*m).to_owned(), *s)).collect()
    }

    #[test]
    fn reads_the_list() {
        let list = parse_list("120\t1700000000.5\tclusters/k/76561198000000001\n\nbad\n");
        assert_eq!(list.len(), 1);
        assert_eq!(list["clusters/k/76561198000000001"], (120, 1700000000));
    }

    #[test]
    fn an_upload_is_copied_to_the_others() {
        let step = plan(None, &seen(&[("pc", None), ("server", Some((10, 5)))]));
        assert_eq!(
            step,
            Some(Step::Copy {
                from: "server".into(),
                to: vec!["pc".into()],
                stamp: (10, 5)
            })
        );
    }

    #[test]
    fn a_download_deletes_it_everywhere() {
        let step = plan(
            Some((10, 5)),
            &seen(&[("pc", None), ("server", Some((10, 5)))]),
        );
        assert_eq!(
            step,
            Some(Step::Remove {
                on: vec!["server".into()]
            })
        );
    }

    #[test]
    fn the_newest_change_wins() {
        let step = plan(
            Some((10, 5)),
            &seen(&[("pc", Some((12, 9))), ("server", Some((11, 7)))]),
        );
        assert_eq!(
            step,
            Some(Step::Copy {
                from: "pc".into(),
                to: vec!["server".into()],
                stamp: (12, 9)
            })
        );
        // A change beats a deletion: nothing is lost.
        let step = plan(
            Some((10, 5)),
            &seen(&[("pc", None), ("server", Some((11, 7)))]),
        );
        assert_eq!(
            step,
            Some(Step::Copy {
                from: "server".into(),
                to: vec!["pc".into()],
                stamp: (11, 7)
            })
        );
    }

    #[test]
    fn nothing_to_do_when_alike() {
        assert_eq!(
            plan(
                Some((10, 5)),
                &seen(&[("pc", Some((10, 5))), ("server", Some((10, 5)))])
            ),
            None
        );
        assert_eq!(plan(None, &seen(&[("pc", None), ("server", None)])), None);
    }
}
