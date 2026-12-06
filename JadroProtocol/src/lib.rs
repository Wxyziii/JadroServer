//! Shared Agent wire protocol. The canonical schema lives at proto/agent.proto.

pub mod wire {
    tonic::include_proto!("jadro.agent.v1");
}
