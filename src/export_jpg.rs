//! JPEG export pipeline: optional long-edge resize, optional screen sharpen,
//! baseline JPEG encoding (`jpeg-encoder`), EXIF APP1 injection and atomic
//! file writing.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::color::ColorSpace;

/// Long-edge resize target for exported JPEG files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeLongEdge {
    #[default]
    Original,
    Px3840,
    Px2560,
    Px2048,
    Px1920,
    Custom(u32),
}

impl ResizeLongEdge {
    /// Target long edge in pixels, or `None` for the original size.
    pub fn pixels(self) -> Option<u32> {
        match self {
            ResizeLongEdge::Original => None,
            ResizeLongEdge::Px3840 => Some(3840),
            ResizeLongEdge::Px2560 => Some(2560),
            ResizeLongEdge::Px2048 => Some(2048),
            ResizeLongEdge::Px1920 => Some(1920),
            ResizeLongEdge::Custom(n) => Some(n),
        }
    }

    /// Human-readable label for UI display.
    pub fn label(self) -> String {
        match self.pixels() {
            None => "Original".to_string(),
            Some(n) => format!("{n} px"),
        }
    }
}

/// Options for [`encode_rgba_to_jpeg`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportJpgOptions {
    pub quality: u8,
    pub long_edge: ResizeLongEdge,
    pub color_space: ColorSpace,
    pub include_exif: bool,
    pub apply_tone: bool,
    pub sharpen_for_screen: bool,
}

impl Default for ExportJpgOptions {
    fn default() -> Self {
        Self {
            quality: 95,
            long_edge: ResizeLongEdge::Original,
            color_space: ColorSpace::Srgb,
            include_exif: true,
            apply_tone: true,
            sharpen_for_screen: false,
        }
    }
}

const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";

/// Return the payload of the first EXIF APP1 segment of a JPEG stream.
///
/// The payload excludes the 2-byte marker and the 2-byte length. Parsing
/// stops at SOS or EOI. Malformed or truncated input yields `None`.
pub fn extract_exif_app1_from_jpeg(jpeg_bytes: &[u8]) -> Option<Vec<u8>> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    loop {
        // Find the next marker prefix, skipping any 0xFF fill bytes.
        if *jpeg_bytes.get(pos)? != 0xFF {
            return None;
        }
        while *jpeg_bytes.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *jpeg_bytes.get(pos)?;
        pos += 1;
        match marker {
            0xDA | 0xD9 => return None,
            // Standalone markers without a length field (TEM, RSTn, SOI).
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let len_hi = *jpeg_bytes.get(pos)?;
        let len_lo = *jpeg_bytes.get(pos + 1)?;
        let seg_len = ((len_hi as usize) << 8) | len_lo as usize;
        if seg_len < 2 {
            return None;
        }
        let payload_start = pos + 2;
        let payload_end = pos.checked_add(seg_len)?;
        let payload = jpeg_bytes.get(payload_start..payload_end)?;
        if marker == 0xE1 && payload.starts_with(EXIF_HEADER) {
            return Some(payload.to_vec());
        }
        pos = payload_end;
    }
}

/// Insert an APP1 segment with `app1_payload` directly after the SOI marker.
pub fn inject_exif_app1_into_jpeg(
    jpeg_bytes: &[u8],
    app1_payload: &[u8],
) -> Result<Vec<u8>, String> {
    if jpeg_bytes.len() < 2 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return Err("JPEG: missing SOI marker".to_string());
    }
    if app1_payload.len() + 2 > u16::MAX as usize {
        return Err(format!(
            "EXIF APP1 payload too large: {} bytes (max {})",
            app1_payload.len(),
            u16::MAX as usize - 2
        ));
    }
    let seg_len = (app1_payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg_bytes.len() + app1_payload.len() + 4);
    out.extend_from_slice(&jpeg_bytes[..2]);
    out.extend_from_slice(&[0xFF, 0xE1, (seg_len >> 8) as u8, (seg_len & 0xFF) as u8]);
    out.extend_from_slice(app1_payload);
    out.extend_from_slice(&jpeg_bytes[2..]);
    Ok(out)
}

