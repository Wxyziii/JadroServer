//! Jadro Drive storage and HTTP APIs. The embedding server owns operator authentication.

mod archive;
mod directory_transfer;
mod directory_watch;
mod error;
mod events;
mod jobs;
mod listing;
mod managed;
mod network_shares;
pub use managed::routes as workspace_admin_routes;
mod migration;
mod operations;
mod paths;
mod photo_albums;
mod photo_changes;
mod photo_exif;
mod photo_heic;
mod photo_index;
mod photos;

pub use photo_index::run as run_photo_index;

pub use photos::routes as photo_folder_routes;
mod quota;
mod shared;
mod storage;
mod thumbnail;
mod transfer;
mod trash_retention;
mod upload_cleanup;
mod volumes;

use std::future::Future;

use axum::{
    Router,
    extract::{DefaultBodyLimit, Query, Request},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};

use error::{Api, ApiError};
pub use jobs::{copy_job_routes, run_copy_jobs};
use storage::Drive;
pub use trash_retention::run_trash_retention;
pub use volumes::Drives;

const MAX_LIST_ENTRIES: usize = 50_000;
const VOLUME: &str = "jadro-drive-volume";

/// Resolve a currently active operator session to a stable, unique workspace identifier.
///
/// Implementations must reject credentials that lack an operator session and return
/// `UNAUTHORIZED` or `FORBIDDEN` as appropriate. The identifier must be a safe path
/// component, unique under the storage filesystem's name comparison and independent
/// of the supplied credentials. Canonical lowercase UUIDs are suitable identifiers.
pub trait DriveAuth: Clone + Send + Sync + 'static {
    fn operator_id(
        &self,
        headers: &HeaderMap,
    ) -> impl Future<Output = Result<String, StatusCode>> + Send;
}

#[derive(Clone)]
struct DriveState<A> {
    drive: Option<Drives>,
    auth: A,
    scope: Option<SharedScope>,
}

#[derive(Clone)]
struct SharedScope {
    drive: Drive,
    key: String,
    actor: String,
}

impl<A: DriveAuth> DriveState<A> {
    fn new(drive: Option<Drives>, auth: A) -> Self {
        Self {
            drive,
            auth,
            scope: None,
        }
    }

    fn uploader(&self) -> Option<String> {
        self.scope.as_ref().map(|scope| scope.actor.clone())
    }

    async fn access(&self, headers: &HeaderMap) -> Api<(Drive, String)> {
        if let Some(scope) = &self.scope {
            return Ok((scope.drive.clone(), scope.key.clone()));
        }
        let drives = self.drive.as_ref().ok_or(ApiError(StatusCode::NOT_FOUND))?;
        let actor = self.operator(headers).await?;
        let selected = headers
            .get(VOLUME)
            .map(|value| {
                value
                    .to_str()
                    .map_err(|_| ApiError(StatusCode::BAD_REQUEST))
            })
            .transpose()?;
        Ok((drives.select(&actor, selected)?, actor))
    }

    async fn operator(&self, headers: &HeaderMap) -> Api<String> {
        let actor = self.auth.operator_id(headers).await.map_err(ApiError)?;
        if actor.to_ascii_lowercase().starts_with(shared::PREFIX)
            || actor.contains('/')
            || paths::checked_path(&actor, false).is_err()
        {
            return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR));
        }
        Ok(actor)
    }
}

