//! Vendor-neutral AF region and normalized coordinate types.

/// Axis-aligned rectangle normalized to `[0.0, 1.0]` in the camera output frame
/// (the AF image / embedded full-size JPEG frame), before EXIF orientation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl NormRect {
    /// Returns the `(x, y)` center of the rectangle.
    pub fn center(&self) -> (f32, f32) {
        ((self.x0 + self.x1) * 0.5, (self.y0 + self.y1) * 0.5)
    }

    /// Builds a `NormRect` from center coordinates and dimensions, clamping each edge to `[0.0, 1.0]`.
    pub fn from_center_size(cx: f32, cy: f32, w: f32, h: f32) -> Self {
        let hw = (w * 0.5).max(0.0);
        let hh = (h * 0.5).max(0.0);
        Self {
            x0: (cx - hw).clamp(0.0, 1.0),
            y0: (cy - hh).clamp(0.0, 1.0),
            x1: (cx + hw).clamp(0.0, 1.0),
            y1: (cy + hh).clamp(0.0, 1.0),
        }
    }
}

/// Semantic role of an AF region reported by camera metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfRegionRole {
    /// Primary AF point or region selected by the AF system.
    Primary,
    /// Secondary/active AF point used during autofocus.
    Used,
    /// User-selected or single AF box.
    Selected,
    /// Only used when the metadata format explicitly records focus confirmation for this region.
    InFocus,
    /// Detected face, eye, or AI subject tracking frame.
    Face,
}

/// Spatial precision of an AF region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfPrecision {
    /// Exact pixel rectangle recorded in AF image coordinates.
    Exact,
    /// Approximate rectangle derived from a discrete AF point grid.
    GridApprox,
}

/// Vendor-neutral autofocus region in normalized pre-orientation camera coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct AfRegion {
    pub rect: NormRect,
    pub role: AfRegionRole,
    pub precision: AfPrecision,
    pub label: Option<String>,
}
