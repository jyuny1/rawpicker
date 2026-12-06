//! Unified Memory Architecture (UMA) vs. discrete GPU cache budget policies,
//! system RAM detection, slot-byte estimation, and decoupled prefetch planning.

pub const DEFAULT_FALLBACK_RAM_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const DEFAULT_TYPICAL_GPU_SLOT_BYTES: u64 = 202 * 1024 * 1024;

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;

/// Parses `MemTotal:` (in KiB) from `/proc/meminfo` text and returns total bytes.
pub fn parse_proc_meminfo_bytes(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let mut parts = rest.split_whitespace();
            if let Some(num_str) = parts.next() {
                if let Ok(kib) = num_str.parse::<u64>() {
                    if kib > 0 {
                        return kib.checked_mul(1024);
                    }
                }
            }
        }
    }
    None
}

/// Detects total physical system RAM in bytes, falling back to [`DEFAULT_FALLBACK_RAM_BYTES`]
/// if OS detection fails or is unsupported.
pub fn detect_total_system_ram_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&bytes| bytes > 0)
            .unwrap_or(DEFAULT_FALLBACK_RAM_BYTES)
    }

    #[cfg(target_os = "windows")]
    {
        use std::mem::size_of;
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut mem_status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `mem_status` is a stack-allocated `MEMORYSTATUSEX` with `dwLength` initialized
        // to `size_of::<MEMORYSTATUSEX>() as u32` as required by `GlobalMemoryStatusEx`.
        let ok = unsafe { GlobalMemoryStatusEx(&mut mem_status) }.is_ok();
        if ok && mem_status.ullTotalPhys > 0 {
            mem_status.ullTotalPhys
        } else {
            DEFAULT_FALLBACK_RAM_BYTES
        }
    }

    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|s| parse_proc_meminfo_bytes(&s))
            .unwrap_or(DEFAULT_FALLBACK_RAM_BYTES)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        DEFAULT_FALLBACK_RAM_BYTES
    }
}

/// Combined Tier 1 GPU slot-ring and Tier 2 CPU decoded-RAW LRU budget policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheBudgetPolicy {
    pub gpu_max_bytes: u64,
    pub gpu_min_slots: usize,
    pub gpu_max_slots: usize,
    pub cpu_max_bytes: u64,
    pub cpu_max_entries: usize,
    pub dedup_cpu_on_gpu_upload: bool,
}

impl CacheBudgetPolicy {
    /// Resolves cache budgets from the active `wgpu::DeviceType` and total system RAM.
    ///
    /// Continuous GiB thresholds (`11`, `21`, `42` GiB) accommodate 18 GB / 36 GB Apple Silicon
    /// unified memory configurations as well as BIOS UMA frame-buffer deductions on Windows/Linux
    /// integrated GPUs.
    pub fn for_adapter(device_type: wgpu::DeviceType, total_system_ram_bytes: u64) -> Self {
        match device_type {
            wgpu::DeviceType::IntegratedGpu => {
                if total_system_ram_bytes < 11 * GIB {
                    Self {
                        gpu_max_bytes: 650 * MIB,
                        gpu_min_slots: 2,
                        gpu_max_slots: 4,
                        cpu_max_bytes: 250 * MIB,
                        cpu_max_entries: 4,
                        dedup_cpu_on_gpu_upload: true,
                    }
                } else if total_system_ram_bytes < 21 * GIB {
                    Self {
                        gpu_max_bytes: 1382 * MIB,
                        gpu_min_slots: 2,
                        gpu_max_slots: 6,
                        cpu_max_bytes: 350 * MIB,
                        cpu_max_entries: 6,
                        dedup_cpu_on_gpu_upload: true,
                    }
                } else if total_system_ram_bytes < 42 * GIB {
                    Self {
                        gpu_max_bytes: 2048 * MIB,
                        gpu_min_slots: 2,
                        gpu_max_slots: 10,
                        cpu_max_bytes: 512 * MIB,
                        cpu_max_entries: 8,
                        dedup_cpu_on_gpu_upload: true,
                    }
                } else {
                    Self {
                        gpu_max_bytes: 3072 * MIB,
                        gpu_min_slots: 2,
                        gpu_max_slots: 12,
                        cpu_max_bytes: 768 * MIB,
                        cpu_max_entries: 10,
                        dedup_cpu_on_gpu_upload: true,
                    }
                }
            }
            wgpu::DeviceType::DiscreteGpu => {
                let (cpu_max_bytes, cpu_max_entries) = if total_system_ram_bytes < 11 * GIB {
                    (512 * MIB, 4)
                } else if total_system_ram_bytes < 21 * GIB {
                    (768 * MIB, 6)
                } else if total_system_ram_bytes < 42 * GIB {
                    (1024 * MIB, 8)
                } else {
                    (1536 * MIB, 12)
                };
                Self {
                    gpu_max_bytes: 1100 * MIB,
                    gpu_min_slots: 2,
                    gpu_max_slots: 6,
                    cpu_max_bytes,
                    cpu_max_entries,
                    dedup_cpu_on_gpu_upload: false,
                }
            }
            _ => Self {
                gpu_max_bytes: 512 * MIB,
                gpu_min_slots: 2,
                gpu_max_slots: 2,
                cpu_max_bytes: 256 * MIB,
                cpu_max_entries: 4,
                dedup_cpu_on_gpu_upload: false,
            },
        }
    }