/// Mount Drive's versioned routes using the server's operator-session provider.
///
/// Pass `None` when storage is disabled. Requests then return 404.
pub fn routes<S, A>(drive: Option<Drives>, auth: A, db: sqlx::SqlitePool) -> Router<S>
where
    A: DriveAuth,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/v1/drive/volumes", get(volumes::list::<A>))
        .route("/v1/drive/shared", get(shared::discover::<A>))
        .route(
            "/v1/drive/shared/{workspace}/events",
            get(shared::stream::<A>),
        )
        .route("/v1/drive/shared/{id}/entries", get(shared::entries::<A>))
        .route(
            "/v1/drive/shared/{id}/files",
            get(shared::download::<A>)
                .post(shared::upload::<A>)
                .layer(DefaultBodyLimit::max(transfer::CHUNK)),
        )
        .route(
            "/v1/drive/shared/{id}/directories",
            post(shared::mkdir::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/search",
            get(shared::search::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/usage",
            get(shared::usage::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/preview",
            get(shared::preview::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/archive",
            get(shared::archive::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/thumbnail",
            get(shared::thumbnail::<A>),
        )
        .route("/v1/drive/shared/{workspace}/copy", post(shared::copy::<A>))
        .route(
            "/v1/drive/shared/{workspace}/move",
            post(shared::move_entry::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/trash",
            get(shared::trash::<A>).post(shared::recycle::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/trash/purge",
            post(shared::purge::<A>).layer(axum::Extension(db)),
        )
        .route(
            "/v1/drive/shared/{workspace}/trash/{id}/restore",
            post(shared::restore::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/uploads",
            get(shared::list_uploads::<A>).post(shared::begin_upload::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/uploads/{id}",
            get(shared::upload_status::<A>).delete(shared::cancel_upload::<A>),
        )
        .route(
            "/v1/drive/shared/{workspace}/uploads/{id}/bytes",
            patch(shared::write_chunk::<A>).layer(DefaultBodyLimit::max(transfer::CHUNK)),
        )
        .route(
            "/v1/drive/shared/{workspace}/uploads/{id}/complete",
            post(shared::finish_upload::<A>),
        )
        .route("/v1/drive/entries", get(listing::entries::<A>))
        .route("/v1/drive/search", get(listing::search::<A>))
        .route("/v1/drive/usage", get(quota::usage::<A>))
        .route("/v1/drive/events", get(events::stream::<A>))
        .route("/v1/drive/files", get(transfer::download::<A>))
        .route("/v1/drive/preview", get(transfer::preview::<A>))
        .route("/v1/drive/archive", get(archive::download::<A>))
        .route("/v1/drive/thumbnail", get(thumbnail::thumbnail::<A>))
        .route("/v1/drive/directories", post(operations::mkdir::<A>))
        .route(
            "/v1/drive/uploads",
            get(transfer::list_uploads::<A>).post(transfer::begin_upload::<A>),
        )
        .route(
            "/v1/drive/uploads/{id}",
            get(transfer::upload_status::<A>).delete(transfer::cancel_upload::<A>),
        )
        .route(
            "/v1/drive/uploads/{id}/bytes",
            patch(transfer::write_chunk::<A>).layer(DefaultBodyLimit::max(transfer::CHUNK)),
        )
        .route(
            "/v1/drive/uploads/{id}/complete",
            post(transfer::finish_upload::<A>),
        )
        .route("/v1/drive/copy", post(operations::copy::<A>))
        .route("/v1/drive/move", post(operations::move_entry::<A>))
        .route("/v1/drive/migrations", post(migration::transfer::<A>))
        .route(
            "/v1/drive/trash",
            get(operations::recycle_list::<A>).post(operations::recycle::<A>),
        )
        .route(
            "/v1/drive/trash/{id}/restore",
            post(operations::restore::<A>),
        )
        .route("/v1/drive/trash/purge", post(operations::purge::<A>))
        .with_state(DriveState::new(drive, auth))
        .layer(middleware::from_fn(volume_from_address))
}

#[derive(serde::Deserialize)]
struct Selected {
    volume: Option<String>,
}

/// Pictures, downloads and WebSockets of a web page can't send headers, so reading may name the
/// volume in the address instead. A header wins, and changes always need one.
async fn volume_from_address(mut request: Request, next: Next) -> Response {
    let named = Query::<Selected>::try_from_uri(request.uri()).ok();
    if request.method() == Method::GET
        && !request.headers().contains_key(VOLUME)
        && let Some(volume) = named.and_then(|q| q.0.volume).filter(|v| !v.is_empty())
    {
        match HeaderValue::from_str(&volume) {
            Ok(value) => {
                request.headers_mut().insert(VOLUME, value);
            }
            Err(_) => return ApiError(StatusCode::BAD_REQUEST).into_response(),
        }
    }
    next.run(request).await
}
