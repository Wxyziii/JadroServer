//! Answers for ARK maps that are off, and notices when someone tries to join one.
//!
//! Core says which maps sleep and what each answers to Steam's server queries. For each the Agent
//! listens on its game and query ports, which are free while the map is off, and reports when a
//! game client connects. The ports are let go before the map starts, and when Core hangs up.

use crate::{
    contract::{ArkDoor, valid_game},
    host_games::Games,
};
use jadro_link::{Fault, Reply, Session};
use serde_json::json;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, sync::mpsc, task::JoinHandle};

/// The open doors by map, so that starting a map closes its own.
pub(crate) type Doors = Arc<Mutex<HashMap<String, (u16, JoinHandle<()>)>>>;

const QUERY: &[u8; 4] = b"\xff\xff\xff\xff";
/// Connection attempts from one address within `SOON` that count as joining. A client repeats
/// itself at once; a stray packet doesn't.
const ENOUGH: u32 = 2;
const SOON: Duration = Duration::from_secs(10);

/// What to send back to a query, if it is one Steam's server list sends.
fn answer(door: &ArkDoor, packet: &[u8], token: [u8; 4]) -> Option<Vec<u8>> {
    let kind = *packet.strip_prefix(QUERY)?.first()?;
    match kind {
        // The name and map. Longer answers only go to whoever really has the address.
        b'T' => Some(door.info.clone()),
        b'V' | b'U' if packet.get(5..9) != Some(&token) => {
            Some([QUERY.as_slice(), b"A", &token].concat())
        }
        b'V' => Some(door.rules.clone()),
        b'U' => Some([QUERY.as_slice(), b"D\0"].concat()),
        _ => None,
    }
}

/// Counts connection attempts; true when one address has made enough of them.
#[derive(Default)]
struct Knocks(HashMap<IpAddr, (u32, Instant)>);
impl Knocks {
    fn add(&mut self, from: IpAddr, now: Instant) -> bool {
        self.0.retain(|_, (_, at)| now.duration_since(*at) < SOON);
        if self.0.len() > 256 {
            self.0.clear();
        }
        let seen = self.0.entry(from).or_insert((0, now));
        seen.0 += 1;
        seen.1 = now;
        seen.0 == ENOUGH
    }
}

async fn stand(
    door: ArkDoor,
    game: UdpSocket,
    query: UdpSocket,
    tell: mpsc::Sender<serde_json::Value>,
) {
    let token = rand_token();
    let (mut a, mut b) = ([0; 2048], [0; 2048]);
    let mut knocks = Knocks::default();
    loop {
        let (socket, data, from, at_game): (&UdpSocket, &[u8], SocketAddr, bool) = tokio::select! {
            got = game.recv_from(&mut a) => match got { Ok((n, from)) => (&game, &a[..n], from, true), Err(_) => continue },
            got = query.recv_from(&mut b) => match got { Ok((n, from)) => (&query, &b[..n], from, false), Err(_) => continue },
        };
        if data.starts_with(QUERY) {
            if let Some(reply) = answer(&door, data, token) {
                let _ = socket.send_to(&reply, from).await;
            }
        } else if at_game && knocks.add(from.ip(), Instant::now()) {
            let _ = tell.try_send(json!({"knock": door.id}));
        }
    }
}

fn rand_token() -> [u8; 4] {
    // Only has to be hard to guess from outside for a moment.
    let text = jadro_common::token();
    let mut token = [0; 4];
    token.copy_from_slice(&text.as_bytes()[..4]);
    token
}

impl Games {
    /// Lets a map's ports go, so its container can have them.
    pub(crate) async fn close_door(&self, id: &str) {
        let open = self
            .doors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        if let Some((_, open)) = open {
            open.abort();
            let _ = open.await;
        }
    }

