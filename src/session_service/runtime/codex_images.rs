//! One-turn image selection for desktop-owned Codex sessions. Pixel data is
//! kept only in this process until the selected grant is consumed or expires.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::jpeg::JpegEncoder, DynamicImage, ImageFormat, ImageReader};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Cursor,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXT_CHARS: usize = 16_000;
const MAX_IMAGE_BYTES: usize = 96 * 1024;
const MAX_WIRE_IMAGE_BYTES: usize = 128 * 1024 + 32;
const JPEG_URI: &str = "data:image/jpeg;base64,";
const PNG_URI: &str = "data:image/png;base64,";
const INVALID: &str = "CODEX_IMAGE_INVALID";
const EXPIRED: &str = "CODEX_IMAGE_SELECTION_EXPIRED";
const TTL: Duration = Duration::from_secs(15 * 60);

struct Grant {
    session: String,
    expires: Instant,
    data: String,
}

static GRANTS: OnceLock<Mutex<HashMap<String, Grant>>> = OnceLock::new();

pub(crate) fn select_file(
    session: &str,
    workspace: &Path,
    path: &Path,
) -> Result<Value, &'static str> {
    let bytes = super::read_selected_image(workspace, path, MAX_SOURCE_BYTES)?;
    let data = normalize(&bytes)?;
    let id = super::claude_wire::session_uuid().map_err(|_| INVALID)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control))
        .ok_or(INVALID)?;
    let mut all = GRANTS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| INVALID)?;
    let now = Instant::now();
    all.retain(|_, grant| grant.expires > now && grant.session != session);
    if all.len() >= 32 {
        return Err(INVALID);
    }
    all.insert(
        id.clone(),
        Grant {
            session: session.into(),
            expires: now + TTL,
            data,
        },
    );
    Ok(json!({"id":id,"name":name}))
}

pub(crate) fn select(session: &str, name: &str, bytes: &[u8]) -> Result<Value, &'static str> {
    let data = normalize(bytes)?;
    let id = super::claude_wire::session_uuid().map_err(|_| INVALID)?;
    let mut all = GRANTS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| INVALID)?;
    let now = Instant::now();
    all.retain(|_, grant| grant.expires > now && grant.session != session);
    if all.len() >= 32 {
        return Err(INVALID);
    }
    all.insert(
        id.clone(),
        Grant {
            session: session.into(),
            expires: now + TTL,
            data,
        },
    );
    Ok(json!({"id":id,"name":name}))
}

pub(crate) fn take(session: &str, id: &str) -> Result<String, &'static str> {
    let mut all = GRANTS.get().ok_or(EXPIRED)?.lock().map_err(|_| EXPIRED)?;
    let grant = all.get(id).ok_or(EXPIRED)?;
    if grant.session != session || grant.expires <= Instant::now() {
        return Err(EXPIRED);
    }
    all.remove(id).map(|grant| grant.data).ok_or(EXPIRED)
}

pub(crate) fn revoke(session: &str, id: &str) -> Result<(), &'static str> {
    let Some(all) = GRANTS.get() else {
        return Ok(());
    };
    let mut all = all.lock().map_err(|_| INVALID)?;
    if all.get(id).is_some_and(|grant| grant.session == session) {
        all.remove(id);
    }
    Ok(())
}

