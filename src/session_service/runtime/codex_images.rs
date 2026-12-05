//! One-turn image attachments for desktop-owned Codex sessions. The desktop
//! receives small previews and grant IDs. The model inputs stay here until use.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{codecs::jpeg::JpegEncoder, DynamicImage, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Cursor,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENCODED_SOURCE_BYTES: usize = MAX_SOURCE_BYTES.div_ceil(3) * 4;
const COMPOSER_PREVIEW_BOUND: u32 = 152;
const MAX_TEXT_CHARS: usize = 16_000;
const MAX_IMAGE_BYTES: usize = 96 * 1024;
const MAX_WIRE_IMAGE_BYTES: usize = 128 * 1024 + 32;
const MAX_IMAGES: usize = 4;
const JPEG_URI: &str = "data:image/jpeg;base64,";
const PNG_URI: &str = "data:image/png;base64,";
const INVALID: &str = "CODEX_IMAGE_INVALID";
const EXPIRED: &str = "CODEX_IMAGE_SELECTION_EXPIRED";
pub(crate) const UNSUPPORTED: &str = "CODEX_IMAGE_INPUT_UNSUPPORTED";
const TTL: Duration = Duration::from_secs(15 * 60);

struct Grant {
    session: String,
    expires: Instant,
    data: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct DraftImage {
    name: String,
    pub(crate) data: String,
}

pub(crate) fn read_draft(encrypted: &str) -> Result<DraftImage, &'static str> {
    let plaintext = crate::store::credentials::unprotect_secret_for_current_user(encrypted)
        .map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")?;
    serde_json::from_str(&plaintext).map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")
}

pub(crate) fn save_draft(grant: &Value, data: String) -> Result<String, &'static str> {
    let image = DraftImage {
        name: grant["name"].as_str().ok_or(INVALID)?.into(),
        data,
    };
    let plaintext = serde_json::to_string(&image).map_err(|_| INVALID)?;
    crate::store::credentials::protect_secret_for_current_user(&plaintext)
        .map_err(|_| "CODEX_IMAGE_DRAFT_UNAVAILABLE")
}

pub(crate) fn draft_receipt(id: &str, draft: DraftImage) -> Result<Value, &'static str> {
    let encoded = draft
        .data
        .strip_prefix(PNG_URI)
        .or_else(|| draft.data.strip_prefix(JPEG_URI))
        .ok_or(INVALID)?;
    if draft.data.len() > MAX_WIRE_IMAGE_BYTES {
        return Err(INVALID);
    }
    let (decoded, _) = decode(&STANDARD.decode(encoded).map_err(|_| INVALID)?)?;
    preview_receipt(id, &draft.name, &decoded)
}

fn preview_receipt(id: &str, name: &str, decoded: &DynamicImage) -> Result<Value, &'static str> {
    let preview = DynamicImage::ImageRgba8(thumbnail(decoded, COMPOSER_PREVIEW_BOUND).to_rgba8());
    let preview_url = format!("{PNG_URI}{}", STANDARD.encode(encode_png(&preview)?));
    Ok(json!({"id":id,"name":name,"preview_url":preview_url}))
}

static GRANTS: OnceLock<Mutex<HashMap<String, Grant>>> = OnceLock::new();

pub(crate) fn select_file(
    session: &str,
    workspace: &Path,
    path: &Path,
) -> Result<Value, &'static str> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control))
        .ok_or(INVALID)?;
    let bytes = super::read_selected_image(workspace, path, MAX_SOURCE_BYTES)?;
    let (decoded, format) = decode(&bytes)?;
    issue_grant(session, name, &decoded, format)
}

pub(crate) fn paste(session: &str, encoded: &str) -> Result<Value, &'static str> {
    if encoded.is_empty() || encoded.len() > MAX_ENCODED_SOURCE_BYTES {
        return Err(INVALID);
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| INVALID)?;
    let (decoded, format) = decode(&bytes)?;
    let name = match format {
        ImageFormat::Png => "截图.png",
        ImageFormat::Jpeg => "截图.jpg",
        _ => return Err(INVALID),
    };
    issue_grant(session, name, &decoded, format)
}

pub(crate) fn restore(session: &str, data: &str) -> Result<Value, &'static str> {
    let encoded = data
        .strip_prefix(PNG_URI)
        .or_else(|| data.strip_prefix(JPEG_URI))
        .ok_or(INVALID)?;
    paste(session, encoded)
}

pub(crate) fn definite_rejection(status: Option<u16>, error: &Value) -> bool {
    if status.is_some_and(|status| !matches!(status, 400 | 415 | 422)) {
        return false;
    }
    let error = &error["error"];
    match error["code"].as_str() {
        Some(
            "image_input_not_supported"
            | "unsupported_image_modality"
            | "himind_image_input_unsupported",
        ) => true,
        Some("unsupported_modality") => matches!(
            error["message"]
                .as_str()
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some(
                "this model does not support image input."
                    | "image input is not supported."
                    | "unsupported input modality: image"
            )
        ),
        _ => false,
    }
}

