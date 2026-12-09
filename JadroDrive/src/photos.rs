use crate::{
    DriveAuth, DriveState, Drives,
    error::{Api, ApiError},
    paths::{checked_path, open_directory},
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use std::collections::BTreeSet;

#[derive(Clone)]
pub(crate) struct Photos<A> {
    pub(crate) drive: DriveState<A>,
    pub(crate) db: SqlitePool,
}

#[derive(Clone, Deserialize, Serialize, FromRow, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Folder {
    volume: String,
    path: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    revision: i64,
    folders: Vec<Folder>,
}

pub(crate) fn database_error(error: sqlx::Error) -> ApiError {
    tracing::warn!(kind=?error.as_database_error().map(|error| error.kind()), "photo library configuration database request failed");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR)
}

async fn read<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
) -> Api<Json<Config>> {
    let actor = photos.drive.operator(&headers).await?;
    let drives = photos
        .drive
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let mut tx = photos.db.begin().await.map_err(database_error)?;
    let revision =
        sqlx::query_scalar("SELECT revision FROM photo_library_config WHERE operator_id=?")
            .bind(&actor)
            .fetch_optional(&mut *tx)
            .await
            .map_err(database_error)?
            .unwrap_or(0);
    let mut folders: Vec<Folder> = sqlx::query_as(
        "SELECT volume,path FROM photo_library_folders WHERE operator_id=? ORDER BY volume,path",
    )
    .bind(&actor)
    .fetch_all(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    folders.retain(|folder| drives.select(&actor, Some(&folder.volume)).is_ok());
    Ok(Json(Config { revision, folders }))
}

async fn replace<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Json(config): Json<Config>,
) -> Api<Json<Config>> {
    let actor = photos.drive.operator(&headers).await?;
    let drives = photos
        .drive
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    if config.revision < 0 || config.folders.len() > 16 {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let mut folders = BTreeSet::new();
    for folder in config.folders {
        let path = checked_path(&folder.path, true)?;
        let drive = drives.select(&actor, Some(&folder.volume))?;
        drive
            .read_existing(actor.clone(), move |workspace| {
                open_directory(&workspace.files()?, &path).map(|_| ())
            })
            .await?;
        if !folders.insert(folder) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
    }
    photos.drive.operator(&headers).await?;
    let mut tx = photos.db.begin().await.map_err(database_error)?;
    sqlx::query("INSERT INTO photo_library_config(operator_id) VALUES(?) ON CONFLICT DO NOTHING")
        .bind(&actor)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    let revision = sqlx::query_scalar(
        "UPDATE photo_library_config SET revision=revision+1 WHERE operator_id=? AND revision=? RETURNING revision",
    )
    .bind(&actor)
    .bind(config.revision)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database_error)?
    .ok_or(ApiError(StatusCode::CONFLICT))?;
    sqlx::query("DELETE FROM photo_library_folders WHERE operator_id=?")
        .bind(&actor)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    for folder in &folders {
        sqlx::query("INSERT INTO photo_library_folders(operator_id,volume,path) VALUES(?,?,?)")
            .bind(&actor)
            .bind(&folder.volume)
            .bind(&folder.path)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
    }
    jadro_database::audit(&mut tx, &actor, "photos.folders_replaced", &actor)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(Config {
        revision,
        folders: folders.into_iter().collect(),
    }))
}

/// Mount the account's private photo library folder settings with Drive authorization.
pub fn routes<S, A>(drive: Option<Drives>, auth: A, db: SqlitePool) -> Router<S>
where
    A: DriveAuth,
    S: Clone + Send + Sync + 'static,
{
    use crate::photo_albums;

    Router::new()
        .route("/v1/photos/folders", get(read::<A>).put(replace::<A>))
        .route("/v1/photos/items", get(crate::photo_index::items::<A>))
        .route("/v1/photos/changes", get(crate::photo_changes::read::<A>))
        .route(
            "/v1/photos/favorites/{id}",
            axum::routing::put(crate::photo_index::favorite::<A>)
                .delete(crate::photo_index::unfavorite::<A>),
        )
        .route(
            "/v1/photos/albums",
            get(photo_albums::list::<A>).post(photo_albums::create::<A>),
        )
        .route(
            "/v1/photos/albums/{album_id}",
            axum::routing::patch(photo_albums::rename::<A>).delete(photo_albums::delete::<A>),
        )
        .route(
            "/v1/photos/albums/{album_id}/items/{photo_id}",
            axum::routing::put(photo_albums::add::<A>).delete(photo_albums::remove::<A>),
        )
        .with_state(Photos {
            drive: DriveState::new(drive, auth),
            db,
        })
}
