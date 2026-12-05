//! Layered RAW metadata, preview, and AF decoding modules.
//!
//! The module hierarchy separates parsing concerns by format layer:
//! - [`tiff`]: generic TIFF/IFD container reader with endianness, bounds, and cycle checks.
//! - [`exif`]: standard EXIF IFD tag parsing.
//! - [`preview`]: embedded JPEG preview and thumbnail extraction across IFD chains.
//! - [`nikon`]: Nikon Type-3 MakerNote parsing and public Nikon metadata types.
//! - [`nikon::afinfo2`]: Nikon AFInfo2 decoders dispatched by `AFInfo2` version
//!   (`b"0400"`, legacy `0100`/`0101`, etc.) rather than by camera model.
//! - [`quirks`]: Per-model camera behavior flags.

pub mod af_policy;
pub mod canon;
pub mod cr3;
pub mod exif;
pub mod frame;
pub mod model;
pub mod nikon;
pub mod olympus;
pub mod preview;
pub mod quirks;
pub mod sony;
pub mod tiff;

pub use af_policy::{resolve_af_overlay_plan, AfOverlayPlan};
pub use exif::parse_nikon_metadata;
pub use frame::{af_box_to_norm, norm_to_pixels};
pub use model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
pub use nikon::af_grids::{grid_for_model, point51_label, point51_rect, AfGridId};
pub use nikon::afinfo2::{area_mode_legacy, area_mode_v0400, AfAreaMode};
pub use nikon::{AfBox, FocusMode, FocusResult, NikonExifSummary};
pub type RawExifSummary = NikonExifSummary;
pub use quirks::{
    caps_for, caps_for_vendor_model, vendor_from_make, AfHardwareClass, CameraCaps, Vendor,
};
pub use preview::{
    extract_largest_jpeg, extract_thumbnail_and_metadata_from_file,
    extract_thumbnail_jpeg_from_bytes, extract_thumbnail_jpeg_from_file,
    select_thumbnail_jpeg_candidate, ThumbnailWithMeta,
};

#[cfg(test)]
pub(crate) mod test_util {
    use crate::meta::exif::{
        TAG_EXPOSURE_TIME, TAG_FOCAL_LENGTH, TAG_F_NUMBER, TAG_ISO, TAG_LENS_MODEL,
        TAG_MAKER_NOTE, TAG_MODEL,
    };
    use crate::meta::nikon::{TAG_MN_AF_INFO_2, TAG_MN_FOCUS_MODE};
    use crate::meta::tiff::{
        TAG_EXIF_IFD, TAG_JPEG_INTERCHANGE_FORMAT, TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
        TAG_ORIENTATION, TAG_SUB_IFDS,
    };

    pub(crate) struct RawIfdEntry {
        pub(crate) tag: u16,
        pub(crate) field_type: u16,
        pub(crate) count: u32,
        pub(crate) inline_or_data: Vec<u8>,
    }

    pub(crate) fn build_ifd(
        buf: &mut Vec<u8>,
        entries: &[RawIfdEntry],
        next_ifd: u32,
        le: bool,
        offset_base: usize,
    ) -> u32 {
        let ifd_start = buf.len();
        let count_u16 = entries.len() as u16;
        buf.extend_from_slice(&if le {
            count_u16.to_le_bytes()
        } else {
            count_u16.to_be_bytes()
        });

        let table_len = entries.len() * 12 + 4;
        let mut data_cursor = ifd_start + 2 + table_len;
        let mut extra_data = Vec::new();

        for e in entries {
            buf.extend_from_slice(&if le {
                e.tag.to_le_bytes()
            } else {
                e.tag.to_be_bytes()
            });
            buf.extend_from_slice(&if le {
                e.field_type.to_le_bytes()
            } else {
                e.field_type.to_be_bytes()
            });
            buf.extend_from_slice(&if le {
                e.count.to_le_bytes()
            } else {
                e.count.to_be_bytes()
            });

            if e.inline_or_data.len() <= 4 {
                let mut padded = [0u8; 4];
                padded[..e.inline_or_data.len()].copy_from_slice(&e.inline_or_data);
                buf.extend_from_slice(&padded);
            } else {
                let rel_off = (data_cursor - offset_base) as u32;
                buf.extend_from_slice(&if le {
                    rel_off.to_le_bytes()
                } else {
                    rel_off.to_be_bytes()
                });
                extra_data.extend_from_slice(&e.inline_or_data);
                data_cursor += e.inline_or_data.len();
            }
        }

        buf.extend_from_slice(&if le {
            next_ifd.to_le_bytes()
        } else {
            next_ifd.to_be_bytes()
        });
        buf.extend_from_slice(&extra_data);

        (ifd_start - offset_base) as u32
    }

    pub(crate) fn u16_bytes(v: u16, le: bool) -> Vec<u8> {
        if le {
            v.to_le_bytes().to_vec()
        } else {
            v.to_be_bytes().to_vec()
        }
    }

    pub(crate) fn u32_bytes(v: u32, le: bool) -> Vec<u8> {
        if le {
            v.to_le_bytes().to_vec()
        } else {
            v.to_be_bytes().to_vec()
        }
    }

    pub(crate) fn rational_bytes(num: u32, den: u32, le: bool) -> Vec<u8> {
        let mut out = u32_bytes(num, le);
        out.extend_from_slice(&u32_bytes(den, le));
        out
    }