    /// As `close_door`, whichever map holds the port: one that was just deleted may still.
    pub(crate) async fn free_port(&self, port: u16) {
        let holding: Vec<String> = {
            let doors = self.doors.lock().unwrap_or_else(|e| e.into_inner());
            let near = |held: u16| port < held + 4 && held < port + 4;
            doors
                .iter()
                .filter(|(_, (held, _))| near(*held))
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in holding {
            self.close_door(&id).await;
        }
    }

    /// Keeps these doors until the session closes.
    pub(crate) async fn keep_doors(&self, doors: Vec<ArkDoor>, session: &mut Session) -> Reply<()> {
        if doors.len() > 64 {
            return Err(Fault::invalid("Too many sleeping maps"));
        }
        let (tell, mut told) = mpsc::channel(32);
        let mut mine = Vec::new();
        for door in doors {
            if !valid_game(&door.id) || !(1024..=65530).contains(&door.port) {
                continue;
            }
            let Some(address) = self.address(&door.network) else {
                continue;
            };
            self.close_door(&door.id).await;
            let sockets = tokio::try_join!(
                UdpSocket::bind((address, door.port)),
                UdpSocket::bind((address, door.port + 2))
            );
            let (id, port) = (door.id.clone(), door.port);
            match sockets {
                Ok((game, query)) => {
                    let task = tokio::spawn(stand(door, game, query, tell.clone()));
                    let handle = task.abort_handle();
                    self.doors
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.clone(), (port, task));
                    mine.push((id, handle));
                }
                Err(error) => {
                    let _ = tell.try_send(json!({"closed": id, "reason": error.to_string()}));
                }
            }
        }
        let _ = tell.try_send(json!({"open": mine.iter().map(|m| &m.0).collect::<Vec<_>>()}));
        let result = loop {
            tokio::select! {
                event = told.recv() => {
                    let Some(event) = event else { break Ok(()) };
                    if let Err(fault) = session.send(event.to_string().as_bytes()).await {
                        break Err(fault);
                    }
                }
                () = session.closed() => break Ok(()),
            }
        };
        let mut open = self.doors.lock().unwrap_or_else(|e| e.into_inner());
        for (id, handle) in mine {
            handle.abort();
            // A newer session may already have a door of its own for this map.
            if open
                .get(&id)
                .is_some_and(|(_, task)| task.id() == handle.id())
            {
                open.remove(&id);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn door() -> ArkDoor {
        ArkDoor {
            id: "abcd1234".into(),
            port: 7777,
            network: "lan".into(),
            info: b"info".to_vec(),
            rules: b"rules".to_vec(),
        }
    }

    #[test]
    fn answers_like_a_server() {
        let (door, token) = (door(), *b"tokn");
        let ask = |text: &[u8]| answer(&door, text, token);
        assert_eq!(
            ask(b"\xff\xff\xff\xffTSource Engine Query\0").unwrap(),
            b"info"
        );
        assert_eq!(
            ask(b"\xff\xff\xff\xffV\xff\xff\xff\xff").unwrap(),
            b"\xff\xff\xff\xffAtokn"
        );
        assert_eq!(ask(b"\xff\xff\xff\xffVtokn").unwrap(), b"rules");
        assert_eq!(
            ask(b"\xff\xff\xff\xffUtokn").unwrap(),
            b"\xff\xff\xff\xffD\0"
        );
        assert!(ask(b"\xff\xff\xff\xffx").is_none());
        assert!(ask(b"\x01join").is_none());
    }

    #[test]
    fn one_stray_packet_is_not_a_join() {
        let (mut knocks, now) = (Knocks::default(), Instant::now());
        let (a, b): (IpAddr, IpAddr) =
            ("100.64.0.1".parse().unwrap(), "100.64.0.2".parse().unwrap());
        assert!(!knocks.add(a, now));
        assert!(!knocks.add(b, now));
        assert!(knocks.add(a, now + Duration::from_secs(1)));
        // Told once, not with every further packet.
        assert!(!knocks.add(a, now + Duration::from_secs(2)));
        assert!(!knocks.add(b, now + Duration::from_secs(30)));
    }
}
