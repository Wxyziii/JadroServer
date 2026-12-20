use std::io::{self, Cursor, Read, Seek, SeekFrom};

use heifer::{FileKind, ImageInfo};
use image::RgbaImage;

use crate::{
    error::{Api, ApiError},
    photo_exif,
};
use axum::http::StatusCode;

pub(crate) const MAX_INPUT: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_DECODE_BYTES: u64 = 320 * 1024 * 1024;

fn still(info: ImageInfo) -> Option<ImageInfo> {
    let hevc = info.kind == FileKind::Heic
        || (info.kind == FileKind::Heif && matches!(&info.item_type.0, b"hvc1" | b"hev1"));
    (info.has_primary_image && hevc).then_some(info)
}

pub(crate) fn is_container(bytes: &[u8]) -> bool {
    bytes.get(4..8) == Some(b"ftyp")
}

struct ReadBudget<R> {
    reader: R,
    remaining: usize,
}

impl<R: Read> Read for ReadBudget<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let available = buffer.len().min(self.remaining);
        let count = self.reader.read(&mut buffer[..available])?;
        self.remaining -= count;
        Ok(count)
    }
}

impl<R: Seek> Seek for ReadBudget<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.reader.seek(pos)
    }
}

pub(crate) fn inspect<R: Read + Seek>(
    reader: R,
    budget: usize,
) -> Option<(u32, u32, Option<i64>, photo_exif::Capture)> {
    let mut reader = ReadBudget {
        reader,
        remaining: budget,
    };
    let info = still(heifer::read_info_reader(&mut reader).ok()?)?;
    let metadata = reader
        .rewind()
        .ok()
        .and_then(|()| heifer::read_metadata_reader(&mut reader).ok());
    let (taken, capture) = metadata.and_then(|metadata| metadata.exif).map_or_else(
        || (None, photo_exif::Capture::default()),
        photo_exif::read_tiff,
    );
    Some((info.width, info.height, taken, capture))
}

pub(crate) fn preview(data: &[u8], edge: u32, max_edge: u32, max_pixels: u64) -> Api<RgbaImage> {
    let unsupported = || ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let info = still(heifer::read_info_reader(Cursor::new(data)).map_err(|_| unsupported())?)
        .ok_or_else(unsupported)?;
    if info.width == 0
        || info.height == 0
        || info.width > max_edge
        || info.height > max_edge
        || u64::from(info.width) * u64::from(info.height) > max_pixels
    {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let decode = heifer::Options::default()
        .with_max_threads(1)
        .with_max_pixels(max_pixels)
        .with_max_memory_bytes(MAX_DECODE_BYTES);
    let options = heifer::PreviewOptions::new(edge, edge)
        .with_max_canvas_pixels(max_pixels)
        .with_decode_options(decode);
    let image = heifer::decode_preview_rgba8(data, &options).map_err(|_| unsupported())?;
    if image.width > edge || image.height > edge {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE));
    }
    RgbaImage::from_raw(image.width, image.height, image.data).ok_or_else(unsupported)
}
