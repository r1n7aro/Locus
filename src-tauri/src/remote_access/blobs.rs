//! Binary previews for paired devices.
//!
//! Commands hand images and media to the desktop UI through the binary cache
//! (`http://locus-binary.localhost/blob/{uuid}`), so the bytes never travel in
//! a JSON reply. Devices fetch the same blobs over HTTPS
//! (`/remote/v1/blob/{uuid}`, device token required); the app maps the URL
//! scheme onto that route.

use crate::binary_cache::{BinaryCache, BlobRead, ByteRange};

// The Android scheme handler buffers a response and has a 30 second deadline.
// Its same-origin page proxy preserves queries, but not Range headers.
// Keep in sync with src/mobile/media.ts.
const PART_BYTES: usize = 512 * 1024;

pub fn part(cache: &BinaryCache, id: &str, index: usize) -> Option<(Vec<u8>, String)> {
    let first = index.checked_mul(PART_BYTES)?;
    let last = first.checked_add(PART_BYTES - 1)?;
    let range = ByteRange::parse(&format!("bytes={first}-{last}"))?;
    match cache.read(id, Some(range))? {
        BlobRead::Part { bytes, mime, .. } => Some((bytes, mime)),
        _ => None,
    }
}

/// Only decode a still frame. The original (including transparency, animation
/// and exact pixels) is always available separately for inspection.
pub fn poster(bytes: &[u8], mime: &str) -> Option<Vec<u8>> {
    use image::{codecs::jpeg::JpegEncoder, ImageFormat, ImageReader, Limits};
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    };
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let mut thumb = image.thumbnail(960.min(image.width()), 960.min(image.height())).to_rgba8();
    // Composite transparent pixels on a neutral background for JPEG.
    for pixel in thumb.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 128 * (255 - alpha)) / 255) as u8;
        }
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 83)
        .encode_image(&image::DynamicImage::ImageRgba8(thumb).into_rgb8()).ok()?;
    Some(jpeg)
}

/// Blob ids are UUIDs (`BinaryCache::insert`); anything else is not looked up.
pub fn is_blob_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Content type a blob is served with. Devices only embed media; any other
/// type is sent as an opaque download so it can never render as a page.
pub fn served_mime(mime: &str) -> &str {
    let essence = mime.split(';').next().unwrap_or("").trim();
    let media = ["image/", "audio/", "video/"].iter().any(|prefix| essence.starts_with(prefix));
    // SVG can carry script: inert in <img>, and the sandbox CSP every blob
    // response carries keeps it inert when opened directly.
    if media || essence == "application/pdf" {
        mime
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_reassemble_exactly_and_reject_invalid_offsets() {
        let cache = BinaryCache::new();
        let original = vec![7; PART_BYTES + 37];
        let id = cache.insert(original.clone(), "video/mp4".into());
        let (mut bytes, mime) = part(&cache, &id, 0).unwrap();
        assert_eq!(bytes.len(), PART_BYTES);
        assert_eq!(mime, "video/mp4");
        bytes.extend(part(&cache, &id, 1).unwrap().0);
        assert_eq!(bytes, original);
        assert!(part(&cache, &id, 2).is_none());
        assert!(part(&cache, &id, usize::MAX).is_none());
        cache.release(&id);
        assert!(part(&cache, &id, 0).is_none());
    }

    #[test]
    fn poster_is_bounded_and_skips_unknown_or_invalid_content() {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(1920, 1080).write_to(&mut buf, image::ImageFormat::Png).unwrap();
        let jpeg = poster(buf.get_ref(), "image/png").unwrap();
        let preview = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((preview.width(), preview.height()), (960, 540));
        assert!(poster(buf.get_ref(), "image/svg+xml").is_none());
        assert!(poster(b"broken", "image/gif").is_none());
    }

    #[test]
    fn blob_ids_are_uuids_only() {
        assert!(is_blob_id("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!is_blob_id("0f8fad5b-d9cb-469f-a165-70867728950"));
        assert!(!is_blob_id("../../../../etc/passwd-aaaaaaaaaaaaaaaa"));
        assert!(!is_blob_id("0f8fad5b_d9cb_469f_a165_70867728950e"));
        assert!(!is_blob_id(""));
    }

    #[test]
    fn only_media_keeps_its_type() {
        assert_eq!(served_mime("image/png"), "image/png");
        assert_eq!(served_mime("video/mp4"), "video/mp4");
        assert_eq!(served_mime("application/pdf"), "application/pdf");
        assert_eq!(served_mime("text/html"), "application/octet-stream");
        assert_eq!(served_mime("application/javascript"), "application/octet-stream");
    }
}
