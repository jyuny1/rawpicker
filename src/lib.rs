//! Pure-CPU reference implementation of the v1 Bayer green-channel sharpness
//! pipeline and synthetic validation harness.

pub mod black_level_fix;
pub mod cache_policy;
pub mod color;
pub mod cube_lut;
pub mod dcp;
pub mod dcp_library;
pub mod decode;
pub mod export_jpg;
pub mod focus;
pub mod focus_gpu;
pub mod focus_overlay;
pub mod gdrive;
pub mod gpu_raw;
pub mod meta;
pub mod move_picked;
pub mod nef_writer;
pub mod optics;
pub mod prefs;
pub mod sharpness;
pub mod synth;
pub mod triage;
pub mod viewer;
pub mod wb;