fn normalize(bytes: &[u8]) -> Result<String, &'static str> {
    if bytes.is_empty() || bytes.len() > MAX_SOURCE_BYTES {
        return Err(INVALID);
    }
    let format = image::guess_format(bytes).map_err(|_| INVALID)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(INVALID);
    }
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| INVALID)?;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(INVALID);
    }
    if u64::from(width) * u64::from(height) > 16_000_000 {
        return Err(INVALID);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| INVALID)?;
    let preview = thumbnail(&decoded, 1280);
    if format == ImageFormat::Png {
        let mut png = Cursor::new(Vec::new());
        preview
            .write_to(&mut png, ImageFormat::Png)
            .map_err(|_| INVALID)?;
        if png.get_ref().len() <= MAX_IMAGE_BYTES {
            return Ok(format!("{PNG_URI}{}", STANDARD.encode(png.into_inner())));
        }
    }
    for (bound, quality) in [(1280, 86), (1024, 78), (768, 70), (512, 65)] {
        let image = thumbnail(&decoded, bound).to_rgb8();
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&image)
            .map_err(|_| INVALID)?;
        if jpeg.len() <= MAX_IMAGE_BYTES {
            return Ok(format!("{JPEG_URI}{}", STANDARD.encode(jpeg)));
        }
    }
    Err(INVALID)
}

fn thumbnail(image: &DynamicImage, bound: u32) -> DynamicImage {
    if image.width() <= bound && image.height() <= bound {
        image.clone()
    } else {
        image.thumbnail(bound, bound)
    }
}

pub(crate) fn turn_input(content: &str, image: Option<&str>) -> Result<Value, &'static str> {
    let mut parts = vec![json!({"type":"text","text":content,"text_elements":[]})];
    if let Some(image) = image {
        if content.chars().count() > MAX_TEXT_CHARS {
            return Err("CODEX_IMAGE_MESSAGE_TOO_LONG");
        }
        let encoded = image
            .strip_prefix(JPEG_URI)
            .or_else(|| image.strip_prefix(PNG_URI))
            .filter(|encoded| !encoded.is_empty() && image.len() <= MAX_WIRE_IMAGE_BYTES)
            .ok_or(INVALID)?;
        if !encoded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
        {
            return Err(INVALID);
        }
        parts.push(json!({"type":"image","url":image}));
    }
    Ok(Value::Array(parts))
}

pub(crate) fn image_count(parts: &Value) -> u64 {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("image"))
        .count()
        .min(4) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let image =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 9, image::Rgb([23, 75, 110])));
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, ImageFormat::Png).unwrap();
        output.into_inner()
    }

    #[test]
    fn selected_pixels_are_bound_to_one_session_and_consumed_once() {
        let selected = select("codex-image-test-a", "diagram.png", &png()).unwrap();
        assert_eq!(selected.as_object().unwrap().len(), 2);
        let id = selected["id"].as_str().unwrap();
        assert_eq!(take("codex-image-test-b", id), Err(EXPIRED));
        let image = take("codex-image-test-a", id).unwrap();
        assert_eq!(take("codex-image-test-a", id), Err(EXPIRED));
        let input = turn_input("describe", Some(&image)).unwrap();
        assert_eq!(image_count(&input), 1);
        let bytes = STANDARD
            .decode(image.strip_prefix(PNG_URI).unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (8, 9));
        assert_eq!(*decoded.get_pixel(2, 4), image::Rgb([23, 75, 110]));
    }

    #[test]
    fn malformed_external_and_oversized_inputs_are_rejected() {
        assert_eq!(normalize(b"fake PNG"), Err(INVALID));
        assert_eq!(
            turn_input("describe", Some("https://example.com/image.png")),
            Err(INVALID)
        );
        assert_eq!(
            turn_input("describe", Some("data:image/png;base64,<>")),
            Err(INVALID)
        );
        assert_eq!(normalize(&vec![0; MAX_SOURCE_BYTES + 1]), Err(INVALID));
    }

    #[test]
    fn clear_releases_only_a_matching_session_grant() {
        let selected = select("codex-image-clear-a", "diagram.png", &png()).unwrap();
        let id = selected["id"].as_str().unwrap();
        revoke("codex-image-clear-b", id).unwrap();
        assert!(take("codex-image-clear-a", id).is_ok());

        let selected = select("codex-image-clear-a", "diagram.png", &png()).unwrap();
        let id = selected["id"].as_str().unwrap();
        revoke("codex-image-clear-a", id).unwrap();
        assert_eq!(take("codex-image-clear-a", id), Err(EXPIRED));
    }
}
