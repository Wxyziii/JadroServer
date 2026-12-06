//! Transport connection budgets and adapters for Core listeners.

use std::{
    collections::HashMap,
    future::{Ready, ready},
    io,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore},
};

#[derive(Clone)]
pub struct Limits {
    slots: Arc<Semaphore>,
    window: Arc<Mutex<Window>>,
}

struct Window {
    since: Instant,
    per_peer: HashMap<IpAddr, u16>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(128)),
            window: Arc::new(Mutex::new(Window {
                since: Instant::now(),
                per_peer: HashMap::new(),
            })),
        }
    }
}

impl Limits {
    pub fn admit(&self, stream: TcpStream) -> io::Result<Connection> {
        let ip = stream.peer_addr()?.ip().to_canonical();
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| denied())?;
        let mut window = self.window.lock().map_err(|_| denied())?;
        if window.since.elapsed() >= Duration::from_secs(10) {
            window.since = Instant::now();
            window.per_peer.clear();
        }
        if window.per_peer.len() >= 4096 && !window.per_peer.contains_key(&ip) {
            return Err(denied());
        }
        let count = window.per_peer.entry(ip).or_default();
        if *count >= 100 {
            return Err(denied());
        }
        *count += 1;
        Ok(Connection {
            stream,
            _permit: permit,
        })
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionRefused,
        "connection capacity exceeded",
    )
}

impl<S> axum_server::accept::Accept<TcpStream, S> for Limits {
    type Stream = Connection;
    type Service = S;
    type Future = Ready<io::Result<(Connection, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        ready(self.admit(stream).map(|stream| (stream, service)))
    }
}

pub struct Connection {
    stream: TcpStream,
    _permit: OwnedSemaphorePermit,
}

impl tonic::transport::server::Connected for Connection {
    type ConnectInfo = ();
    fn connect_info(&self) {}
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