fn issue_grant(
    session: &str,
    name: &str,
    decoded: &DynamicImage,
    format: ImageFormat,
) -> Result<Value, &'static str> {
    let data = normalize(decoded, format)?;
    let id = super::claude_wire::session_uuid().map_err(|_| INVALID)?;
    let receipt = preview_receipt(&id, name, decoded)?;
    let mut all = GRANTS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| INVALID)?;
    let now = Instant::now();
    all.retain(|_, grant| grant.expires > now);
    if all.len() >= 32 {
        return Err("CODEX_IMAGE_SELECTION_LIMIT");
    }
    all.insert(
        id.clone(),
        Grant {
            session: session.into(),
            expires: now + TTL,
            data,
        },
    );
    Ok(receipt)
}

pub(crate) fn take(session: &str, id: &str) -> Result<String, &'static str> {
    let mut all = GRANTS.get().ok_or(EXPIRED)?.lock().map_err(|_| EXPIRED)?;
    let grant = all.get(id).ok_or(EXPIRED)?;
    if grant.session != session || grant.expires <= Instant::now() {
        return Err(EXPIRED);
    }
    all.remove(id).map(|grant| grant.data).ok_or(EXPIRED)
}

pub(crate) fn snapshot_for_queue(session: &str, id: &str) -> Result<String, &'static str> {
    let all = GRANTS.get().ok_or(EXPIRED)?.lock().map_err(|_| EXPIRED)?;
    let grant = all
        .get(id)
        .filter(|grant| grant.session == session && grant.expires > Instant::now())
        .ok_or(EXPIRED)?;
    Ok(grant.data.clone())
}

pub(crate) fn pack(images: &[String]) -> Result<String, &'static str> {
    match images {
        [image] => Ok(image.clone()),
        [_, _, ..] if images.len() <= MAX_IMAGES => {
            serde_json::to_string(images).map_err(|_| INVALID)
        }
        _ => Err(INVALID),
    }
}

pub(crate) fn unpack(payload: &str) -> Result<Vec<String>, &'static str> {
    if payload.len() > MAX_IMAGES * (MAX_WIRE_IMAGE_BYTES + 3) + 2 {
        return Err(INVALID);
    }
    if payload.starts_with('[') {
        let images: Vec<String> = serde_json::from_str(payload).map_err(|_| INVALID)?;
        if !(2..=MAX_IMAGES).contains(&images.len()) {
            return Err(INVALID);
        }
        Ok(images)
    } else {
        Ok(vec![payload.to_owned()])
    }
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

pub(crate) fn has_active_draft(session: &str) -> Result<bool, &'static str> {
    let Some(all) = GRANTS.get() else {
        return Ok(false);
    };
    let all = all.lock().map_err(|_| INVALID)?;
    let now = Instant::now();
    Ok(all
        .values()
        .any(|grant| grant.session == session && grant.expires > now))
}

fn decode(bytes: &[u8]) -> Result<(DynamicImage, ImageFormat), &'static str> {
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
    Ok((reader.decode().map_err(|_| INVALID)?, format))
}

fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, &'static str> {
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|_| INVALID)?;
    Ok(output.into_inner())
}

