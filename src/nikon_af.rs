//! Deprecated shim; use [`crate::meta`] instead.
//!
//! All public types and functions previously defined in `nikon_af` are
//! re-exported from [`crate::meta`] to preserve existing import paths.
//! Not marked #[deprecated] yet to avoid warnings until the GUI migrates; will be removed in the final migration step.

pub use crate::meta::{
    extract_largest_jpeg, extract_thumbnail_jpeg_from_bytes, extract_thumbnail_jpeg_from_file,
    parse_nikon_metadata, select_thumbnail_jpeg_candidate, AfAreaMode, AfBox, FocusMode,
    FocusResult, NikonExifSummary,
};
