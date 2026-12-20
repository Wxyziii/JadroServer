use std::io::{Cursor, Read};

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use tokio::sync::Semaphore;

use crate::{
    DriveAuth, DriveState,
    error::{Api, ApiError, fs_error},
    paths::{Location, checked_path, open_file, parent},
    photo_heic,
};

const MAX_INPUT: u64 = photo_heic::MAX_INPUT;
// A 48-megapixel phone photo and a 16,000-pixel panorama both fit. Two decoders at a time
// bound memory to about 700 MB.
const MAX_PIXELS: u64 = 64_000_000;
const MAX_EDGE: u32 = 16_384;
const THUMB_EDGE: u32 = 256;
// Decoding uses more memory than ordinary Drive reads. Limit concurrent work across volumes.
static DECODERS: Semaphore = Semaphore::const_new(2);

pub(crate) async fn thumbnail<A: DriveAuth>(
    State(state): State<DriveState<A>>,
    headers: HeaderMap,
    Query(query): Query<Location>,
) -> Api<Response> {
    let (drive, actor) = state.access(&headers).await?;
    let path = checked_path(&query.path, false)?;
    let permit = DECODERS
        .try_acquire()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
    let png = drive
        .work(actor, false, move |workspace| {
            let _permit = permit;
            let (dir, name) = parent(&workspace.files()?, &path)?;
            let file = open_file(&dir, name)?;
            if file.metadata().map_err(fs_error)?.len() > MAX_INPUT {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            let mut data = Vec::new();
            file.take(MAX_INPUT + 1)
                .read_to_end(&mut data)
                .map_err(fs_error)?;
            if data.len() as u64 > MAX_INPUT {
                return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
            }
            png_thumbnail(&data)
        })
        .await?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from(png),
    )
        .into_response())
}

fn png_thumbnail(data: &[u8]) -> Api<Vec<u8>> {
    if photo_heic::is_container(data) {
        let rgba = photo_heic::preview(data, THUMB_EDGE, MAX_EDGE, MAX_PIXELS)?;
        return encode_thumbnail(rgba);
    }
    let invalid = |_| ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE))?;
    if !matches!(reader.format(), Some(ImageFormat::Jpeg | ImageFormat::Png)) {
        return Err(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(photo_heic::MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(image_error)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(image_error)?;
    image.apply_orientation(orientation);
    let thumbnail = if image.width() > THUMB_EDGE || image.height() > THUMB_EDGE {
        image.thumbnail(THUMB_EDGE, THUMB_EDGE)
    } else {
        image
    };
    encode_thumbnail(thumbnail.into_rgba8())
}

fn encode_thumbnail(image: image::RgbaImage) -> Api<Vec<u8>> {
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    Ok(output.into_inner())
}

fn image_error(error: image::ImageError) -> ApiError {
    ApiError(match error {
        image::ImageError::Limits(_) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::UNSUPPORTED_MEDIA_TYPE,
    })
}