fn normalize(decoded: &DynamicImage, format: ImageFormat) -> Result<String, &'static str> {
    if format == ImageFormat::Png {
        let png = encode_png(&thumbnail(decoded, 1280))?;
        if png.len() <= MAX_IMAGE_BYTES {
            return Ok(format!("{PNG_URI}{}", STANDARD.encode(png)));
        }
    }
    for (bound, quality) in [(1280, 86), (1024, 78), (768, 70), (512, 65)] {
        let image = thumbnail(decoded, bound).to_rgb8();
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

pub(crate) fn turn_input(content: &str, images: &[String]) -> Result<Value, &'static str> {
    let mut parts = vec![json!({"type":"text","text":content,"text_elements":[]})];
    if images.len() > MAX_IMAGES {
        return Err(INVALID);
    }
    if !images.is_empty() && content.chars().count() > MAX_TEXT_CHARS {
        return Err("CODEX_IMAGE_MESSAGE_TOO_LONG");
    }
    for image in images {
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
        .min(MAX_IMAGES) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([23, 75, 110]),
        ));
        encode_png(&image).unwrap()
    }

    #[test]
    fn pasted_pixels_are_bound_to_one_session_and_consumed_once() {
        let selected = paste("codex-image-test-a", &STANDARD.encode(png(8, 9))).unwrap();
        assert_eq!(selected.as_object().unwrap().len(), 3);
        assert_eq!(selected["name"], "截图.png");
        let id = selected["id"].as_str().unwrap();
        assert_eq!(take("codex-image-test-b", id), Err(EXPIRED));
        let image = take("codex-image-test-a", id).unwrap();
        assert_eq!(take("codex-image-test-a", id), Err(EXPIRED));
        let input = turn_input("describe", std::slice::from_ref(&image)).unwrap();
        assert_eq!(image_count(&input), 1);
        let bytes = STANDARD
            .decode(image.strip_prefix(PNG_URI).unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (8, 9));
        assert_eq!(*decoded.get_pixel(2, 4), image::Rgb([23, 75, 110]));
    }

    #[test]
    fn selected_images_share_a_session_without_revoking_each_other() {
        let session = "codex-image-multiple";
        let first = paste(session, &STANDARD.encode(png(7, 8))).unwrap();
        let second = paste(session, &STANDARD.encode(png(10, 11))).unwrap();
        let first_id = first["id"].as_str().unwrap();
        let second_id = second["id"].as_str().unwrap();
        assert_eq!(snapshot_for_queue("other-session", first_id), Err(EXPIRED));
        let images = [first_id, second_id].map(|id| snapshot_for_queue(session, id).unwrap());
        let bundle = pack(&images).unwrap();
        assert_eq!(unpack(&bundle).unwrap(), images);
        let input = turn_input("describe both", &images).unwrap();
        assert_eq!(image_count(&input), 2);
        assert_eq!(input[1]["url"], images[0]);
        assert_eq!(input[2]["url"], images[1]);
        revoke(session, first_id).unwrap();
        assert_eq!(snapshot_for_queue(session, first_id), Err(EXPIRED));
        assert_eq!(take(session, second_id).unwrap(), images[1]);
    }

    #[test]
    fn malformed_external_and_oversized_inputs_are_rejected() {
        assert_eq!(paste("codex-image-invalid", "<bad base64>"), Err(INVALID));
        assert_eq!(
            paste("codex-image-invalid", &STANDARD.encode(b"fake PNG")),
            Err(INVALID)
        );
        for len in [MAX_ENCODED_SOURCE_BYTES, MAX_ENCODED_SOURCE_BYTES + 1] {
            // The first length fits the text limit but decodes to more than 8 MiB.
            assert_eq!(paste("codex-image-invalid", &"A".repeat(len)), Err(INVALID));
        }
        assert_eq!(
            turn_input("describe", &["https://example.com/image.png".to_owned()]),
            Err(INVALID)
        );
        assert_eq!(
            turn_input("describe", &["data:image/png;base64,<>".to_owned()]),
            Err(INVALID)
        );
    }

    #[test]
    fn receipt_preview_contains_only_thumbnail_pixels() {
        let selected = paste("codex-image-preview", &STANDARD.encode(png(400, 200))).unwrap();
        let preview = selected["preview_url"].as_str().unwrap();
        let bytes = STANDARD
            .decode(preview.strip_prefix(PNG_URI).unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(
            decoded.dimensions(),
            (COMPOSER_PREVIEW_BOUND, COMPOSER_PREVIEW_BOUND / 2)
        );
        assert_eq!(*decoded.get_pixel(75, 37), image::Rgba([23, 75, 110, 255]));
        let image = take("codex-image-preview", selected["id"].as_str().unwrap()).unwrap();
        let full = STANDARD
            .decode(image.strip_prefix(PNG_URI).unwrap())
            .unwrap();
        let decoded = image::load_from_memory(&full).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (400, 200));
    }

    #[cfg(windows)]
    #[test]
    fn encrypted_draft_restores_original_identity_and_wire_image_after_revoke() {
        let session = "codex-image-durable";
        let grant = paste(session, &STANDARD.encode(png(200, 100))).unwrap();
        let id = grant["id"].as_str().unwrap();
        let data = snapshot_for_queue(session, id).unwrap();
        let encrypted = save_draft(&grant, data.clone()).unwrap();
        assert!(!encrypted.contains(&data));
        revoke(session, id).unwrap();
        assert_eq!(snapshot_for_queue(session, id), Err(EXPIRED));
        let draft = read_draft(&encrypted).unwrap();
        assert_eq!(draft.data, data);
        let receipt = draft_receipt(id, draft).unwrap();
        assert_eq!(receipt["id"], grant["id"]);
        assert_eq!(receipt["name"], grant["name"]);
        assert!(receipt["preview_url"]
            .as_str()
            .unwrap()
            .starts_with(PNG_URI));
        assert!(receipt.get("data").is_none());
    }

    #[test]
    fn invalid_paste_keeps_existing_grant_available() {
        let session = "codex-image-replace";
        let source = STANDARD.encode(png(8, 9));
        let first = paste(session, &source).unwrap();
        assert_eq!(paste(session, "invalid"), Err(INVALID));
        assert!(take(session, first["id"].as_str().unwrap()).is_ok());
    }

    #[test]
    fn clear_releases_only_a_matching_session_grant() {
        let source = STANDARD.encode(png(8, 9));
        let selected = paste("codex-image-clear-a", &source).unwrap();
        let id = selected["id"].as_str().unwrap();
        revoke("codex-image-clear-b", id).unwrap();
        assert!(take("codex-image-clear-a", id).is_ok());

        let selected = paste("codex-image-clear-a", &source).unwrap();
        let id = selected["id"].as_str().unwrap();
        revoke("codex-image-clear-a", id).unwrap();
        assert_eq!(take("codex-image-clear-a", id), Err(EXPIRED));
    }
}