/// Reset the IFD0 `Orientation` tag (`0x0112`, SHORT, count 1) inside an EXIF APP1
/// payload (starting with `Exif\0\0`) to `1` (normal / upright) in place.
///
/// Returns `true` if the tag was located and updated, or `false` if the payload is
/// malformed, truncated, or lacks a standard `Orientation` entry. Never panics.
pub fn normalize_exif_app1_orientation(app1_payload: &mut [u8]) -> bool {
    if app1_payload.len() < 14 || !app1_payload.starts_with(EXIF_HEADER) {
        return false;
    }
    let tiff = &mut app1_payload[EXIF_HEADER.len()..];
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };

    let read_u16 = |buf: &[u8], off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let b = buf.get(off..end)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let read_u32 = |buf: &[u8], off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let b = buf.get(off..end)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };

    if read_u16(tiff, 2) != Some(42) {
        return false;
    }
    let Some(ifd0_off) = read_u32(tiff, 4).map(|v| v as usize) else {
        return false;
    };
    let Some(entry_count) = read_u16(tiff, ifd0_off).map(|v| v as usize) else {
        return false;
    };
    let Some(entries_start) = ifd0_off.checked_add(2) else {
        return false;
    };

    for i in 0..entry_count {
        let Some(entry_off) = i.checked_mul(12).and_then(|o| entries_start.checked_add(o)) else {
            return false;
        };
        let Some(entry_end) = entry_off.checked_add(12) else {
            return false;
        };
        if entry_end > tiff.len() {
            return false;
        }
        let Some(tag) = read_u16(tiff, entry_off) else {
            return false;
        };
        if tag == 0x0112 {
            let field_type = read_u16(tiff, entry_off + 2);
            let count = read_u32(tiff, entry_off + 4);
            if field_type == Some(3) && count == Some(1) {
                let one = if le {
                    1u16.to_le_bytes()
                } else {
                    1u16.to_be_bytes()
                };
                tiff[entry_off + 8] = one[0];
                tiff[entry_off + 9] = one[1];
                return true;
            }
            return false;
        }
    }
    false
}

/// Compute target `(width, height)` after applying `long_edge` without upscaling.
///
/// Preserves aspect ratio using half-up rounding and ensures each output axis is
/// at least 1 px for non-zero inputs.
pub fn compute_export_dimensions(
    width: usize,
    height: usize,
    long_edge: ResizeLongEdge,
) -> (usize, usize) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let Some(max_long_edge) = long_edge.pixels() else {
        return (width, height);
    };
    let max_edge = max_long_edge as usize;
    if max_edge == 0 || width.max(height) <= max_edge {
        return (width, height);
    }
    if width >= height {
        let h = ((height as u128 * max_edge as u128 + width as u128 / 2) / width as u128) as usize;
        (max_edge, h.max(1))
    } else {
        let w = ((width as u128 * max_edge as u128 + height as u128 / 2) / height as u128) as usize;
        (w.max(1), max_edge)
    }
}

fn checked_rgba_len(width: usize, height: usize) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("Invalid image dimensions {width}x{height}"));
    }
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("Image dimensions {width}x{height} overflow"))
}

/// Per-destination-element source weights for an area (box) filter.
/// Each entry is `(first_source_index, weights)`.
fn box_axis_weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let s0 = d as f64 * scale;
            let s1 = ((d + 1) as f64 * scale).min(src as f64);
            let first = (s0.floor() as usize).min(src - 1);
            let last = (s1.ceil() as usize).clamp(first + 1, src);
            let mut weights: Vec<f32> = (first..last)
                .map(|i| {
                    let lo = (i as f64).max(s0);
                    let hi = ((i + 1) as f64).min(s1);
                    (hi - lo).max(0.0) as f32
                })
                .collect();
            let sum: f32 = weights.iter().sum();
            if sum > 0.0 {
                for w in &mut weights {
                    *w /= sum;
                }
            } else if let Some(w) = weights.first_mut() {
                *w = 1.0;
            }
            (first, weights)
        })
        .collect()
}

