use crate::{Fault, Reply, Session};
use axum::{
    Json,
    extract::ws::{Message, WebSocket},
    http::HeaderMap,
};
use jadro_identity::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::time::Duration;

/// `limit` and `after` of a collection that is held in memory.
#[derive(Default, Deserialize)]
pub struct Page {
    limit: Option<usize>,
    after: Option<String>,
}

impl Page {
    pub fn of(&self, items: Vec<Value>) -> Json<Value> {
        let start = self
            .after
            .as_deref()
            .and_then(|a| a.parse().ok())
            .unwrap_or(0);
        let limit = self.limit.unwrap_or(100).clamp(1, 100);
        let more = items.len() > start + limit;
        let items: Vec<_> = items.into_iter().skip(start).take(limit).collect();
        Json(json!({"items":items,"next_after":more.then(|| (start + limit).to_string())}))
    }
}

/// Remembers what a machine offers, so its pages don't disappear while it is offline.
pub async fn record_live(db: &SqlitePool, machine: &str, live: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE machines SET live=? WHERE id=? AND live IS NOT ?")
        .bind(live)
        .bind(machine)
        .bind(live)
        .execute(db)
        .await?;
    Ok(())
}

/// Passes a call's messages to a WebSocket until either side ends, the administrator's access ends,
/// or the reader stops reading. `input` turns what the person sends into bytes for the call.
pub async fn pump<F, Fut>(
    mut socket: WebSocket,
    mut session: Session,
    identity: Identity,
    headers: HeaderMap,
    binary: bool,
    input: F,
) where
    F: Fn(Message) -> Fut,
    Fut: Future<Output = Reply<Option<Vec<u8>>>> + Send,
{
    let mut permission = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(message)) => match input(message).await {
                    Ok(Some(data)) => if session.send(&data).await.is_err() { break },
                    Ok(None) => {}
                    Err(fault) => {
                        let body = json!({"error":fault.message}).to_string();
                        if socket.send(Message::Text(body.into())).await.is_err() { break }
                    }
                }
            },
            _ = permission.tick() => if identity.admin(&headers).await.is_err() { break },
            message = session.next() => {
                let message = match message {
                    Ok(Some(data)) if binary => Message::Binary(data.into()),
                    Ok(Some(data)) => match String::from_utf8(data) {
                        Ok(text) => Message::Text(text.into()),
                        Err(_) => continue,
                    },
                    Ok(None) => break,
                    Err(Fault { message, .. }) => {
                        let _ = socket.send(Message::Text(json!({"error":message}).to_string().into())).await;
                        break;
                    }
                };
                let sent = tokio::time::timeout(Duration::from_secs(10), socket.send(message)).await;
                if !matches!(sent, Ok(Ok(()))) { break }
            }
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

/// What a person's terminal sends: keys as binary messages, and `{"rows":…,"cols":…}` as text.
/// The first byte tells the Agent which it is: 0 for keys, 1 for a size.
pub async fn terminal_input(message: Message) -> Reply<Option<Vec<u8>>> {
    #[derive(Deserialize)]
    struct Size {
        rows: u16,
        cols: u16,
    }
    Ok(match message {
        Message::Binary(keys) => Some([&[0], &keys[..]].concat()),
        Message::Text(text) => serde_json::from_str::<Size>(&text).ok().map(|size| {
            let mut data = vec![1];
            data.extend(size.rows.to_be_bytes());
            data.extend(size.cols.to_be_bytes());
            data
        }),
        _ => None,
    })
}
