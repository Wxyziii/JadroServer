use exif::{DateTime, Exif, In, Tag, Value};
use serde::Serialize;
use std::io::Cursor;
use time::{Date, Month, Time, UtcOffset};

#[derive(Default, Serialize)]
pub(crate) struct Capture {
    pub taken_local: Option<String>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub exposure_seconds: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

fn ascii(exif: &Exif, tag: Tag) -> Option<&[u8]> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Ascii(values) => values.first().map(Vec::as_slice),
        _ => None,
    }
}

fn text(exif: &Exif, tag: Tag) -> Option<String> {
    let text = std::str::from_utf8(ascii(exif, tag)?).ok()?.trim();
    (!text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

fn rational(exif: &Exif, tag: Tag) -> Option<f64> {
    let Value::Rational(values) = &exif.get_field(tag, In::PRIMARY)?.value else {
        return None;
    };
    let value = values.first()?.to_f64();
    (value.is_finite() && value > 0.0).then_some(value)
}

fn coordinate(
    exif: &Exif,
    value: Tag,
    reference: Tag,
    negative: &[u8],
    positive: &[u8],
    max: f64,
) -> Option<f64> {
    let Value::Rational(values) = &exif.get_field(value, In::PRIMARY)?.value else {
        return None;
    };
    let [degrees, minutes, seconds] = values.as_slice() else {
        return None;
    };
    let (degrees, minutes, seconds) = (degrees.to_f64(), minutes.to_f64(), seconds.to_f64());
    if !(0.0..60.0).contains(&minutes) || !(0.0..60.0).contains(&seconds) {
        return None;
    }
    let coordinate = degrees + minutes / 60.0 + seconds / 3600.0;
    if !(0.0..=max).contains(&coordinate) {
        return None;
    }
    let direction = ascii(exif, reference)?;
    if direction == negative {
        Some(-coordinate)
    } else if direction == positive {
        Some(coordinate)
    } else {
        None
    }
}

fn capture_time(exif: &Exif) -> Option<(String, Option<i64>)> {
    let mut stamp = DateTime::from_ascii(ascii(exif, Tag::DateTimeOriginal)?).ok()?;
    let date = Date::from_calendar_date(
        i32::from(stamp.year),
        Month::try_from(stamp.month).ok()?,
        stamp.day,
    )
    .ok()?;
    let time = Time::from_hms(stamp.hour, stamp.minute, stamp.second).ok()?;
    let wall = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        stamp.year, stamp.month, stamp.day, stamp.hour, stamp.minute, stamp.second
    );
    let utc = ascii(exif, Tag::OffsetTimeOriginal)
        .and_then(|offset| stamp.parse_offset(offset).ok().and(stamp.offset))
        .and_then(|minutes| UtcOffset::from_whole_seconds(i32::from(minutes) * 60).ok())
        .map(|offset| date.with_time(time).assume_offset(offset).unix_timestamp());
    Some((wall, utc))
}

pub(crate) fn read(bytes: &[u8]) -> (Option<i64>, Capture) {
    read_fields(exif::Reader::new().read_from_container(&mut Cursor::new(bytes)))
}

pub(crate) fn read_tiff(bytes: Vec<u8>) -> (Option<i64>, Capture) {
    read_fields(exif::Reader::new().read_raw(bytes))
}

fn read_fields(result: Result<Exif, exif::Error>) -> (Option<i64>, Capture) {
    let Ok(exif) = result else {
        return (None, Capture::default());
    };
    let (taken_local, taken) =
        capture_time(&exif).map_or((None, None), |(local, utc)| (Some(local), utc));
    let iso = exif
        .get_field(Tag::PhotographicSensitivity, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .filter(|value| *value > 0);
    let latitude = coordinate(
        &exif,
        Tag::GPSLatitude,
        Tag::GPSLatitudeRef,
        b"S",
        b"N",
        90.0,
    );
    let longitude = coordinate(
        &exif,
        Tag::GPSLongitude,
        Tag::GPSLongitudeRef,
        b"W",
        b"E",
        180.0,
    );
    let (latitude, longitude) = latitude
        .zip(longitude)
        .map_or((None, None), |(lat, lon)| (Some(lat), Some(lon)));
    (
        taken,
        Capture {
            taken_local,
            camera_make: text(&exif, Tag::Make),
            camera_model: text(&exif, Tag::Model),
            lens_model: text(&exif, Tag::LensModel),
            exposure_seconds: rational(&exif, Tag::ExposureTime),
            f_number: rational(&exif, Tag::FNumber),
            iso,
            focal_length_mm: rational(&exif, Tag::FocalLength),
            latitude,
            longitude,
        },
    )
}