/// Downscale an RGBA8 image so that its long edge is at most `max_long_edge`.
///
/// Returns a copy with the original size when no downscale is needed or when
/// `max_long_edge == 0`. The aspect ratio is preserved (minimum 1 px per
/// axis). Uses area-weighted box filtering.
pub fn resize_rgba_long_edge(
    rgba: &[u8],
    width: usize,
    height: usize,
    max_long_edge: u32,
) -> Result<(Vec<u8>, usize, usize), String> {
    let expected = checked_rgba_len(width, height)?;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }
    let (new_w, new_h) =
        compute_export_dimensions(width, height, ResizeLongEdge::Custom(max_long_edge));
    if new_w == width && new_h == height {
        return Ok((rgba.to_vec(), width, height));
    }

    let xw = box_axis_weights(width, new_w);
    let yw = box_axis_weights(height, new_h);

    let mut out = vec![0u8; new_w * new_h * 4];
    let mut hrow = vec![0f32; new_w * 4];
    let mut acc = vec![0f32; new_w * 4];

    for (dy, (first_row, row_weights)) in yw.iter().enumerate() {
        acc.iter_mut().for_each(|v| *v = 0.0);
        for (k, &wy) in row_weights.iter().enumerate() {
            let sy = first_row + k;
            let src_row = &rgba[sy * width * 4..(sy + 1) * width * 4];
            // Horizontal resample of one source row.
            for (dx, (first_col, col_weights)) in xw.iter().enumerate() {
                let mut sum = [0f32; 4];
                for (j, &wx) in col_weights.iter().enumerate() {
                    let base = (first_col + j) * 4;
                    for c in 0..4 {
                        sum[c] += src_row[base + c] as f32 * wx;
                    }
                }
                hrow[dx * 4..dx * 4 + 4].copy_from_slice(&sum);
            }
            for (a, h) in acc.iter_mut().zip(hrow.iter()) {
                *a += h * wy;
            }
        }
        let dst_row = &mut out[dy * new_w * 4..(dy + 1) * new_w * 4];
        for (d, a) in dst_row.iter_mut().zip(acc.iter()) {
            *d = a.round().clamp(0.0, 255.0) as u8;
        }
    }

    Ok((out, new_w, new_h))
}

/// Gentle 3x3 unsharp mask for screen viewing, applied in place to RGB8 data.
///
/// Uses a `[1 2 1]` binomial blur, `amount = 0.45` and an edge threshold of
/// `2.0` (differences below the threshold are left untouched). Border pixels
/// are not modified. Images smaller than 3x3 or with a short buffer are left
/// unchanged.
pub fn apply_screen_sharpen_rgb(rgb: &mut [u8], width: usize, height: usize) {
    const AMOUNT: f32 = 0.45;
    const THRESHOLD: f32 = 2.0;
    if width < 3 || height < 3 {
        return;
    }
    let Some(total) = width.checked_mul(height).and_then(|n| n.checked_mul(3)) else {
        return;
    };
    if rgb.len() < total {
        return;
    }
    let src = rgb[..total].to_vec();
    const K: [[f32; 3]; 3] = [[1.0, 2.0, 1.0], [2.0, 4.0, 2.0], [1.0, 2.0, 1.0]];
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            for c in 0..3 {
                let mut blur = 0f32;
                for (ky, krow) in K.iter().enumerate() {
                    for (kx, &kw) in krow.iter().enumerate() {
                        let sx = x + kx - 1;
                        let sy = y + ky - 1;
                        blur += src[(sy * width + sx) * 3 + c] as f32 * kw;
                    }
                }
                blur /= 16.0;
                let idx = (y * width + x) * 3 + c;
                let orig = src[idx] as f32;
                let diff = orig - blur;
                if diff.abs() >= THRESHOLD {
                    rgb[idx] = (orig + AMOUNT * diff).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Encode an RGBA8 image to JPEG bytes according to `options`.
///
/// Alpha is dropped. `exif_app1` (payload including the `Exif\0\0` header) is
/// injected only when `options.include_exif` is true.
pub fn encode_rgba_to_jpeg(
    rgba: &[u8],
    width: usize,
    height: usize,
    options: &ExportJpgOptions,
    exif_app1: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let expected = checked_rgba_len(width, height)?;
    if width > u16::MAX as usize || height > u16::MAX as usize {
        return Err(format!(
            "Image {width}x{height} exceeds JPEG maximum dimension {}",
            u16::MAX
        ));
    }
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }

    let resized;
    let (src, out_w, out_h): (&[u8], usize, usize) = match options.long_edge.pixels() {
        Some(px) if px > 0 && width.max(height) > px as usize => {
            resized = resize_rgba_long_edge(rgba, width, height, px)?;
            (&resized.0, resized.1, resized.2)
        }
        _ => (rgba, width, height),
    };

    let mut rgb = Vec::with_capacity(out_w * out_h * 3);
    for px in src.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    if options.sharpen_for_screen {
        apply_screen_sharpen_rgb(&mut rgb, out_w, out_h);
    }

    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, options.quality.clamp(1, 100))
        .encode(&rgb, out_w as u16, out_h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG encode error: {e}"))?;

    if options.include_exif {
        if let Some(payload) = exif_app1 {
            return inject_exif_app1_into_jpeg(&out, payload);
        }
    }
    Ok(out)
}

/// Encode a pre-oriented, pre-resized, and optionally pre-sharpened RGBA8 buffer
/// directly to JPEG bytes using `jpeg_encoder::ColorType::Rgba` (zero RGBA->RGB copy).
///
/// Alpha is dropped by the encoder. `exif_app1` (payload including the `Exif\0\0`
/// header) is injected only when `include_exif` is true.
pub fn encode_pregraded_rgba_to_jpeg(
    rgba: &[u8],
    width: usize,
    height: usize,
    quality: u8,
    include_exif: bool,
    exif_app1: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let expected = checked_rgba_len(width, height)?;
    if width > u16::MAX as usize || height > u16::MAX as usize {
        return Err(format!(
            "Image {width}x{height} exceeds JPEG maximum dimension {}",
            u16::MAX
        ));
    }
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }

    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100))
        .encode(
            rgba,
            width as u16,
            height as u16,
            jpeg_encoder::ColorType::Rgba,
        )
        .map_err(|e| format!("JPEG encode error: {e}"))?;

    if include_exif {
        if let Some(payload) = exif_app1 {
            return inject_exif_app1_into_jpeg(&out, payload);
        }
    }
    Ok(out)
}

