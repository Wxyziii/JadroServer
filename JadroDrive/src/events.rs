use std::time::Duration;

use crate::{DriveAuth, DriveState, error::Api};
use axum::{
    extract::{State, WebSocketUpgrade, ws::Message},
    http::HeaderMap,
    response::Response,
};

pub(crate) async fn stream<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Api<Response> {
    let (drive, actor) = state.access(&headers).await?;
    let mut receiver = drive.transfers.subscribe();
    Ok(ws.max_message_size(1024).max_frame_size(1024).on_upgrade(move |mut socket| async move {
        let mut check = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => {}
                },
                _ = check.tick() => {
                    if !matches!(state.auth.operator_id(&headers).await, Ok(ref id) if id == &actor) { break; }
                },
                result = receiver.recv() => match result {
                    Ok((owner,event)) if owner == actor => {
                        if !matches!(state.auth.operator_id(&headers).await, Ok(ref id) if id == &actor) { break; }
                        if !matches!(tokio::time::timeout(Duration::from_secs(5),
                            socket.send(Message::Text(event.to_string().into()))).await,Ok(Ok(()))) { break; }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }
    }))
}
