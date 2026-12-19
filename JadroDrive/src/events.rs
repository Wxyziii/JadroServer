use std::time::Duration;

use crate::{DriveAuth, DriveState, error::Api};
use axum::{
    extract::{State, WebSocketUpgrade, ws::Message},
    http::HeaderMap,
    response::Response,
};

pub(crate) async fn stream<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    axum::extract::Query(options): axum::extract::Query<crate::directory_watch::Options>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Api<Response> {
    let (drive, actor) = state.access(&headers).await?;
    let mut receiver = drive.transfers.subscribe();
    let mut watch = options.start(&drive, &actor).await?;
    Ok(ws.max_message_size(1024).max_frame_size(1024).on_upgrade(move |mut socket| async move {
        let mut check = tokio::time::interval(Duration::from_secs(5));
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                    _ => {}
                },
                _ = check.tick() => {
                    if !matches!(state.auth.operator_id(&headers).await, Ok(ref id) if id == &actor) { break; }
                    match crate::directory_watch::changed(&mut watch,&drive,&actor).await {
                        Ok(false)=>{},
                        Err(_)=>break,
                        Ok(true)=>{
                            if !matches!(state.auth.operator_id(&headers).await, Ok(ref id) if id == &actor) {break;}
                            let frame=serde_json::json!({"type":"drive.directory_changed","data":{}});
                            if !matches!(tokio::time::timeout(Duration::from_secs(5),
                                socket.send(Message::Text(frame.to_string().into()))).await,Ok(Ok(()))) {break;}
                        }
                    }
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

type Channel = tokio::sync::broadcast::Sender<(String, serde_json::Value)>;

pub(crate) struct SharedChange(Option<(Channel, String)>);

impl SharedChange {
    pub(crate) fn new(drive: &crate::Drive, key: &str) -> Self {
        Self(
            key.starts_with(crate::shared::PREFIX)
                .then(|| (drive.transfers.clone(), key.to_owned())),
        )
    }

    pub(crate) fn publish(self) {
        if let Some((channel, key)) = self.0 {
            let id = &key[crate::shared::PREFIX.len()..];
            let message = shared_message(id);
            let _ = channel.send((key, message));
        }
    }
}

pub(crate) fn shared_message(id: &str) -> serde_json::Value {
    serde_json::json!({"type":"drive.shared_changed","data":{"workspace":id}})
}