/// Write JPEG bytes to `out_path` atomically (temp file in the same
/// directory, then rename). Parent directories are created when needed.
pub fn write_exported_jpeg(out_path: &Path, jpeg_bytes: &[u8]) -> Result<(), String> {
    let file_name = out_path
        .file_name()
        .ok_or_else(|| format!("Invalid output path '{}'", out_path.display()))?;
    let parent = match out_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;

    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp_path: PathBuf = parent.join(tmp_name);

    let write_result = (|| -> Result<(), String> {
        let mut file = File::create(&tmp_path)
            .map_err(|e| format!("Failed to create '{}': {e}", tmp_path.display()))?;
        file.write_all(jpeg_bytes)
            .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
        file.flush()
            .map_err(|e| format!("Failed to flush '{}': {e}", tmp_path.display()))?;
        Ok(())
    })()
    .and_then(|()| {
        fs::rename(&tmp_path, out_path).map_err(|e| {
            format!(
                "Failed to rename '{}' to '{}': {e}",
                tmp_path.display(),
                out_path.display()
            )
        })
    });

    if write_result.is_err() {
        // Best-effort cleanup of the temp file; the original error is returned.
        fs::remove_file(&tmp_path).ok();
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::JpegDecoder;

    fn gradient_rgba(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                v.push((x * 255 / w.max(1)) as u8);
                v.push((y * 255 / h.max(1)) as u8);
                v.push(128);
                v.push(255);
            }
        }
        v
    }

    fn decode(bytes: &[u8]) -> (usize, usize, Vec<u8>) {
        let mut d = JpegDecoder::new(ZCursor::new(bytes));
        let px = d.decode().unwrap();
        let (w, h) = d.dimensions().unwrap();
        (w, h, px)
    }

    #[test]
    fn resize_enum_pixels_and_labels() {
        assert_eq!(ResizeLongEdge::default(), ResizeLongEdge::Original);
        assert_eq!(ResizeLongEdge::Original.pixels(), None);
        assert_eq!(ResizeLongEdge::Px3840.pixels(), Some(3840));
        assert_eq!(ResizeLongEdge::Px2560.pixels(), Some(2560));
        assert_eq!(ResizeLongEdge::Px2048.pixels(), Some(2048));
        assert_eq!(ResizeLongEdge::Px1920.pixels(), Some(1920));
        assert_eq!(ResizeLongEdge::Custom(1234).pixels(), Some(1234));
        assert_eq!(ResizeLongEdge::Original.label(), "Original");
        assert_eq!(ResizeLongEdge::Px1920.label(), "1920 px");
        assert_eq!(ResizeLongEdge::Custom(777).label(), "777 px");
    }

    #[test]
    fn default_options() {
        let o = ExportJpgOptions::default();
        assert_eq!(o.quality, 95);
        assert_eq!(o.long_edge, ResizeLongEdge::Original);
        assert_eq!(o.color_space, ColorSpace::Srgb);
        assert!(o.include_exif);
        assert!(o.apply_tone);
        assert!(!o.sharpen_for_screen);
    }

    #[test]
    fn encode_decode_roundtrip_solid_color() {
        let (w, h) = (32usize, 24usize);
        let mut rgba = Vec::new();
        for _ in 0..w * h {
            rgba.extend_from_slice(&[200, 100, 50, 255]);
        }
        let jpg = encode_rgba_to_jpeg(&rgba, w, h, &ExportJpgOptions::default(), None).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let (dw, dh, px) = decode(&jpg);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(px.len(), w * h * 3);
        let mid = (h / 2 * w + w / 2) * 3;
        assert!((px[mid] as i32 - 200).abs() <= 6);
        assert!((px[mid + 1] as i32 - 100).abs() <= 6);
        assert!((px[mid + 2] as i32 - 50).abs() <= 6);
    }

    #[test]
    fn encode_with_resize_and_sharpen() {
        let (w, h) = (200usize, 100usize);
        let rgba = gradient_rgba(w, h);
        let opts = ExportJpgOptions {
            long_edge: ResizeLongEdge::Custom(50),
            sharpen_for_screen: true,
            quality: 80,
            ..ExportJpgOptions::default()
        };
        let jpg = encode_rgba_to_jpeg(&rgba, w, h, &opts, None).unwrap();
        let (dw, dh, _) = decode(&jpg);
        assert_eq!((dw, dh), (50, 25));
    }

    #[test]
    fn quality_is_clamped() {
        let rgba = gradient_rgba(16, 16);
        for q in [0u8, 200u8] {
            let opts = ExportJpgOptions {
                quality: q,
                ..ExportJpgOptions::default()
            };
            let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &opts, None).unwrap();
            assert_eq!(decode(&jpg).0, 16);
        }
    }

    #[test]
    fn resize_preserves_aspect_and_no_upscale() {
        let rgba = gradient_rgba(300, 200);
        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 150).unwrap();
        assert_eq!((w, h), (150, 100));
        assert_eq!(out.len(), w * h * 4);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 300).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 1000).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 0).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        // Portrait orientation.
        let rgba = gradient_rgba(200, 300);
        let (_, w, h) = resize_rgba_long_edge(&rgba, 200, 300, 150).unwrap();
        assert_eq!((w, h), (100, 150));

        // Extreme aspect ratio keeps at least 1 px.
        let rgba = gradient_rgba(1000, 2);
        let (out, w, h) = resize_rgba_long_edge(&rgba, 1000, 2, 10).unwrap();
        assert_eq!((w, h), (10, 1));
        assert_eq!(out.len(), 10 * 4);
    }

    #[test]
    fn resize_box_filter_averages() {
        // 4x2 image, left half black, right half white => 2x1 keeps halves.
        let mut rgba = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 0 } else { 255 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (out, w, h) = resize_rgba_long_edge(&rgba, 4, 2, 2).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[..4], &[0, 0, 0, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);

        // Checkerboard averages to mid-gray at 2x downscale.
        let mut rgba = Vec::new();
        for y in 0..2 {
            for x in 0..2 {
                let v = if (x + y) % 2 == 0 { 0 } else { 254 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        // 2x2 -> max edge 1 => 1x1
        let (out, w, h) = resize_rgba_long_edge(&rgba, 2, 2, 1).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(&out[..3], &[127, 127, 127]);
    }

    #[test]
    fn resize_non_integer_ratio_is_stable_for_constant_image() {
        let mut rgba = Vec::new();
        for _ in 0..(97 * 61) {
            rgba.extend_from_slice(&[10, 20, 30, 255]);
        }
        let (out, w, h) = resize_rgba_long_edge(&rgba, 97, 61, 40).unwrap();
        assert_eq!((w, h), (40, 25));
        for px in out.chunks_exact(4) {
            assert_eq!(px, &[10, 20, 30, 255]);
        }
    }

    #[test]
    fn resize_rejects_invalid_input() {
        assert!(resize_rgba_long_edge(&[0; 16], 0, 4, 2).is_err());
        assert!(resize_rgba_long_edge(&[0; 16], 4, 0, 2).is_err());
        assert!(resize_rgba_long_edge(&[0; 15], 2, 2, 1).is_err());
        assert!(resize_rgba_long_edge(&[0; 17], 2, 2, 1).is_err());
    }

    #[test]
    fn sharpen_small_images_do_not_panic_and_are_unchanged() {
        for (w, h) in [(0usize, 0usize), (1, 1), (2, 5), (5, 2), (2, 2)] {
            let mut rgb = vec![17u8; w * h * 3];
            let before = rgb.clone();
            apply_screen_sharpen_rgb(&mut rgb, w, h);
            assert_eq!(rgb, before);
        }
        // Short buffer must not panic.
        let mut rgb = vec![0u8; 5];
        apply_screen_sharpen_rgb(&mut rgb, 10, 10);
        assert_eq!(rgb, vec![0u8; 5]);
    }

    #[test]
    fn sharpen_flat_unchanged_and_edge_enhanced() {
        let (w, h) = (6usize, 5usize);
        let mut flat = vec![100u8; w * h * 3];
        let flat_before = flat.clone();
        apply_screen_sharpen_rgb(&mut flat, w, h);
        assert_eq!(flat, flat_before);

        // Vertical step edge: left 50, right 150.
        let mut rgb = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                let v = if x < 3 { 50 } else { 150 };
                rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let before = rgb.clone();
        apply_screen_sharpen_rgb(&mut rgb, w, h);
        let idx = |x: usize, y: usize| (y * w + x) * 3;
        // Dark side of edge gets darker, bright side brighter.
        assert!(rgb[idx(2, 2)] < before[idx(2, 2)]);
        assert!(rgb[idx(3, 2)] > before[idx(3, 2)]);
        // Border pixels untouched.
        assert_eq!(rgb[idx(0, 0)], before[idx(0, 0)]);
        assert_eq!(rgb[idx(3, 0)], before[idx(3, 0)]);
        assert_eq!(rgb[idx(w - 1, h - 1)], before[idx(w - 1, h - 1)]);
        // Interior pixels away from the edge unchanged.
        assert_eq!(rgb[idx(1, 2)], before[idx(1, 2)]);
        assert_eq!(rgb[idx(4, 2)], before[idx(4, 2)]);
    }

    #[test]
    fn sharpen_below_threshold_is_ignored() {
        let (w, h) = (5usize, 5usize);
        let mut rgb = vec![100u8; w * h * 3];
        // Center differs from the blur by well under 2.0 (1 * 12/16 = 0.75).
        let c = (2 * w + 2) * 3;
        rgb[c] = 101;
        let before = rgb.clone();
        apply_screen_sharpen_rgb(&mut rgb, w, h);
        assert_eq!(rgb, before);
    }

    #[test]
    fn exif_extract_inject_roundtrip() {
        let rgba = gradient_rgba(24, 16);
        let plain =
            encode_rgba_to_jpeg(&rgba, 24, 16, &ExportJpgOptions::default(), None).unwrap();
        assert!(extract_exif_app1_from_jpeg(&plain).is_none());

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(b"II*\0\x08\0\0\0\0\0\0\0");
        let injected = inject_exif_app1_into_jpeg(&plain, &payload).unwrap();
        assert_eq!(&injected[..2], &[0xFF, 0xD8]);
        assert_eq!(&injected[2..4], &[0xFF, 0xE1]);
        let len = ((injected[4] as usize) << 8) | injected[5] as usize;
        assert_eq!(len, payload.len() + 2);
        assert_eq!(injected.len(), plain.len() + payload.len() + 4);
        assert_eq!(&injected[6 + payload.len()..], &plain[2..]);
        assert_eq!(
            extract_exif_app1_from_jpeg(&injected).as_deref(),
            Some(payload.as_slice())
        );
        // Still decodable.
        let (w, h, _) = decode(&injected);
        assert_eq!((w, h), (24, 16));
    }

    #[test]
    fn encode_injects_exif_only_when_enabled() {
        let rgba = gradient_rgba(16, 16);
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&[1, 2, 3, 4]);

        let on = ExportJpgOptions::default();
        let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &on, Some(&payload)).unwrap();
        assert_eq!(extract_exif_app1_from_jpeg(&jpg), Some(payload.clone()));
        assert_eq!(decode(&jpg).0, 16);

        let off = ExportJpgOptions {
            include_exif: false,
            ..ExportJpgOptions::default()
        };
        let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &off, Some(&payload)).unwrap();
        assert!(extract_exif_app1_from_jpeg(&jpg).is_none());
    }

    #[test]
    fn extract_skips_non_exif_app1_and_other_segments() {
        let mut jpg = vec![0xFF, 0xD8];
        // APP0 JFIF-ish segment.
        jpg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x06, b'J', b'F', b'I', b'F']);
        // APP1 XMP-like segment (not Exif).
        jpg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'h', b't', b't', b'p', b':', b'/']);
        // Fill byte before the Exif APP1.
        jpg.push(0xFF);
        jpg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, 9, 9]);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(
            extract_exif_app1_from_jpeg(&jpg),
            Some(vec![b'E', b'x', b'i', b'f', 0, 0, 9, 9])
        );
    }

    #[test]
    fn extract_stops_at_sos_and_eoi() {
        let exif_seg = [0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0];
        let mut after_sos = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02];
        after_sos.extend_from_slice(&exif_seg);
        assert!(extract_exif_app1_from_jpeg(&after_sos).is_none());

        let mut after_eoi = vec![0xFF, 0xD8, 0xFF, 0xD9];
        after_eoi.extend_from_slice(&exif_seg);
        assert!(extract_exif_app1_from_jpeg(&after_eoi).is_none());
    }

    #[test]
    fn extract_handles_malformed_input_without_panic() {
        assert!(extract_exif_app1_from_jpeg(&[]).is_none());
        assert!(extract_exif_app1_from_jpeg(&[0xFF]).is_none());
        assert!(extract_exif_app1_from_jpeg(&[0x00, 0x00, 0x00, 0x00]).is_none());
        // Truncated segment (length claims more than available).
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xE1, 0x01, 0x00, b'E']).is_none());
        // Length < 2.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x01, 0, 0]).is_none());
        // Missing marker prefix.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0x12, 0x34, 0x56]).is_none());
        // Only SOI.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8]).is_none());
        // Trailing 0xFF fill bytes only.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xFF, 0xFF]).is_none());
    }

    #[test]
    fn inject_rejects_invalid_input() {
        assert!(inject_exif_app1_into_jpeg(&[], b"Exif\0\0").is_err());
        assert!(inject_exif_app1_into_jpeg(&[0xFF], b"Exif\0\0").is_err());
        assert!(inject_exif_app1_into_jpeg(&[0x00, 0xD8, 0xFF, 0xD9], b"Exif\0\0").is_err());

        let jpg = [0xFF, 0xD8, 0xFF, 0xD9];
        let too_big = vec![0u8; u16::MAX as usize - 1];
        assert!(inject_exif_app1_into_jpeg(&jpg, &too_big).is_err());
        let max_ok = vec![0u8; u16::MAX as usize - 2];
        let out = inject_exif_app1_into_jpeg(&jpg, &max_ok).unwrap();
        assert_eq!(out[4], 0xFF);
        assert_eq!(out[5], 0xFF);
    }

    #[test]
    fn encode_rejects_invalid_input() {
        let opts = ExportJpgOptions::default();
        assert!(encode_rgba_to_jpeg(&[], 0, 0, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 16], 0, 4, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 16], 4, 0, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 15], 2, 2, &opts, None).is_err());
        let err = encode_rgba_to_jpeg(&[0; 4], 65_536, 1, &opts, None).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        let err = encode_rgba_to_jpeg(&[0; 4], 1, 65_536, &opts, None).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        // Oversized EXIF payload surfaces as an error.
        let rgba = gradient_rgba(8, 8);
        let big = vec![0u8; u16::MAX as usize];
        assert!(encode_rgba_to_jpeg(&rgba, 8, 8, &opts, Some(&big)).is_err());
    }

    #[test]
    fn write_exported_jpeg_creates_parents_and_replaces_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_export_jpg_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let out = dir.join("a").join("b").join("img.jpg");
        write_exported_jpeg(&out, b"first").unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"first");
        write_exported_jpeg(&out, b"second").unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"second");
        // No temp files left behind.
        let leftovers: Vec<_> = fs::read_dir(out.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != "img.jpg")
            .collect();
        assert!(leftovers.is_empty());
        // Path without a file name is rejected.
        assert!(write_exported_jpeg(Path::new("/"), b"x").is_err());
        fs::remove_dir_all(&dir).ok();
    }

    fn build_exif_app1_with_entries(le: bool, entries: &[(u16, u16, u32, [u8; 4])]) -> Vec<u8> {
        let mut payload = b"Exif\0\0".to_vec();
        let push_u16 = |buf: &mut Vec<u8>, v: u16| {
            if le {
                buf.extend_from_slice(&v.to_le_bytes());
            } else {
                buf.extend_from_slice(&v.to_be_bytes());
            }
        };
        let push_u32 = |buf: &mut Vec<u8>, v: u32| {
            if le {
                buf.extend_from_slice(&v.to_le_bytes());
            } else {
                buf.extend_from_slice(&v.to_be_bytes());
            }
        };
        payload.extend_from_slice(if le { b"II" } else { b"MM" });
        push_u16(&mut payload, 42);
        push_u32(&mut payload, 8);
        push_u16(&mut payload, entries.len() as u16);
        for &(tag, ftype, count, val) in entries {
            push_u16(&mut payload, tag);
            push_u16(&mut payload, ftype);
            push_u32(&mut payload, count);
            payload.extend_from_slice(&val);
        }
        push_u32(&mut payload, 0);
        payload
    }

    #[test]
    fn compute_export_dimensions_matches_resize_rules() {
        assert_eq!(
            compute_export_dimensions(8256, 5504, ResizeLongEdge::Original),
            (8256, 5504)
        );
        assert_eq!(
            compute_export_dimensions(8256, 5504, ResizeLongEdge::Px2048),
            (2048, 1365)
        );
        assert_eq!(
            compute_export_dimensions(5504, 8256, ResizeLongEdge::Px2048),
            (1365, 2048)
        );
        assert_eq!(
            compute_export_dimensions(1000, 800, ResizeLongEdge::Px2048),
            (1000, 800)
        );
        assert_eq!(
            compute_export_dimensions(1000, 800, ResizeLongEdge::Custom(0)),
            (1000, 800)
        );
        assert_eq!(
            compute_export_dimensions(1000, 2, ResizeLongEdge::Custom(10)),
            (10, 1)
        );
        assert_eq!(
            compute_export_dimensions(0, 100, ResizeLongEdge::Px1920),
            (0, 100)
        );
    }

    #[test]
    fn normalize_exif_app1_orientation_handles_le_be_and_edge_cases() {
        // Little-endian with Orientation = 6 after another tag
        let mut le_app1 = build_exif_app1_with_entries(
            true,
            &[
                (0x010F, 2, 6, [0, 0, 0, 0]),
                (0x0112, 3, 1, [6, 0, 0, 0]),
                (0x011A, 5, 1, [0, 0, 0, 0]),
            ],
        );
        assert!(normalize_exif_app1_orientation(&mut le_app1));
        // Entry 1 starts at 6 (Exif\0\0) + 8 (TIFF hdr) + 2 (count) + 12 (entry 0) = 28; value at +8 = 36
        assert_eq!(&le_app1[36..38], &1u16.to_le_bytes());

        // Big-endian with Orientation = 8
        let mut be_app1 = build_exif_app1_with_entries(false, &[(0x0112, 3, 1, [0, 8, 0, 0])]);
        assert!(normalize_exif_app1_orientation(&mut be_app1));
        assert_eq!(&be_app1[24..26], &1u16.to_be_bytes());

        // Missing Orientation tag returns false without modifying payload
        let mut no_orient = build_exif_app1_with_entries(true, &[(0x010F, 2, 6, [0, 0, 0, 0])]);
        let before = no_orient.clone();
        assert!(!normalize_exif_app1_orientation(&mut no_orient));
        assert_eq!(no_orient, before);

        // Wrong field_type or count returns false
        let mut wrong_type = build_exif_app1_with_entries(true, &[(0x0112, 4, 1, [6, 0, 0, 0])]);
        assert!(!normalize_exif_app1_orientation(&mut wrong_type));
        let mut wrong_count = build_exif_app1_with_entries(true, &[(0x0112, 3, 2, [6, 0, 0, 0])]);
        assert!(!normalize_exif_app1_orientation(&mut wrong_count));

        // Truncated or malformed inputs never panic and return false
        for len in 0..le_app1.len().min(30) {
            let mut trunc = le_app1[..len].to_vec();
            assert!(!normalize_exif_app1_orientation(&mut trunc));
        }
        let mut bad_hdr = b"NotExfII*\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_hdr));
        let mut bad_endian = b"Exif\0\0XX*\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_endian));
        let mut bad_magic = b"Exif\0\0II\x29\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_magic));
    }

    #[test]
    fn encode_pregraded_rgba_to_jpeg_roundtrip_and_exif() {
        let (w, h) = (32usize, 24usize);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            rgba.extend_from_slice(&[180, 90, 40, 255]);
        }
        let mut app1 = build_exif_app1_with_entries(true, &[(0x0112, 3, 1, [6, 0, 0, 0])]);
        assert!(normalize_exif_app1_orientation(&mut app1));

        let jpg_with_exif =
            encode_pregraded_rgba_to_jpeg(&rgba, w, h, 95, true, Some(&app1)).unwrap();
        assert_eq!(extract_exif_app1_from_jpeg(&jpg_with_exif), Some(app1.clone()));
        let (dw, dh, px) = decode(&jpg_with_exif);
        assert_eq!((dw, dh), (w, h));
        let mid = (h / 2 * w + w / 2) * 3;
        assert!((px[mid] as i32 - 180).abs() <= 6);
        assert!((px[mid + 1] as i32 - 90).abs() <= 6);
        assert!((px[mid + 2] as i32 - 40).abs() <= 6);

        let jpg_no_exif =
            encode_pregraded_rgba_to_jpeg(&rgba, w, h, 95, false, Some(&app1)).unwrap();
        assert!(extract_exif_app1_from_jpeg(&jpg_no_exif).is_none());

        // Rejects invalid dimensions and mismatched buffer lengths
        assert!(encode_pregraded_rgba_to_jpeg(&[], 0, 0, 90, false, None).is_err());
        assert!(encode_pregraded_rgba_to_jpeg(&[0; 15], 2, 2, 90, false, None).is_err());
        assert!(encode_pregraded_rgba_to_jpeg(&[0; 4], 65_536, 1, 90, false, None).is_err());
    }
}
