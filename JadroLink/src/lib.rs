//! Live calls between Core and its Agents.
//!
//! The Agent dials out and waits. Core sends a typed request, and the Agent answers it on a stream
//! of its own, so flow control is per call. Jobs that must survive a restart stay in Core.

mod agent;
mod fault;
mod hub;
mod jobs;
mod web;

pub use agent::{nothing, serve};
pub use fault::{Fault, Reply};
pub use hub::Hub;
pub use jobs::{Emit, Jobs};
pub use web::{Page, pump, record_live, terminal_input};

use jadro_protocol::wire::Frame;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::mpsc;
use tonic::Streaming;

/// Largest payload of one frame; below the 64 KiB message limit on both sides.
pub const CHUNK: usize = 48 * 1024;
/// Largest JSON answer that is held in memory.
const JSON_LIMIT: usize = 16 * 1024 * 1024;

/// One call, seen from either side. Dropping it cancels the call.
pub struct Session {
    tx: Option<mpsc::Sender<Frame>>,
    rx: Streaming<Frame>,
    ended: bool,
}

impl Session {
    fn new(tx: mpsc::Sender<Frame>, rx: Streaming<Frame>) -> Self {
        Self {
            tx: Some(tx),
            rx,
            ended: false,
        }
    }

    async fn frame(&self, frame: Frame) -> Reply<()> {
        match &self.tx {
            Some(tx) => tx.send(frame).await.map_err(|_| Fault::gone()),
            None => Err(Fault::gone()),
        }
    }

    pub async fn send(&self, data: &[u8]) -> Reply<()> {
        for chunk in data.chunks(CHUNK) {
            self.frame(Frame {
                data: chunk.to_vec(),
                ..Default::default()
            })
            .await?;
        }
        Ok(())
    }

    /// One message in one frame, for streams of events.
    pub async fn event(&self, value: &impl Serialize) -> Reply<()> {
        let data = serde_json::to_vec(value).map_err(|_| Fault::internal())?;
        if data.len() > CHUNK {
            return Ok(());
        }
        self.frame(Frame {
            data,
            ..Default::default()
        })
        .await
    }

    /// Says that everything was sent. The other side may still answer.
    pub async fn finish(&mut self) -> Reply<()> {
        let result = self
            .frame(Frame {
                end: true,
                ..Default::default()
            })
            .await;
        self.tx = None;
        result
    }

    async fn fail(&mut self, fault: &Fault) {
        let _ = self
            .frame(Frame {
                end: true,
                status: fault.status.as_u16().into(),
                error: fault.message.clone(),
                ..Default::default()
            })
            .await;
        self.tx = None;
    }

    /// The next piece, or None after the other side finished.
    pub async fn next(&mut self) -> Reply<Option<Vec<u8>>> {
        loop {
            if self.ended {
                return Ok(None);
            }
            let frame = match self.rx.message().await {
                Ok(Some(frame)) => frame,
                // Without an end frame this is a cancelled or lost call, never a complete one.
                Ok(None) | Err(_) => return Err(Fault::gone()),
            };
            if frame.status != 0 {
                return Err(Fault::from_wire(frame.status, frame.error));
            }
            self.ended = frame.end;
            if !frame.data.is_empty() {
                return Ok(Some(frame.data));
            }
        }
    }

    /// Waits until the other side goes away. Anything it still sends is ignored.
    pub async fn closed(&mut self) {
        while let Ok(Some(_)) = self.rx.message().await {}
    }

    pub async fn collect(&mut self, limit: usize) -> Reply<Vec<u8>> {
        let mut body = Vec::new();
        while let Some(data) = self.next().await? {
            if body.len() + data.len() > limit {
                return Err(Fault::new(413, "The answer is too large"));
            }
            body.extend(data);
        }
        Ok(body)
    }

    pub async fn json<T: DeserializeOwned>(&mut self) -> Reply<T> {
        let body = self.collect(JSON_LIMIT).await?;
        serde_json::from_slice(&body)
            .map_err(|_| Fault::new(502, "The machine's answer is invalid"))
    }
}
