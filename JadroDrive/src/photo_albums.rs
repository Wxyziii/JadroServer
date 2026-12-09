use super::{
    photo_index::{require_visible_photo, valid_id},
    photos::{Photos, database_error},
};
use crate::{
    DriveAuth,
    error::{Api, ApiError},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

const ALBUM_LIMIT: i64 = 256;

#[derive(Serialize, FromRow)]
pub(crate) struct Album {
    id: String,
    name: String,
    created_at: i64,
}

#[derive(Serialize)]
pub(crate) struct Albums {
    items: Vec<Album>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Name {
    name: String,
}

impl Name {
    fn checked(&self) -> Api<&str> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        Ok(name)
    }
}

pub(crate) fn validate(id: &str) -> Api<()> {
    Uuid::try_parse(id)
        .ok()
        .filter(|uuid| uuid.hyphenated().to_string() == id)
        .map(|_| ())
        .ok_or(ApiError(StatusCode::BAD_REQUEST))
}

pub(crate) async fn require_owner(db: &SqlitePool, operator: &str, id: &str) -> Api<()> {
    validate(id)?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM photo_albums WHERE id=? AND operator_id=?)",
    )
    .bind(id)
    .bind(operator)
    .fetch_one(db)
    .await
    .map_err(database_error)?;
    if !exists {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    Ok(())
}

pub(crate) async fn list<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
) -> Api<Json<Albums>> {
    let operator = photos.drive.operator(&headers).await?;
    let items = sqlx::query_as(
        "SELECT id,name,created_at FROM photo_albums WHERE operator_id=? ORDER BY name,id",
    )
    .bind(operator)
    .fetch_all(&photos.db)
    .await
    .map_err(database_error)?;
    Ok(Json(Albums { items }))
}

pub(crate) async fn create<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Json(name): Json<Name>,
) -> Api<(StatusCode, Json<Album>)> {
    let operator = photos.drive.operator(&headers).await?;
    let album = sqlx::query_as(
        "INSERT INTO photo_albums(id,operator_id,name) SELECT ?,?,?
         WHERE (SELECT count(*) FROM photo_albums WHERE operator_id=?) < ?
         RETURNING id,name,created_at",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(&operator)
    .bind(name.checked()?)
    .bind(&operator)
    .bind(ALBUM_LIMIT)
    .fetch_optional(&photos.db)
    .await
    .map_err(database_error)?
    .ok_or(ApiError(StatusCode::CONFLICT))?;
    Ok((StatusCode::CREATED, Json(album)))
}

pub(crate) async fn rename<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(name): Json<Name>,
) -> Api<Json<Album>> {
    let operator = photos.drive.operator(&headers).await?;
    validate(&id)?;
    let album = sqlx::query_as(
        "UPDATE photo_albums SET name=? WHERE id=? AND operator_id=? RETURNING id,name,created_at",
    )
    .bind(name.checked()?)
    .bind(id)
    .bind(operator)
    .fetch_optional(&photos.db)
    .await
    .map_err(database_error)?
    .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Ok(Json(album))
}

pub(crate) async fn delete<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<StatusCode> {
    let operator = photos.drive.operator(&headers).await?;
    validate(&id)?;
    let deleted = sqlx::query("DELETE FROM photo_albums WHERE id=? AND operator_id=?")
        .bind(id)
        .bind(operator)
        .execute(&photos.db)
        .await
        .map_err(database_error)?;
    if deleted.rows_affected() == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn add<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path((album, photo)): Path<(String, String)>,
) -> Api<StatusCode> {
    let operator = photos.drive.operator(&headers).await?;
    require_owner(&photos.db, &operator, &album).await?;
    require_visible_photo(&photos, &operator, &photo).await?;
    photos.drive.operator(&headers).await?;
    let saved = sqlx::query_scalar::<_, String>(
        "INSERT INTO photo_album_items(album_id,photo_id)
         SELECT id,? FROM photo_albums WHERE id=? AND operator_id=?
         ON CONFLICT(album_id,photo_id) DO UPDATE SET photo_id=excluded.photo_id
         RETURNING album_id",
    )
    .bind(photo)
    .bind(album)
    .bind(operator)
    .fetch_optional(&photos.db)
    .await
    .map_err(database_error)?;
    if saved.is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn remove<A: DriveAuth>(
    State(photos): State<Photos<A>>,
    headers: HeaderMap,
    Path((album, photo)): Path<(String, String)>,
) -> Api<StatusCode> {
    let operator = photos.drive.operator(&headers).await?;
    require_owner(&photos.db, &operator, &album).await?;
    if !valid_id(&photo) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    sqlx::query(
        "DELETE FROM photo_album_items WHERE album_id=? AND photo_id=? AND
         EXISTS (SELECT 1 FROM photo_albums WHERE id=album_id AND operator_id=?)",
    )
    .bind(album)
    .bind(photo)
    .bind(operator)
    .execute(&photos.db)
    .await
    .map_err(database_error)?;
    Ok(StatusCode::NO_CONTENT)
}
