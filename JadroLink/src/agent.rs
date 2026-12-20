use crate::{Fault, Reply, Session};
use jadro_protocol::wire::{Call, Frame, Hello, agent_gateway_client::AgentGatewayClient};
use serde_json::Value;
use std::{future::Future, time::Duration};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Status, transport::Channel};

fn with_credential<T>(value: T, credential: &str) -> Request<T> {
    let mut request = Request::new(value);
    if let Ok(mut header) =
        format!("Bearer {credential}").parse::<tonic::metadata::MetadataValue<_>>()
    {
        header.set_sensitive(true);
        request.metadata_mut().insert("authorization", header);
    }
    request
}

/// What an Agent reports whose host allows no live work.
pub fn nothing() -> Value {
    serde_json::json!({"containers":false,"console":false,"games":null})
}

/// The Agent's side: stays connected and runs `handler` for each call, several at once.
pub async fn serve<H, F>(channel: Channel, credential: String, capabilities: Value, handler: H)
where
    H: Fn(Value, Session) -> F + Clone + Send + 'static,
    F: Future<Output = (Session, Reply<()>)> + Send + 'static,
{
    let mut client = AgentGatewayClient::new(channel);
    loop {
        let hello = Hello {
            capabilities: capabilities.to_string(),
        };
        match client.listen(with_credential(hello, &credential)).await {
            Ok(response) => {
                tracing::info!("live calls connected");
                let mut calls = response.into_inner();
                while let Ok(Some(call)) = calls.message().await {
                    tokio::spawn(answer(
                        client.clone(),
                        credential.clone(),
                        call,
                        handler.clone(),
                    ));
                }
                tracing::warn!("live calls disconnected");
            }
            Err(status) => tracing::debug!(code = ?status.code(), "live calls unavailable"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn answer<H, F>(
    mut client: AgentGatewayClient<Channel>,
    credential: String,
    call: Call,
    handler: H,
) -> Result<(), Status>
where
    H: Fn(Value, Session) -> F,
    F: Future<Output = (Session, Reply<()>)>,
{
    let (tx, rx) = mpsc::channel(8);
    let named = Frame {
        call_id: call.id,
        ..Default::default()
    };
    if tx.send(named).await.is_err() {
        return Ok(());
    }
    let frames = client
        .serve(with_credential(ReceiverStream::new(rx), &credential))
        .await?
        .into_inner();
    let session = Session::new(tx, frames);
    let request = serde_json::from_str(&call.request).unwrap_or(Value::Null);
    let (mut session, result) = handler(request, session).await;
    match result {
        Ok(()) if session.tx.is_some() => {
            let _ = session.finish().await;
        }
        Ok(()) => {}
        Err(fault) => session.fail(&fault).await,
    }
    // Keep reading until Core has everything, so the last frames aren't cut off.
    let _: Result<Option<Vec<u8>>, Fault> =
        tokio::time::timeout(Duration::from_secs(5), session.next())
            .await
            .unwrap_or(Ok(None));
    Ok(())
}
