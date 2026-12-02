//! Coordinate-frame conversion helpers between AF metadata and pixel frames.

use crate::meta::model::NormRect;
use crate::meta::nikon::AfBox;

/// Converts a normalized rectangle into pixel `(x0, y0, x1, y1)` coordinates for a frame of size
/// `(frame_w, frame_h)`.
pub fn norm_to_pixels(rect: &NormRect, frame_w: f32, frame_h: f32) -> (f32, f32, f32, f32) {
    (
        rect.x0 * frame_w,
        rect.y0 * frame_h,
        rect.x1 * frame_w,
        rect.y1 * frame_h,
    )
}

/// Converts a Nikon `AfBox` (where `x`, `y` represent the center in `af_image_w x af_image_h`
/// coordinates) into a normalized [`NormRect`].
///
/// The returned rectangle is not clamped, to preserve exact camera geometry; callers clip when
/// drawing.
///
/// Verified for D300S that rawler crop (`crop_area` order left, top, right, bottom;
/// `4352 - 15 - 49 = 4288`, `2868 - 10 - 10 = 2848`) equals the embedded JPEG frame `4288x2848`,
/// and for Z8 both are `8256x5504`.
pub fn af_box_to_norm(ab: &AfBox) -> Option<NormRect> {
    if ab.af_image_w == 0 || ab.af_image_h == 0 || ab.w == 0 || ab.h == 0 {
        return None;
    }
    let fw = ab.af_image_w as f32;
    let fh = ab.af_image_h as f32;
    let cx = ab.x as f32 / fw;
    let cy = ab.y as f32 / fh;
    let hw = (ab.w as f32 / fw) * 0.5;
    let hh = (ab.h as f32 / fh) * 0.5;
    Some(NormRect {
        x0: cx - hw,
        y0: cy - hh,
        x1: cx + hw,
        y1: cy + hh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_af_box_to_norm_unclamped() {
        let ab = AfBox {
            x: 0,
            y: 50,
            w: 20,
            h: 20,
            af_image_w: 100,
            af_image_h: 100,
        };
        let rect = af_box_to_norm(&ab).expect("valid AfBox");
        assert!(rect.x0 < 0.0, "expected x0 < 0, got {}", rect.x0);
        assert!((rect.x0 - (-0.1)).abs() < 1e-6);
        assert!((rect.x1 - 0.1).abs() < 1e-6);
        assert!((rect.center().0 - 0.0).abs() < 1e-6);
    }
}