    /// Computes effective GPU slot capacity for a typical slot byte footprint, clamped to
    /// `[gpu_min_slots, gpu_max_slots]`.
    pub fn effective_gpu_slots(&self, estimated_slot_bytes: u64) -> usize {
        let min_slots = self.gpu_min_slots.min(self.gpu_max_slots).max(1);
        let max_slots = self.gpu_max_slots.max(min_slots);
        if estimated_slot_bytes == 0 {
            return min_slots;
        }
        (self.gpu_max_bytes / estimated_slot_bytes).clamp(min_slots as u64, max_slots as u64)
            as usize
    }

    /// UI metadata/preview cache capacity sized slightly above the GPU ring so GPU-resident slots
    /// are never orphaned by UI cache eviction.
    pub fn ui_cache_capacity(&self) -> usize {
        self.gpu_max_slots.max(8) + 4
    }
}

/// Estimates exact GPU memory footprint for one resident RAW slot:
/// packed `raw_buf` bytes (`ceil(w*h / 2) * 4`) plus `Rgba16Float` (8 bytes/texel) half-res mips.
pub fn estimate_gpu_slot_bytes(
    width: u32,
    height: u32,
    out_w: u32,
    out_h: u32,
    mip_levels: u32,
) -> u64 {
    let raw_buf_bytes = (width as u64)
        .saturating_mul(height as u64)
        .div_ceil(2)
        .saturating_mul(4);
    let mut w = (out_w / 2).max(1) as u64;
    let mut h = (out_h / 2).max(1) as u64;
    let mut mip_bytes = 0u64;
    let levels = mip_levels.max(1);
    for lvl in 0..levels {
        mip_bytes = mip_bytes.saturating_add(w.saturating_mul(h).saturating_mul(8));
        if lvl + 1 < levels {
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
    }
    raw_buf_bytes.saturating_add(mip_bytes)
}

/// Single prefetch target produced by [`prefetch_plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchTarget {
    pub index: usize,
    pub want_gpu: bool,
}

