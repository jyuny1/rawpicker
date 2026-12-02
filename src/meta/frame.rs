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
/// Verified for D300S that rawler crop (`crop_area` order left, top, right, bottom;
/// `4352 - 15 - 49 = 4288`, `2868 - 10 - 10 = 2848`) equals the embedded JPEG frame `4288x2848`,
/// and for Z8 both are `8256x5504`.
pub fn af_box_to_norm(ab: &AfBox) -> Option<NormRect> {
    if ab.af_image_w == 0 || ab.af_image_h == 0 || ab.w == 0 || ab.h == 0 {
        return None;
    }
    let fw = ab.af_image_w as f32;
    let fh = ab.af_image_h as f32;
    Some(NormRect::from_center_size(
        ab.x as f32 / fw,
        ab.y as f32 / fh,
        ab.w as f32 / fw,
        ab.h as f32 / fh,
    ))
}
