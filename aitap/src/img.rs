//! Pure-Rust image utilities for the photo path — the Rust replacement for the
//! embedded python `imgops.py` calls the old cloudeye/shotcmd pipeline made
//! (`python3 -c "import imgops; imgops.make_jpeg(...)"`).
//!
//! One pipeline for everything that needs pixels: screenshot → JPEG for AI
//! vision, crops for zoom questions, downscales for transport budgets.

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::DynamicImage;
use std::path::Path;

/// Detect the MIME type from magic bytes. None = unknown format.
pub fn detect_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.starts_with(b"GIF8") {
        Some("image/gif")
    } else if data.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

/// (width, height) without a full decode where possible. Falls back to
/// decoding the image when the container size is not in the header.
pub fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if let Some(dim) = header_dimensions(data) {
        return Some(dim);
    }
    load(data).ok().map(|img| (img.width(), img.height()))
}

fn header_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    // PNG: IHDR at fixed offset (8 sig + 4 len + 4 type, then 4+4).
    if data.len() >= 24 && data.starts_with(&[0x89, b'P', b'N', b'G']) {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return Some((w, h));
    }
    // JPEG: scan segment markers for SOFn.
    if data.len() > 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2;
        while i + 9 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
                let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
                let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
                return Some((w, h));
            }
            let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            i += 2 + len;
        }
    }
    None
}

/// Decode any supported image into a DynamicImage.
pub fn load(data: &[u8]) -> Result<DynamicImage, String> {
    let cursor = std::io::Cursor::new(data);
    image::load_from_memory_with_format(
        cursor.into_inner(),
        guess_format(data).ok_or("unsupported image format")?,
    )
    .map_err(|e| e.to_string())
}

fn guess_format(data: &[u8]) -> Option<image::ImageFormat> {
    match detect_mime(data)? {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" => Some(image::ImageFormat::Jpeg),
        "image/webp" => Some(image::ImageFormat::WebP),
        "image/gif" => Some(image::ImageFormat::Gif),
        "image/bmp" => Some(image::ImageFormat::Bmp),
        _ => None,
    }
}

/// Encode to JPEG with the given quality (1-100).
pub fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(64 * 1024);
    let rgb = img.to_rgb8();
    let enc = JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    rgb.write_with_encoder(enc)
        .map_err(|e| format!("jpeg encode failed: {}", e))?;
    Ok(out)
}

/// Convert any supported image to JPEG, downscaling so the longest edge is
/// at most `max_dim` (0 = keep size). This is `imgops.make_jpeg` + the zoom
/// resample in one Rust call.
pub fn to_jpeg(data: &[u8], max_dim: u32, quality: u8) -> Result<Vec<u8>, String> {
    let img = load(data)?;
    let converted = if max_dim > 0 && img.width().max(img.height()) > max_dim {
        let scale = max_dim as f32 / img.width().max(img.height()) as f32;
        let w = ((img.width() as f32 * scale).round() as u32).max(1);
        let h = ((img.height() as f32 * scale).round() as u32).max(1);
        img.resize_exact(w, h, FilterType::Triangle)
    } else {
        img
    };
    encode_jpeg(&converted, quality)
}

/// Crop a region (x, y, w, h) and optionally rescale by `scale` (0 = none).
/// Replaces the ffmpeg crop+2x step the old eye pipeline used for zooms.
pub fn crop(data: &[u8], x: u32, y: u32, w: u32, h: u32, scale: u32, quality: u8) -> Result<Vec<u8>, String> {
    let img = load(data)?;
    let (iw, ih) = (img.width(), img.height());
    let x = x.min(iw.saturating_sub(1));
    let y = y.min(ih.saturating_sub(1));
    let w = w.min(iw - x);
    let h = h.min(ih - y);
    let cropped = img.crop_imm(x, y, w, h);
    let out = if scale > 1 {
        cropped.resize_exact(w * scale, h * scale, FilterType::Triangle)
    } else {
        cropped
    };
    encode_jpeg(&out, quality)
}

/// Resize preserving aspect ratio so the longest edge is `max_dim`.
pub fn shrink(data: &[u8], max_dim: u32, quality: u8) -> Result<Vec<u8>, String> {
    to_jpeg(data, max_dim, quality)
}

/// Write bytes to a path, refusing symlink targets (same discipline as the
/// savefile layer).
pub fn write_file(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            return Err("target is a symlink".to_string());
        }
    }
    std::fs::write(path, data).map_err(|e| e.to_string())
}

/// Build a small gradient PNG (used by selftests and smoke checks).
pub fn make_png_gradient(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png encode cannot fail");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let dyn_img = DynamicImage::ImageRgb8(img);
        let mut out = Vec::new();
        dyn_img
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn mime_detection() {
        assert_eq!(detect_mime(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
        assert_eq!(detect_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(detect_mime(b"GIF89a"), Some("image/gif"));
        assert_eq!(detect_mime(b"RIFFxxxxWEBPVP8 "), Some("image/webp"));
        assert_eq!(detect_mime(b"hello"), None);
    }

    #[test]
    fn png_header_dimensions() {
        let png = tiny_png(320, 240);
        assert_eq!(dimensions(&png), Some((320, 240)));
    }

    #[test]
    fn jpeg_conversion_and_downscale() {
        let png = tiny_png(320, 240);
        let jpeg = to_jpeg(&png, 0, 80).unwrap();
        assert_eq!(&jpeg[..3], &[0xFF, 0xD8, 0xFF]);
        assert_eq!(dimensions(&jpeg), Some((320, 240)));
        let small = to_jpeg(&png, 100, 80).unwrap();
        let (w, h) = dimensions(&small).unwrap();
        assert_eq!(w.max(h), 100);
        assert_eq!(h, 75, "aspect preserved: 240*100/320");
    }

    #[test]
    fn crop_and_scale() {
        let png = tiny_png(200, 200);
        let out = crop(&png, 50, 50, 100, 100, 2, 85).unwrap();
        assert_eq!(dimensions(&out), Some((200, 200)));
        // crop clamps to image bounds
        let out = crop(&png, 150, 150, 100, 100, 0, 85).unwrap();
        assert_eq!(dimensions(&out), Some((50, 50)));
    }
}