/// Decoupled proactive lookahead schedule driven by `effective_gpu_slots` and navigation
/// direction (`last_dir >= 0` forward, `last_dir < 0` backward).
///
/// GPU targets are ordered first, followed by CPU-only warm targets, deduplicated and
/// bounds-checked within `0..len` (skipping `current_pos`).
pub fn prefetch_plan(
    current_pos: usize,
    len: usize,
    last_dir: i8,
    effective_gpu_slots: usize,
) -> Vec<PrefetchTarget> {
    if len <= 1 || current_pos >= len {
        return Vec::new();
    }
    let d: isize = if last_dir >= 0 { 1 } else { -1 };
    let (gpu_offsets, cpu_offsets): (&[isize], &[isize]) = match effective_gpu_slots {
        0..=3 => (&[d], &[2 * d, -d]),
        4 | 5 => (&[d, 2 * d, -d], &[3 * d]),
        _ => (&[d, 2 * d, 3 * d, -d], &[4 * d]),
    };

    let mut out = Vec::with_capacity(gpu_offsets.len() + cpu_offsets.len());
    let mut seen = Vec::with_capacity(gpu_offsets.len() + cpu_offsets.len());
    for &(offsets, want_gpu) in &[(gpu_offsets, true), (cpu_offsets, false)] {
        for &off in offsets {
            let candidate = current_pos as isize + off;
            if candidate >= 0 && (candidate as usize) < len {
                let idx = candidate as usize;
                if idx != current_pos && !seen.contains(&idx) {
                    seen.push(idx);
                    out.push(PrefetchTarget { index: idx, want_gpu });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gib_f(g: f64) -> u64 {
        (g * GIB as f64) as u64
    }

    #[test]
    fn policy_integrated_gpu_covers_all_continuous_ram_tiers() {
        // Tier 1 (< 11 GiB): 8 GiB
        let p8 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 8 * GIB);
        assert_eq!(p8.gpu_max_bytes, 650 * MIB);
        assert_eq!((p8.gpu_min_slots, p8.gpu_max_slots), (2, 4));
        assert_eq!((p8.cpu_max_bytes, p8.cpu_max_entries), (250 * MIB, 4));
        assert!(p8.dedup_cpu_on_gpu_upload);
        assert_eq!(p8.ui_cache_capacity(), 12);

        // Tier 2 (11..21 GiB): 13.8 GiB (Windows BIOS UMA carve-out on 16GB), 16 GiB, 18 GiB (M3 Pro)
        for ram in [gib_f(13.8), 16 * GIB, 18 * GIB] {
            let p = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, ram);
            assert_eq!(p.gpu_max_bytes, 1382 * MIB);
            assert_eq!((p.gpu_min_slots, p.gpu_max_slots), (2, 6));
            assert_eq!((p.cpu_max_bytes, p.cpu_max_entries), (350 * MIB, 6));
            assert!(p.dedup_cpu_on_gpu_upload);
            assert_eq!(p.ui_cache_capacity(), 12);
        }

        // Tier 3 (21..42 GiB): 21.5 GiB, 24 GiB, 32 GiB, 36 GiB (M3 Max)
        for ram in [gib_f(21.5), 24 * GIB, 32 * GIB, 36 * GIB] {
            let p = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, ram);
            assert_eq!(p.gpu_max_bytes, 2048 * MIB);
            assert_eq!((p.gpu_min_slots, p.gpu_max_slots), (2, 10));
            assert_eq!((p.cpu_max_bytes, p.cpu_max_entries), (512 * MIB, 8));
            assert!(p.dedup_cpu_on_gpu_upload);
            assert_eq!(p.ui_cache_capacity(), 14);
        }

        // Tier 4 (>= 42 GiB): 48 GiB, 64 GiB
        for ram in [48 * GIB, 64 * GIB] {
            let p = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, ram);
            assert_eq!(p.gpu_max_bytes, 3072 * MIB);
            assert_eq!((p.gpu_min_slots, p.gpu_max_slots), (2, 12));
            assert_eq!((p.cpu_max_bytes, p.cpu_max_entries), (768 * MIB, 10));
            assert!(p.dedup_cpu_on_gpu_upload);
            assert_eq!(p.ui_cache_capacity(), 16);
        }
    }

    #[test]
    fn policy_discrete_gpu_and_other_tiers() {
        let cases = [
            (8 * GIB, 512 * MIB, 4),
            (gib_f(13.8), 768 * MIB, 6),
            (16 * GIB, 768 * MIB, 6),
            (18 * GIB, 768 * MIB, 6),
            (gib_f(21.5), 1024 * MIB, 8),
            (24 * GIB, 1024 * MIB, 8),
            (32 * GIB, 1024 * MIB, 8),
            (36 * GIB, 1024 * MIB, 8),
            (48 * GIB, 1536 * MIB, 12),
            (64 * GIB, 1536 * MIB, 12),
        ];
        for (ram, exp_cpu_bytes, exp_cpu_entries) in cases {
            let p = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::DiscreteGpu, ram);
            assert_eq!(p.gpu_max_bytes, 1100 * MIB);
            assert_eq!((p.gpu_min_slots, p.gpu_max_slots), (2, 6));
            assert_eq!(p.cpu_max_bytes, exp_cpu_bytes);
            assert_eq!(p.cpu_max_entries, exp_cpu_entries);
            assert!(!p.dedup_cpu_on_gpu_upload);
            assert_eq!(p.ui_cache_capacity(), 12);
        }

        for dt in [
            wgpu::DeviceType::Cpu,
            wgpu::DeviceType::VirtualGpu,
            wgpu::DeviceType::Other,
        ] {
            let p = CacheBudgetPolicy::for_adapter(dt, 64 * GIB);
            assert_eq!(p.gpu_max_bytes, 512 * MIB);
            assert_eq!((p.gpu_min_slots, p.gpu_max_slots), (2, 2));
            assert_eq!((p.cpu_max_bytes, p.cpu_max_entries), (256 * MIB, 4));
            assert!(!p.dedup_cpu_on_gpu_upload);
            assert_eq!(p.ui_cache_capacity(), 12);
        }
    }

    #[test]
    fn effective_gpu_slots_scales_across_sensor_resolutions() {
        let slot_24mp = estimate_gpu_slot_bytes(6000, 4000, 6000, 4000, 5);
        let slot_45mp = estimate_gpu_slot_bytes(8256, 5504, 8256, 5504, 5);
        let slot_60mp = estimate_gpu_slot_bytes(9504, 6336, 9504, 6336, 5);
        let slot_100mp = estimate_gpu_slot_bytes(11648, 8736, 11648, 8736, 5);

        // 8 GiB UMA: 650 MiB, min=2, max=4
        let p8 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 8 * GIB);
        assert_eq!(p8.effective_gpu_slots(slot_24mp), 4); // ~112 MB -> capped at 4
        assert_eq!(p8.effective_gpu_slots(slot_45mp), 3); // ~212 MB -> 3
        assert_eq!(p8.effective_gpu_slots(slot_60mp), 2); // ~281 MB -> 2
        assert_eq!(p8.effective_gpu_slots(slot_100mp), 2); // ~475 MB -> floor at 2

        // 16 GiB UMA: 1382 MiB, min=2, max=6
        let p16 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 16 * GIB);
        assert_eq!(p16.effective_gpu_slots(slot_24mp), 6);
        assert_eq!(p16.effective_gpu_slots(slot_45mp), 6);
        assert_eq!(p16.effective_gpu_slots(slot_60mp), 5);
        assert_eq!(p16.effective_gpu_slots(slot_100mp), 3);

        // 32 GiB UMA: 2048 MiB, min=2, max=10
        let p32 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 32 * GIB);
        assert_eq!(p32.effective_gpu_slots(slot_24mp), 10);
        assert_eq!(p32.effective_gpu_slots(slot_45mp), 10);
        assert_eq!(p32.effective_gpu_slots(slot_60mp), 7);
        assert_eq!(p32.effective_gpu_slots(slot_100mp), 4);

        // Zero slot bytes safely falls back to min_slots
        assert_eq!(p32.effective_gpu_slots(0), 2);
    }

    #[test]
    fn prefetch_plan_handles_tiers_direction_and_edges() {
        let t = |index, want_gpu| PrefetchTarget { index, want_gpu };

        // <= 2 slots: GPU [d], CPU [2*d, -d]
        assert_eq!(
            prefetch_plan(5, 20, 1, 2),
            vec![t(6, true), t(7, false), t(4, false)]
        );
        assert_eq!(
            prefetch_plan(5, 20, -1, 2),
            vec![t(4, true), t(3, false), t(6, false)]
        );

        // == 3 slots: GPU [d], CPU [2*d, -d]
        assert_eq!(
            prefetch_plan(5, 20, 1, 3),
            vec![t(6, true), t(7, false), t(4, false)]
        );

        // 4 or 5 slots: GPU [d, 2*d, -d], CPU [3*d]
        assert_eq!(
            prefetch_plan(5, 20, 1, 4),
            vec![t(6, true), t(7, true), t(4, true), t(8, false)]
        );
        assert_eq!(
            prefetch_plan(5, 20, -1, 5),
            vec![t(4, true), t(3, true), t(6, true), t(2, false)]
        );

        // >= 6 slots: GPU [d, 2*d, 3*d, -d], CPU [4*d]
        assert_eq!(
            prefetch_plan(5, 20, 1, 6),
            vec![t(6, true), t(7, true), t(8, true), t(4, true), t(9, false)]
        );
        assert_eq!(
            prefetch_plan(5, 20, -1, 10),
            vec![t(4, true), t(3, true), t(2, true), t(6, true), t(1, false)]
        );

        // Boundary positions
        assert_eq!(
            prefetch_plan(0, 10, 1, 6),
            vec![t(1, true), t(2, true), t(3, true), t(4, false)]
        );
        assert_eq!(prefetch_plan(0, 10, -1, 6), vec![t(1, true)]);
        assert_eq!(prefetch_plan(9, 10, 1, 6), vec![t(8, true)]);
        assert_eq!(
            prefetch_plan(9, 10, -1, 6),
            vec![t(8, true), t(7, true), t(6, true), t(5, false)]
        );
        assert_eq!(prefetch_plan(0, 2, 1, 6), vec![t(1, true)]);
        assert_eq!(prefetch_plan(0, 1, 1, 6), Vec::new());
        assert_eq!(prefetch_plan(0, 0, 1, 6), Vec::new());
        assert_eq!(prefetch_plan(10, 10, 1, 6), Vec::new());
    }

    #[test]
    fn parse_proc_meminfo_bytes_parses_kib_and_rejects_invalid() {
        let sample = "\
MemTotal:       32768000 kB
MemFree:        12345678 kB
";
        assert_eq!(
            parse_proc_meminfo_bytes(sample),
            Some(32_768_000 * 1024)
        );
        assert_eq!(parse_proc_meminfo_bytes("MemTotal: 0 kB\n"), None);
        assert_eq!(parse_proc_meminfo_bytes("MemFree: 1024 kB\n"), None);
        assert_eq!(parse_proc_meminfo_bytes("MemTotal: abc kB\n"), None);
        assert_eq!(parse_proc_meminfo_bytes(""), None);
    }

    #[test]
    fn detect_total_system_ram_bytes_is_positive() {
        let ram = detect_total_system_ram_bytes();
        assert!(ram > 0);
    }
}
