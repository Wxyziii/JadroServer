//! Shared HTTP error envelope for the native API.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type Api<T> = Result<T, ApiError>;

#[derive(Debug)]
pub struct ApiError(pub StatusCode);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.0;
        (
            status,
            Json(json!({"error": {
                "code": status.as_u16(),
                "message": status.canonical_reason().unwrap_or("Request failed")
            }})),
        )
            .into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database operation failed");
        Self(StatusCode::INTERNAL_SERVER_ERROR)
    }
}
