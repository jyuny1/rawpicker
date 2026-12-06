//! Vendor-specific AF overlay rendering and zoom-anchor policy.

use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
use crate::meta::nikon::{FocusMode, NikonExifSummary};
use crate::meta::quirks::{AfHardwareClass, CameraCaps, Vendor};

/// Resolved AF overlay plan separating primary, selected, inactive/assist, and face regions.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AfOverlayPlan {
    pub primary: Vec<AfRegion>,
    pub selected: Vec<AfRegion>,
    pub inactive: Vec<AfRegion>,
    pub faces: Vec<AfRegion>,
    pub allow_synthetic_dynamic_assist: bool,
    pub is_multi_point: bool,
    pub zoom_anchor: Option<NormRect>,
}

fn union_norm_rects(regions: &[AfRegion]) -> Option<NormRect> {
    let mut iter = regions.iter();
    let mut acc = iter.next()?.rect;
    for r in iter {
        acc.x0 = acc.x0.min(r.rect.x0);
        acc.y0 = acc.y0.min(r.rect.y0);
        acc.x1 = acc.x1.max(r.rect.x1);
        acc.y1 = acc.y1.max(r.rect.y1);
    }
    Some(acc)
}

/// Resolves raw decoded AF regions into a clean single-box overlay and zoom-anchor plan.
pub fn resolve_af_overlay_plan(exif: &NikonExifSummary, caps: &CameraCaps) -> AfOverlayPlan {
    if exif.focus_mode == FocusMode::Manual || exif.af_regions.is_empty() {
        return AfOverlayPlan::default();
    }

    let mut plan = AfOverlayPlan::default();

    let single_primary: Option<AfRegion> = match exif.vendor {
        Vendor::Sony => exif
            .af_regions
            .iter()
            .find(|r| r.role == AfRegionRole::Selected && r.precision == AfPrecision::Exact)
            .or_else(|| {
                exif.af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Selected)
            })
            .or_else(|| {
                exif.af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Used)
            })
            .cloned(),
        Vendor::Canon => {
            let in_focus: Vec<AfRegion> = exif
                .af_regions
                .iter()
                .filter(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .cloned()
                .collect();
            if let Some(merged_rect) = union_norm_rects(&in_focus) {
                Some(AfRegion {
                    rect: merged_rect,
                    role: AfRegionRole::Primary,
                    precision: in_focus[0].precision,
                    label: in_focus[0].label.clone(),
                })
            } else {
                exif.af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Selected)
                    .cloned()
            }
        }
        Vendor::Nikon => {
            plan.allow_synthetic_dynamic_assist =
                caps.af_hardware_class == AfHardwareClass::MirrorlessHybrid;
            exif.af_regions
                .iter()
                .find(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .or_else(|| {
                    exif.af_regions
                        .iter()
                        .find(|r| r.role == AfRegionRole::Selected)
                })
                .or_else(|| {
                    exif.af_regions
                        .iter()
                        .find(|r| r.role != AfRegionRole::Face)
                })
                .cloned()
        }
        Vendor::Olympus => exif
            .af_regions
            .iter()
            .find(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
            .or_else(|| {
                exif.af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Selected)
            })
            .cloned(),
        Vendor::Other => exif
            .af_regions
            .iter()
            .find(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
            .or_else(|| {
                exif.af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Selected)
            })
            .or_else(|| exif.af_regions.first())
            .cloned(),
    };

    if let Some(primary) = single_primary {
        plan.zoom_anchor = Some(primary.rect);
        plan.primary.push(primary);
    }
    plan.is_multi_point = false;
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::nikon::afinfo2::AfAreaMode;
    use crate::meta::quirks::caps_for_vendor_model;

    fn region(x0: f32, y0: f32, x1: f32, y1: f32, role: AfRegionRole, precision: AfPrecision) -> AfRegion {
        AfRegion {
            rect: NormRect { x0, y0, x1, y1 },
            role,
            precision,
            label: None,
        }
    }

    #[test]
    fn manual_focus_and_empty_regions_return_empty_plan() {
        let caps = caps_for_vendor_model(Vendor::Sony, "ILCE-7RM5");
        let mut exif = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::Manual,
            af_regions: vec![region(0.4, 0.4, 0.5, 0.5, AfRegionRole::Selected, AfPrecision::Exact)],
            ..Default::default()
        };
        assert_eq!(resolve_af_overlay_plan(&exif, &caps), AfOverlayPlan::default());

        exif.focus_mode = FocusMode::AfC;
        exif.af_regions.clear();
        assert_eq!(resolve_af_overlay_plan(&exif, &caps), AfOverlayPlan::default());
    }

    #[test]
    fn sony_always_draws_single_primary_box() {
        let caps = caps_for_vendor_model(Vendor::Sony, "ILCE-7RM5");
        let sel = region(0.4328, 0.4834, 0.4545, 0.5166, AfRegionRole::Selected, AfPrecision::Exact);
        let pdaf_a = region(0.434, 0.487, 0.4535, 0.513, AfRegionRole::Used, AfPrecision::GridApprox);
        let pdaf_b = region(0.60, 0.40, 0.62, 0.42, AfRegionRole::Used, AfPrecision::GridApprox);

        for mode in ["Flexible Spot", "Wide", "Zone"] {
            let exif = NikonExifSummary {
                vendor: Vendor::Sony,
                focus_mode: FocusMode::AfC,
                af_area_mode: Some(AfAreaMode::Sony(mode)),
                af_regions: vec![sel.clone(), pdaf_a.clone(), pdaf_b.clone()],
                ..Default::default()
            };
            let plan = resolve_af_overlay_plan(&exif, &caps);
            assert_eq!(plan.primary, vec![sel.clone()]);
            assert!(plan.selected.is_empty());
            assert!(plan.inactive.is_empty());
            assert!(plan.faces.is_empty());
            assert!(!plan.is_multi_point);
            assert_eq!(plan.zoom_anchor, Some(sel.rect));
        }

        // Legacy fallback when only Tag 0x202A Used exists -> picks 1 box
        let used_only = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Sony("Wide")),
            af_regions: vec![pdaf_a.clone(), pdaf_b],
            ..Default::default()
        };
        let used_plan = resolve_af_overlay_plan(&used_only, &caps);
        assert_eq!(used_plan.primary, vec![pdaf_a.clone()]);
        assert!(used_plan.inactive.is_empty());
        assert!(!used_plan.is_multi_point);
    }

    #[test]
    fn canon_merges_in_focus_points_into_single_box_and_omits_secondary() {
        let caps = caps_for_vendor_model(Vendor::Canon, "Canon EOS R5");
        let p0 = region(0.40, 0.40, 0.45, 0.45, AfRegionRole::Primary, AfPrecision::Exact);
        let p1 = region(0.46, 0.46, 0.52, 0.52, AfRegionRole::Primary, AfPrecision::Exact);
        let s1 = region(0.55, 0.45, 0.60, 0.50, AfRegionRole::Selected, AfPrecision::Exact);
        let s2 = region(0.35, 0.45, 0.40, 0.50, AfRegionRole::Selected, AfPrecision::Exact);

        // Multi-point Zone AF merges Primary points into 1 bounding box, suppresses Selected
        let zone_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Canon("Zone AF")),
            af_regions: vec![p0, p1, s1.clone(), s2],
            ..Default::default()
        };
        let zone_plan = resolve_af_overlay_plan(&zone_exif, &caps);
        assert_eq!(zone_plan.primary.len(), 1);
        assert_eq!(zone_plan.primary[0].rect, NormRect { x0: 0.40, y0: 0.40, x1: 0.52, y1: 0.52 });
        assert!(zone_plan.selected.is_empty());
        assert!(zone_plan.inactive.is_empty());
        assert!(zone_plan.faces.is_empty());
        assert!(!zone_plan.is_multi_point);
        assert_eq!(zone_plan.zoom_anchor, Some(zone_plan.primary[0].rect));

        // No Primary -> picks single first Selected
        let single_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfS,
            af_area_mode: Some(AfAreaMode::Canon("Single-point")),
            af_regions: vec![s1.clone()],
            ..Default::default()
        };
        let single_plan = resolve_af_overlay_plan(&single_exif, &caps);
        assert_eq!(single_plan.primary, vec![s1]);
        assert!(single_plan.selected.is_empty());
    }

    #[test]
    fn nikon_and_olympus_always_emit_at_most_one_primary_box() {
        let z8_caps = caps_for_vendor_model(Vendor::Nikon, "NIKON Z 8");
        let d300s_caps = caps_for_vendor_model(Vendor::Nikon, "NIKON D300S");

        let z8_box = region(0.48, 0.48, 0.52, 0.52, AfRegionRole::Selected, AfPrecision::Exact);
        let z8_exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON Z 8".to_string()),
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::DynamicS),
            af_regions: vec![z8_box.clone()],
            ..Default::default()
        };
        let z8_plan = resolve_af_overlay_plan(&z8_exif, &z8_caps);
        assert_eq!(z8_plan.primary, vec![z8_box]);
        assert!(z8_plan.inactive.is_empty());
        assert!(z8_plan.allow_synthetic_dynamic_assist);

        let d_primary = region(0.48, 0.48, 0.52, 0.52, AfRegionRole::Primary, AfPrecision::GridApprox);
        let d_used = region(0.40, 0.48, 0.44, 0.52, AfRegionRole::Used, AfPrecision::GridApprox);
        let d_multi_exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON D300S".to_string()),
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::DynamicPoints(51)),
            af_regions: vec![d_primary.clone(), d_used],
            ..Default::default()
        };
        let d_multi_plan = resolve_af_overlay_plan(&d_multi_exif, &d300s_caps);
        assert_eq!(d_multi_plan.primary, vec![d_primary]);
        assert!(d_multi_plan.inactive.is_empty());
        assert!(!d_multi_plan.is_multi_point);
        assert!(!d_multi_plan.allow_synthetic_dynamic_assist);

        let oly_caps = caps_for_vendor_model(Vendor::Olympus, "OM-1");
        let oly_primary = region(0.45, 0.45, 0.55, 0.55, AfRegionRole::Primary, AfPrecision::Exact);
        let oly_selected = region(0.30, 0.30, 0.70, 0.70, AfRegionRole::Selected, AfPrecision::Exact);
        let oly_face = region(0.40, 0.20, 0.60, 0.50, AfRegionRole::Face, AfPrecision::Exact);
        let oly_exif = NikonExifSummary {
            vendor: Vendor::Olympus,
            focus_mode: FocusMode::AfC,
            af_regions: vec![oly_selected, oly_primary.clone(), oly_face],
            ..Default::default()
        };
        let oly_plan = resolve_af_overlay_plan(&oly_exif, &oly_caps);
        assert_eq!(oly_plan.primary, vec![oly_primary.clone()]);
        assert!(oly_plan.selected.is_empty());
        assert!(oly_plan.faces.is_empty());
        assert!(!oly_plan.is_multi_point);
        assert_eq!(oly_plan.zoom_anchor, Some(oly_primary.rect));
    }
}
