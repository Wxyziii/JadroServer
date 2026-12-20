use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use jadro_common::http::ApiError;
use serde_json::json;

pub type Reply<T> = Result<T, Fault>;

/// An error with a sentence for the person, in the API's usual envelope.
#[derive(Clone, Debug)]
pub struct Fault {
    pub status: StatusCode,
    pub message: String,
}

impl Fault {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message: message.into(),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(422, message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }
    pub fn missing() -> Self {
        Self::new(404, "Not found")
    }
    pub fn internal() -> Self {
        Self::new(500, "The request failed")
    }
    pub(crate) fn gone() -> Self {
        Self::new(503, "The connection to the machine was lost")
    }
    /// A compromised Agent may send any text, so it is shortened and stripped of control codes.
    pub(crate) fn from_wire(status: u32, message: String) -> Self {
        let status = u16::try_from(status)
            .ok()
            .filter(|s| (400..600).contains(s) && *s != 401)
            .unwrap_or(502);
        Self::new(status, clean(&message))
    }
}

pub(crate) fn clean(message: &str) -> String {
    message
        .chars()
        .filter(|c| !c.is_control())
        .take(400)
        .collect()
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Fault {}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        let body = json!({"error":{"code":self.status.as_u16(),"message":self.message}});
        (self.status, Json(body)).into_response()
    }
}
impl From<ApiError> for Fault {
    fn from(error: ApiError) -> Self {
        Self {
            status: error.0,
            message: error
                .0
                .canonical_reason()
                .unwrap_or("Request failed")
                .into(),
        }
    }
}
impl From<sqlx::Error> for Fault {
    fn from(error: sqlx::Error) -> Self {
        ApiError::from(error).into()
    }
}
