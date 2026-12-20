use std::io;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub(crate) type Api<T> = Result<T, ApiError>;

#[derive(Debug)]
pub(crate) struct ApiError(pub(crate) StatusCode);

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

pub(crate) fn fs_error(error: io::Error) -> ApiError {
    #[cfg(target_os = "linux")]
    if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return ApiError(StatusCode::FORBIDDEN);
    }
    let status = match error.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        io::ErrorKind::InvalidInput | io::ErrorKind::NotADirectory => StatusCode::BAD_REQUEST,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            StatusCode::INSUFFICIENT_STORAGE
        }
        _ => {
            tracing::warn!(kind=?error.kind(), raw=error.raw_os_error(), "drive filesystem operation failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    ApiError(status)
}
