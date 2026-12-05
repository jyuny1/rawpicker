//! Vendor-specific AF overlay rendering and zoom-anchor policy.

use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
use crate::meta::nikon::afinfo2::AfAreaMode;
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

fn rect_approx_eq(a: &NormRect, b: &NormRect) -> bool {
    const EPS: f32 = 1e-4;
    (a.x0 - b.x0).abs() < EPS
        && (a.y0 - b.y0).abs() < EPS
        && (a.x1 - b.x1).abs() < EPS
        && (a.y1 - b.y1).abs() < EPS
}

fn is_coincident_with_any(region: &AfRegion, primary: &[AfRegion]) -> bool {
    primary.iter().any(|p| {
        (region.label.is_some() && p.label == region.label)
            || rect_approx_eq(&region.rect, &p.rect)
    })
}

fn center_inside_rect(region: &AfRegion, rect: &NormRect) -> bool {
    let (cx, cy) = region.rect.center();
    cx >= rect.x0 && cx <= rect.x1 && cy >= rect.y0 && cy <= rect.y1
}

/// Resolves raw decoded AF regions into a clean per-vendor overlay and zoom-anchor plan.
pub fn resolve_af_overlay_plan(exif: &NikonExifSummary, caps: &CameraCaps) -> AfOverlayPlan {
    if exif.focus_mode == FocusMode::Manual || exif.af_regions.is_empty() {
        return AfOverlayPlan::default();
    }

    let mut plan = AfOverlayPlan {
        faces: exif
            .af_regions
            .iter()
            .filter(|r| r.role == AfRegionRole::Face)
            .cloned()
            .collect(),
        ..AfOverlayPlan::default()
    };

    match exif.vendor {
        Vendor::Sony => {
            let primary_sel = exif
                .af_regions
                .iter()
                .find(|r| r.role == AfRegionRole::Selected && r.precision == AfPrecision::Exact)
                .or_else(|| {
                    exif.af_regions
                        .iter()
                        .find(|r| r.role == AfRegionRole::Selected)
                });
            let used_regions: Vec<&AfRegion> = exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Used)
                .collect();

            if let Some(sel) = primary_sel {
                plan.primary.push(sel.clone());
                let is_multi_point_area = matches!(
                    exif.af_area_mode,
                    Some(AfAreaMode::Sony(
                        "Wide" | "Zone" | "Expanded Flexible Spot" | "Custom AF Area"
                    ))
                ) && exif.af_tracking.is_none();

                if is_multi_point_area {
                    for u in used_regions {
                        if !center_inside_rect(u, &sel.rect) {
                            plan.inactive.push(u.clone());
                        }
                    }
                }
            } else if let Some((first_used, rest_used)) = used_regions.split_first() {
                plan.primary.push((*first_used).clone());
                plan.inactive.extend(rest_used.iter().map(|r| (*r).clone()));
            }
        }
        Vendor::Canon => {
            plan.primary = exif
                .af_regions
                .iter()
                .filter(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .cloned()
                .collect();
            let selected_candidates: Vec<AfRegion> = exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Selected)
                .cloned()
                .collect();
            let is_auto_area = matches!(
                exif.af_area_mode,
                Some(AfAreaMode::Canon("Auto-Area" | "Whole Area AF") | AfAreaMode::AutoArea)
            );
            let is_single_like = matches!(
                exif.af_area_mode,
                Some(
                    AfAreaMode::Single
                        | AfAreaMode::Canon("Single-point" | "Spot AF" | "Flexizone Single")
                )
            );

            if plan.primary.is_empty() {
                if !selected_candidates.is_empty() {
                    if is_auto_area && selected_candidates.len() > 3 {
                        // Omit dense Auto-Area / Whole Area grids when no point confirmed focus.
                    } else if is_single_like {
                        plan.primary.push(selected_candidates[0].clone());
                    } else {
                        plan.primary
                            .extend(selected_candidates.into_iter().take(16));
                    }
                }
            } else if !is_auto_area && selected_candidates.len() <= 16 {
                plan.selected = selected_candidates;
            }
        }
        Vendor::Nikon => {
            plan.primary = exif
                .af_regions
                .iter()
                .filter(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .cloned()
                .collect();
            if plan.primary.is_empty() {
                if let Some(fallback) = exif
                    .af_regions
                    .iter()
                    .find(|r| r.role == AfRegionRole::Selected)
                    .or_else(|| {
                        exif.af_regions
                            .iter()
                            .find(|r| r.role != AfRegionRole::Face)
                    })
                {
                    plan.primary.push(fallback.clone());
                }
            }
            for r in exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Used)
            {
                if !is_coincident_with_any(r, &plan.primary) {
                    plan.inactive.push(r.clone());
                }
            }
            plan.allow_synthetic_dynamic_assist =
                caps.af_hardware_class == AfHardwareClass::MirrorlessHybrid
                    && plan.inactive.is_empty();
        }
        Vendor::Olympus => {
            plan.primary = exif
                .af_regions
                .iter()
                .filter(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .cloned()
                .collect();
            plan.selected = exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Selected)
                .cloned()
                .collect();
        }
        Vendor::Other => {
            plan.primary = exif
                .af_regions
                .iter()
                .filter(|r| matches!(r.role, AfRegionRole::Primary | AfRegionRole::InFocus))
                .cloned()
                .collect();
            plan.selected = exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Selected)
                .cloned()
                .collect();
            plan.inactive = exif
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Used)
                .cloned()
                .collect();
            if plan.primary.is_empty() && !plan.selected.is_empty() {
                plan.primary.push(plan.selected.remove(0));
            }
        }
    }

    plan.is_multi_point =
        plan.primary.len() > 1 || !plan.selected.is_empty() || !plan.inactive.is_empty();
    plan.zoom_anchor = union_norm_rects(&plan.primary)
        .or_else(|| union_norm_rects(&plan.selected))
        .or_else(|| union_norm_rects(&plan.faces));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn sony_suppresses_202a_in_single_and_tracking_and_dedups_coincident_in_wide() {
        let caps = caps_for_vendor_model(Vendor::Sony, "ILCE-7RM5");
        let sel = region(0.4328, 0.4834, 0.4545, 0.5166, AfRegionRole::Selected, AfPrecision::Exact);
        let pdaf_coincident = region(
            0.434,
            0.487,
            0.4535,
            0.513,
            AfRegionRole::Used,
            AfPrecision::GridApprox,
        ); // center (0.44375, 0.500) is inside sel
        let pdaf_other = region(
            0.60,
            0.40,
            0.62,
            0.42,
            AfRegionRole::Used,
            AfPrecision::GridApprox,
        );

        // 1. Flexible Spot suppresses all 0x202A
        let spot_exif = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Sony("Flexible Spot")),
            af_regions: vec![sel.clone(), pdaf_coincident.clone(), pdaf_other.clone()],
            ..Default::default()
        };
        let spot_plan = resolve_af_overlay_plan(&spot_exif, &caps);
        assert_eq!(spot_plan.primary, vec![sel.clone()]);
        assert!(spot_plan.inactive.is_empty());
        assert!(!spot_plan.is_multi_point);
        assert_eq!(spot_plan.zoom_anchor, Some(sel.rect));

        // 2. Wide without tracking keeps non-coincident 0x202A and drops coincident
        let wide_exif = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Sony("Wide")),
            af_regions: vec![sel.clone(), pdaf_coincident.clone(), pdaf_other.clone()],
            ..Default::default()
        };
        let wide_plan = resolve_af_overlay_plan(&wide_exif, &caps);
        assert_eq!(wide_plan.primary, vec![sel.clone()]);
        assert_eq!(wide_plan.inactive, vec![pdaf_other.clone()]);
        assert!(wide_plan.is_multi_point);

        // 3. Wide WITH af_tracking suppresses 0x202A
        let trk_exif = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Sony("Wide")),
            af_tracking: Some("Human Eye"),
            af_regions: vec![sel.clone(), pdaf_other.clone()],
            ..Default::default()
        };
        let trk_plan = resolve_af_overlay_plan(&trk_exif, &caps);
        assert_eq!(trk_plan.primary, vec![sel]);
        assert!(trk_plan.inactive.is_empty());

        // 4. Only 0x202A (no Selected) promotes first Used to primary and rest to inactive
        let used_only = NikonExifSummary {
            vendor: Vendor::Sony,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Sony("Wide")),
            af_regions: vec![pdaf_coincident.clone(), pdaf_other.clone()],
            ..Default::default()
        };
        let used_plan = resolve_af_overlay_plan(&used_only, &caps);
        assert_eq!(used_plan.primary, vec![pdaf_coincident]);
        assert_eq!(used_plan.inactive, vec![pdaf_other]);
        assert!(used_plan.is_multi_point);
    }

    #[test]
    fn canon_auto_area_and_zone_filtering_and_promotion() {
        let caps = caps_for_vendor_model(Vendor::Canon, "Canon EOS R5");
        let p0 = region(0.45, 0.45, 0.50, 0.50, AfRegionRole::Primary, AfPrecision::Exact);
        let s1 = region(0.55, 0.45, 0.60, 0.50, AfRegionRole::Selected, AfPrecision::Exact);
        let s2 = region(0.35, 0.45, 0.40, 0.50, AfRegionRole::Selected, AfPrecision::Exact);

        // 1. Zone AF with Primary + Selected keeps both
        let zone_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Canon("Zone AF")),
            af_regions: vec![p0.clone(), s1.clone(), s2.clone()],
            ..Default::default()
        };
        let zone_plan = resolve_af_overlay_plan(&zone_exif, &caps);
        assert_eq!(zone_plan.primary, vec![p0.clone()]);
        assert_eq!(zone_plan.selected, vec![s1.clone(), s2.clone()]);
        assert!(zone_plan.is_multi_point);
        assert_eq!(zone_plan.zoom_anchor, Some(p0.rect));

        // 2. Auto-Area with Primary suppresses dense Selected
        let auto_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfS,
            af_area_mode: Some(AfAreaMode::Canon("Auto-Area")),
            af_regions: vec![p0.clone(), s1.clone(), s2.clone()],
            ..Default::default()
        };
        let auto_plan = resolve_af_overlay_plan(&auto_exif, &caps);
        assert_eq!(auto_plan.primary, vec![p0]);
        assert!(auto_plan.selected.is_empty());

        // 3. Auto-Area with no Primary and > 3 Selected omits dense grid
        let dense_selected: Vec<AfRegion> = (0..10)
            .map(|i| {
                let x = i as f32 * 0.08;
                region(x, 0.4, x + 0.05, 0.5, AfRegionRole::Selected, AfPrecision::Exact)
            })
            .collect();
        let dense_auto_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfS,
            af_area_mode: Some(AfAreaMode::Canon("Auto-Area")),
            af_regions: dense_selected,
            ..Default::default()
        };
        let dense_plan = resolve_af_overlay_plan(&dense_auto_exif, &caps);
        assert!(dense_plan.primary.is_empty());
        assert!(dense_plan.selected.is_empty());

        // 4. Single-point with no Primary promotes only first Selected
        let single_exif = NikonExifSummary {
            vendor: Vendor::Canon,
            focus_mode: FocusMode::AfS,
            af_area_mode: Some(AfAreaMode::Canon("Single-point")),
            af_regions: vec![s1.clone(), s2],
            ..Default::default()
        };
        let single_plan = resolve_af_overlay_plan(&single_exif, &caps);
        assert_eq!(single_plan.primary, vec![s1]);
        assert!(single_plan.selected.is_empty());
    }

    #[test]
    fn nikon_hardware_class_controls_synthetic_dynamic_assist_and_dedups_used() {
        let z8_caps = caps_for_vendor_model(Vendor::Nikon, "NIKON Z 8");
        let d300s_caps = caps_for_vendor_model(Vendor::Nikon, "NIKON D300S");

        // Z8 v0400 Dynamic-S (1 Selected, 0 Used) -> allow_synthetic_dynamic_assist = true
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

        // D300S v0100 DynamicPoints(51) (1 Primary, 0 Used) -> allow_synthetic_dynamic_assist = false
        let mut d_primary = region(0.48, 0.48, 0.52, 0.52, AfRegionRole::Primary, AfPrecision::GridApprox);
        d_primary.label = Some("C6".to_string());
        let mut d_used_same = region(0.48, 0.48, 0.52, 0.52, AfRegionRole::Used, AfPrecision::GridApprox);
        d_used_same.label = Some("C6".to_string());
        let mut d_used_other = region(0.40, 0.48, 0.44, 0.52, AfRegionRole::Used, AfPrecision::GridApprox);
        d_used_other.label = Some("B6".to_string());

        let d_single_exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON D300S".to_string()),
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::DynamicPoints(51)),
            af_regions: vec![d_primary.clone()],
            ..Default::default()
        };
        let d_single_plan = resolve_af_overlay_plan(&d_single_exif, &d300s_caps);
        assert!(!d_single_plan.allow_synthetic_dynamic_assist);

        let d_multi_exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON D300S".to_string()),
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::DynamicPoints(51)),
            af_regions: vec![d_primary.clone(), d_used_same, d_used_other.clone()],
            ..Default::default()
        };
        let d_multi_plan = resolve_af_overlay_plan(&d_multi_exif, &d300s_caps);
        assert_eq!(d_multi_plan.primary, vec![d_primary]);
        assert_eq!(d_multi_plan.inactive, vec![d_used_other]);
        assert!(d_multi_plan.is_multi_point);
        assert!(!d_multi_plan.allow_synthetic_dynamic_assist);
    }

    #[test]
    fn olympus_routes_primary_selected_and_faces_with_zoom_anchor_fallback() {
        let caps = caps_for_vendor_model(Vendor::Olympus, "OM-1");
        let primary = region(0.45, 0.45, 0.55, 0.55, AfRegionRole::Primary, AfPrecision::Exact);
        let selected = region(0.30, 0.30, 0.70, 0.70, AfRegionRole::Selected, AfPrecision::Exact);
        let face = region(0.40, 0.20, 0.60, 0.50, AfRegionRole::Face, AfPrecision::Exact);

        let exif = NikonExifSummary {
            vendor: Vendor::Olympus,
            focus_mode: FocusMode::AfC,
            af_regions: vec![selected.clone(), primary.clone(), face.clone()],
            ..Default::default()
        };
        let plan = resolve_af_overlay_plan(&exif, &caps);
        assert_eq!(plan.primary, vec![primary.clone()]);
        assert_eq!(plan.selected, vec![selected]);
        assert_eq!(plan.faces, vec![face.clone()]);
        assert!(plan.is_multi_point);
        assert_eq!(plan.zoom_anchor, Some(primary.rect));

        // Face-only fallback for zoom_anchor
        let face_only = NikonExifSummary {
            vendor: Vendor::Olympus,
            focus_mode: FocusMode::AfC,
            af_regions: vec![face.clone()],
            ..Default::default()
        };
        let face_plan = resolve_af_overlay_plan(&face_only, &caps);
        assert!(face_plan.primary.is_empty());
        assert_eq!(face_plan.faces, vec![face.clone()]);
        assert_eq!(face_plan.zoom_anchor, Some(face.rect));
    }
}