    pub(crate) fn build_af_info2_v0400(
        le: bool,
        area_mode: u8,
        img_w: u16,
        img_h: u16,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        focus_result: u8,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 0x4B];
        buf[0..4].copy_from_slice(b"0400");
        buf[0x05] = area_mode;
        buf[0x07] = if w > 0 && h > 0 { 1 } else { 0 };
        buf[0x3E..0x40].copy_from_slice(&u16_bytes(img_w, le));
        buf[0x40..0x42].copy_from_slice(&u16_bytes(img_h, le));
        buf[0x42..0x44].copy_from_slice(&u16_bytes(x, le));
        buf[0x44..0x46].copy_from_slice(&u16_bytes(y, le));
        buf[0x46..0x48].copy_from_slice(&u16_bytes(w, le));
        buf[0x48..0x4A].copy_from_slice(&u16_bytes(h, le));
        buf[0x4A] = focus_result;
        buf
    }

    pub(crate) fn build_makernote(le: bool, focus_mode: &[u8], af_info2: &[u8]) -> Vec<u8> {
        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(if le { b"II" } else { b"MM" });
        mn.extend_from_slice(&u16_bytes(0x002A, le));
        mn.extend_from_slice(&u32_bytes(8, le));

        let entries = vec![
            RawIfdEntry {
                tag: TAG_MN_FOCUS_MODE,
                field_type: 2,
                count: focus_mode.len() as u32,
                inline_or_data: focus_mode.to_vec(),
            },
            RawIfdEntry {
                tag: TAG_MN_AF_INFO_2,
                field_type: 7,
                count: af_info2.len() as u32,
                inline_or_data: af_info2.to_vec(),
            },
        ];
        build_ifd(&mut mn, &entries, 0, le, offset_base);
        mn
    }

    pub(crate) fn build_synthetic_nef(
        le: bool,
        mn_le: bool,
        focus_mode: &[u8],
        af_info2: &[u8],
        thumb_jpeg: &[u8],
        full_jpeg: &[u8],
    ) -> Vec<u8> {
        build_synthetic_nef_with_model(le, mn_le, focus_mode, af_info2, thumb_jpeg, full_jpeg, None)
    }

    pub(crate) fn build_synthetic_nef_with_model(
        le: bool,
        mn_le: bool,
        focus_mode: &[u8],
        af_info2: &[u8],
        thumb_jpeg: &[u8],
        full_jpeg: &[u8],
        camera_model: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut nef = Vec::new();
        nef.extend_from_slice(if le { b"II" } else { b"MM" });
        nef.extend_from_slice(&u16_bytes(0x002A, le));
        let ifd0_off_pos = nef.len();
        nef.extend_from_slice(&[0u8; 4]);

        let thumb_off = nef.len() as u32;
        nef.extend_from_slice(thumb_jpeg);

        let full_off = nef.len() as u32;
        nef.extend_from_slice(full_jpeg);

        let subifd1_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(thumb_off, le),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(thumb_jpeg.len() as u32, le),
                },
            ],
            0,
            le,
            0,
        );

        let subifd2_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(full_off, le),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(full_jpeg.len() as u32, le),
                },
            ],
            0,
            le,
            0,
        );

        let mn = build_makernote(mn_le, focus_mode, af_info2);
        let lens = b"NIKKOR Z 400mm f/4.5 VR S\0";

        let exif_ifd_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_EXPOSURE_TIME,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(1, 2000, le),
                },
                RawIfdEntry {
                    tag: TAG_F_NUMBER,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(45, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_ISO,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(640, le),
                },
                RawIfdEntry {
                    tag: TAG_FOCAL_LENGTH,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(4000, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: mn.len() as u32,
                    inline_or_data: mn,
                },
                RawIfdEntry {
                    tag: TAG_LENS_MODEL,
                    field_type: 2,
                    count: lens.len() as u32,
                    inline_or_data: lens.to_vec(),
                },
            ],
            0,
            le,
            0,
        );

        let mut subifd_ptrs = u32_bytes(subifd1_off, le);
        subifd_ptrs.extend_from_slice(&u32_bytes(subifd2_off, le));

        let mut ifd0_entries = vec![
            RawIfdEntry {
                tag: TAG_ORIENTATION,
                field_type: 3,
                count: 1,
                inline_or_data: u16_bytes(1, le),
            },
            RawIfdEntry {
                tag: TAG_SUB_IFDS,
                field_type: 4,
                count: 2,
                inline_or_data: subifd_ptrs,
            },
            RawIfdEntry {
                tag: TAG_EXIF_IFD,
                field_type: 4,
                count: 1,
                inline_or_data: u32_bytes(exif_ifd_off, le),
            },
        ];
        if let Some(model_bytes) = camera_model {
            ifd0_entries.push(RawIfdEntry {
                tag: TAG_MODEL,
                field_type: 2,
                count: model_bytes.len() as u32,
                inline_or_data: model_bytes.to_vec(),
            });
        }
        let ifd0_off = build_ifd(&mut nef, &ifd0_entries, 0, le, 0);

        nef[ifd0_off_pos..ifd0_off_pos + 4].copy_from_slice(&u32_bytes(ifd0_off, le));
        nef
    }
}
