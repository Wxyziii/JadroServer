use crate::{Fault, Reply, Session};
use jadro_protocol::wire::{Call, Frame};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Status, Streaming};

const ANSWER: Duration = Duration::from_secs(10);

struct Line {
    calls: mpsc::Sender<Call>,
    capabilities: Value,
}
struct Waiting {
    machine: String,
    session: oneshot::Sender<Session>,
}
#[derive(Default)]
struct State {
    lines: HashMap<String, Line>,
    waiting: HashMap<String, Waiting>,
}

/// Core's side: which Agents are connected, and the calls they haven't picked up yet.
#[derive(Clone, Default)]
pub struct Hub(Arc<Mutex<State>>);

impl Hub {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Registers an authenticated Agent. A newer connection replaces the older one.
    pub fn listen(&self, machine: &str, capabilities: Value) -> ReceiverStream<Call> {
        let (calls, receiver) = mpsc::channel(32);
        self.state().lines.insert(
            machine.to_owned(),
            Line {
                calls,
                capabilities,
            },
        );
        ReceiverStream::new(receiver)
    }

    /// Ends an Agent's line, as after its credential was revoked.
    pub fn close(&self, machine: &str) {
        self.state().lines.remove(machine);
    }

    /// What the host administrator enabled, or None while the Agent isn't connected.
    pub fn capabilities(&self, machine: &str) -> Option<Value> {
        let mut state = self.state();
        state.lines.retain(|_, line| !line.calls.is_closed());
        state.lines.get(machine).map(|l| l.capabilities.clone())
    }

    /// Starts a call and waits until the Agent has picked it up.
    pub async fn open(&self, machine: &str, request: &impl Serialize) -> Reply<Session> {
        let request = serde_json::to_string(request).map_err(|_| Fault::internal())?;
        let offline = || Fault::new(503, "The machine isn't connected");
        let id = uuid::Uuid::new_v4().to_string();
        let (session, receiver) = oneshot::channel();
        let calls = {
            let mut state = self.state();
            let calls = state.lines.get(machine).ok_or_else(offline)?.calls.clone();
            let machine = machine.to_owned();
            state
                .waiting
                .insert(id.clone(), Waiting { machine, session });
            calls
        };
        let call = Call {
            id: id.clone(),
            request,
        };
        let opened = tokio::time::timeout(ANSWER, async {
            calls.send(call).await.ok()?;
            receiver.await.ok()
        })
        .await;
        self.state().waiting.remove(&id);
        opened.ok().flatten().ok_or_else(offline)
    }

    /// A call that sends nothing more and answers with JSON.
    pub async fn ask<T: DeserializeOwned>(
        &self,
        machine: &str,
        request: &impl Serialize,
        limit: Duration,
    ) -> Reply<T> {
        tokio::time::timeout(limit, async {
            let mut session = self.open(machine, request).await?;
            session.finish().await?;
            session.json().await
        })
        .await
        .map_err(|_| Fault::new(504, "The machine took too long to answer"))?
    }

    /// An Agent opened a stream for a call. Only the machine that was asked may answer it.
    pub async fn accept(
        &self,
        machine: &str,
        mut frames: Streaming<Frame>,
    ) -> Result<ReceiverStream<Frame>, Status> {
        let first = tokio::time::timeout(ANSWER, frames.message())
            .await
            .map_err(|_| Status::deadline_exceeded("no call named"))??
            .ok_or_else(|| Status::invalid_argument("no call named"))?;
        let unknown = || Status::not_found("unknown call");
        let waiting = {
            let mut state = self.state();
            match state.waiting.get(&first.call_id) {
                Some(waiting) if waiting.machine == machine => {}
                _ => return Err(unknown()),
            }
            state.waiting.remove(&first.call_id).ok_or_else(unknown)?
        };
        let (tx, rx) = mpsc::channel(8);
        waiting
            .session
            .send(Session::new(tx, frames))
            .map_err(|_| unknown())?;
        Ok(ReceiverStream::new(rx))
    }
}
