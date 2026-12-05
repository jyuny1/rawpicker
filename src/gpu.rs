use std::mem::size_of;
use std::sync::mpsc;
use std::time::Instant;

pub struct GpuBenchConfig {
    pub width: usize,
    pub height: usize,
    pub r_pos: (usize, usize),
    pub g1_pos: (usize, usize),
    pub g2_pos: (usize, usize),
    pub b_pos: (usize, usize),
    pub black_bayer: [f32; 4],
    pub white_level: u32,
    pub wb_coeffs: [f32; 4],
    pub peaking_threshold: u32,
    pub clip_threshold: u32,
    pub roi_x: usize,
    pub roi_y: usize,
    pub roi_w: usize,
    pub roi_h: usize,
}

pub struct GpuBenchResult {
    pub adapter_name: String,
    pub adapter_backend: String,
    pub adapter_device_type: String,
    pub init_ms: f64,
    pub upload_ms: f64,
    pub dispatch_cold_ms: f64,
    pub dispatch_warm_ms: f64,
    pub stats_readback_ms: f64,
    pub full_readback_ms: f64,
    pub peaking_count: u32,
    pub clipped_r: u32,
    pub clipped_g: u32,
    pub clipped_b: u32,
    pub roi_count: u32,
    pub roi_sum: u32,
    pub roi_max: u32,
    pub output_checksum: u64,
    pub out_width: usize,
    pub out_height: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    r_pos: u32,
    g1_pos: u32,
    g2_pos: u32,
    b_pos: u32,
    black_r: f32,
    black_g1: f32,
    black_g2: f32,
    black_b: f32,
    scale_r: f32,
    scale_g: f32,
    scale_b: f32,
    peaking_threshold: u32,
    clip_threshold: u32,
    roi_x: u32,
    roi_y: u32,
    roi_w: u32,
    roi_h: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

fn device_type_rank(dt: wgpu::DeviceType) -> u8 {
    match dt {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        wgpu::DeviceType::Other => 4,
    }
}

fn backend_rank(backend: wgpu::Backend) -> u8 {
    match backend {
        wgpu::Backend::Vulkan | wgpu::Backend::Metal | wgpu::Backend::Dx12 => 0,
        wgpu::Backend::BrowserWebGpu => 1,
        wgpu::Backend::Gl => 2,
        wgpu::Backend::Noop => 3,
    }
}

fn read_mapped_buffer<T>(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    f: impl FnOnce(&[u8]) -> T,
) -> Result<T, String> {
    let slice = staging.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("wgpu device poll failed: {e}"))?;
    let map_res = rx
        .recv()
        .map_err(|e| format!("Failed to receive staging buffer map status: {e}"))?;
    map_res.map_err(|e| format!("Failed to map staging buffer: {e:?}"))?;

    let result = {
        let view = slice.get_mapped_range();
        f(&view)
    };
    staging.unmap();
    Ok(result)
}

pub fn run_gpu_benchmark(data: &[u16], config: &GpuBenchConfig) -> Result<GpuBenchResult, String> {
    let pixel_count = config
        .width
        .checked_mul(config.height)
        .ok_or_else(|| "Image dimensions overflow usize".to_string())?;
    if data.len() < pixel_count {
        return Err(format!(
            "RAW buffer length {} is smaller than {}x{} ({})",
            data.len(),
            config.width,
            config.height,
            pixel_count
        ));
    }

    let out_width = config.width / 2;
    let out_height = config.height / 2;
    if out_width == 0 || out_height == 0 {
        return Err(format!(
            "Output dimensions too small: {}x{}",
            out_width, out_height
        ));
    }

    let raw_slice = &data[..pixel_count];
    let raw_padded_u16_len = if pixel_count % 2 == 0 {
        pixel_count
    } else {
        pixel_count + 1
    };
    let raw_byte_size = (raw_padded_u16_len * size_of::<u16>()) as u64;
    let out_byte_size = (out_width * out_height * size_of::<u32>()) as u64;
    let stats_byte_size = 32u64;
    let params_byte_size = size_of::<Params>() as u64;

    let t_init = Instant::now();
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::all(),
        ..Default::default()
    });

    let adapters = instance.enumerate_adapters(wgpu::Backends::all());
    if adapters.is_empty() {
        return Err("No wgpu adapters found".to_string());
    }

    println!("  Enumerated wgpu adapters ({}):", adapters.len());
    let mut best_idx = 0usize;
    let mut best_key = (u8::MAX, u8::MAX);
    for (idx, adapter) in adapters.iter().enumerate() {
        let info = adapter.get_info();
        println!(
            "    [{}] {} (backend={:?}, type={:?})",
            idx, info.name, info.backend, info.device_type
        );
        let key = (
            device_type_rank(info.device_type),
            backend_rank(info.backend),
        );
        if key < best_key {
            best_key = key;
            best_idx = idx;
        }
    }

    let adapter = &adapters[best_idx];
    let adapter_info = adapter.get_info();
    let adapter_limits = adapter.limits();

    let max_storage_needed = raw_byte_size.max(out_byte_size);
    if max_storage_needed > adapter_limits.max_buffer_size {
        return Err(format!(
            "Adapter '{}' max_buffer_size ({} bytes) is below required {} bytes",
            adapter_info.name, adapter_limits.max_buffer_size, max_storage_needed
        ));
    }
    if max_storage_needed > adapter_limits.max_storage_buffer_binding_size as u64 {
        return Err(format!(
            "Adapter '{}' max_storage_buffer_binding_size ({} bytes) is below required {} bytes",
            adapter_info.name, adapter_limits.max_storage_buffer_binding_size, max_storage_needed
        ));
    }

    let mut required_limits = wgpu::Limits::default();
    required_limits.max_storage_buffer_binding_size =
        adapter_limits.max_storage_buffer_binding_size;
    required_limits.max_buffer_size = adapter_limits.max_buffer_size;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("rawpicker-gpu-device"),
        required_features: wgpu::Features::empty(),
        required_limits,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| format!("Failed to request wgpu device: {e}"))?;

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("demosaic_and_peaking_shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
    });

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("rawpicker_bind_group_layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("rawpicker_pipeline_layout"),
        bind_group_layouts: &[&bind_group_layout],
        push_constant_ranges: &[],
    });

    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("demosaic_and_peaking_pipeline"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("cs_demosaic_and_peaking"),
        compilation_options: Default::default(),
        cache: None,
    });
    let init_ms = t_init.elapsed().as_secs_f64() * 1000.0;

    let encode_pos = |p: (usize, usize)| -> u32 { ((p.0 as u32) << 1) | (p.1 as u32) };

    let wb_g = if config.wb_coeffs[1].is_finite() && config.wb_coeffs[1] > 0.0 {
        config.wb_coeffs[1]
    } else {
        1.0
    };
    let wb_r = if config.wb_coeffs[0].is_finite() && config.wb_coeffs[0] > 0.0 {
        config.wb_coeffs[0] / wb_g
    } else {
        1.0
    };
    let wb_b = if config.wb_coeffs[2].is_finite() && config.wb_coeffs[2] > 0.0 {
        config.wb_coeffs[2] / wb_g
    } else {
        1.0
    };

    let black_r = config.black_bayer[config.r_pos.0 * 2 + config.r_pos.1];
    let black_g1 = config.black_bayer[config.g1_pos.0 * 2 + config.g1_pos.1];
    let black_g2 = config.black_bayer[config.g2_pos.0 * 2 + config.g2_pos.1];
    let black_g = 0.5 * (black_g1 + black_g2);
    let black_b = config.black_bayer[config.b_pos.0 * 2 + config.b_pos.1];

    let white = (config.white_level as f32).max(1.0);
    let params = Params {
        width: config.width as u32,
        height: config.height as u32,
        out_width: out_width as u32,
        out_height: out_height as u32,
        r_pos: encode_pos(config.r_pos),
        g1_pos: encode_pos(config.g1_pos),
        g2_pos: encode_pos(config.g2_pos),
        b_pos: encode_pos(config.b_pos),
        black_r,
        black_g1,
        black_g2,
        black_b,
        scale_r: wb_r / (white - black_r).max(1.0),
        scale_g: 1.0 / (white - black_g).max(1.0),
        scale_b: wb_b / (white - black_b).max(1.0),
        peaking_threshold: config.peaking_threshold,
        clip_threshold: config.clip_threshold,
        roi_x: config.roi_x as u32,
        roi_y: config.roi_y as u32,
        roi_w: config.roi_w as u32,
        roi_h: config.roi_h as u32,
        _pad0: 0,
        _pad1: 0,
        _pad2: 0,
    };

    let t_upload = Instant::now();
    let padded_storage: Vec<u16>;
    let raw_bytes: &[u8] = if raw_slice.len() % 2 == 0 {
        bytemuck::cast_slice(raw_slice)
    } else {
        padded_storage = {
            let mut v = Vec::with_capacity(raw_slice.len() + 1);
            v.extend_from_slice(raw_slice);
            v.push(0);
            v
        };
        bytemuck::cast_slice(&padded_storage)
    };

    let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("params_uniform_buffer"),
        size: params_byte_size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let raw_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("raw_bayer_storage_buffer"),
        size: raw_byte_size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let out_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("out_rgba_storage_buffer"),
        size: out_byte_size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });

    let stats_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("stats_storage_buffer"),
        size: stats_byte_size,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let stats_staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("stats_staging_buffer"),
        size: stats_byte_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let full_staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("full_output_staging_buffer"),
        size: out_byte_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("rawpicker_bind_group"),
        layout: &bind_group_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: raw_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: out_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: stats_buffer.as_entire_binding(),
            },
        ],
    });

    queue.write_buffer(&params_buffer, 0, bytemuck::bytes_of(&params));
    queue.write_buffer(&raw_buffer, 0, raw_bytes);
    queue.write_buffer(&stats_buffer, 0, &[0u8; 32]);
    queue.submit(None);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("wgpu device poll failed: {e}"))?;
    let upload_ms = t_upload.elapsed().as_secs_f64() * 1000.0;

    let wg_x = (out_width as u32).div_ceil(16);
    let wg_y = (out_height as u32).div_ceil(16);

    let dispatch_once = || -> Result<(), String> {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("demosaic_compute_encoder"),
        });
        encoder.clear_buffer(&stats_buffer, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("demosaic_and_peaking_pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        queue.submit(Some(encoder.finish()));
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| format!("wgpu device poll failed: {e}"))?;
        Ok(())
    };

    let t_cold = Instant::now();
    dispatch_once()?;
    let dispatch_cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

    const WARM_ITERS: usize = 5;
    let t_warm = Instant::now();
    for _ in 0..WARM_ITERS {
        dispatch_once()?;
    }
    let dispatch_warm_ms = (t_warm.elapsed().as_secs_f64() * 1000.0) / (WARM_ITERS as f64);

    let t_stats = Instant::now();
    let mut stats_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("stats_readback_encoder"),
    });
    stats_encoder.copy_buffer_to_buffer(&stats_buffer, 0, &stats_staging, 0, stats_byte_size);
    queue.submit(Some(stats_encoder.finish()));
    let stats_arr: [u32; 8] = read_mapped_buffer(&device, &stats_staging, |bytes| {
        let words: &[u32] = bytemuck::cast_slice(bytes);
        let mut out = [0u32; 8];
        let count = words.len().min(8);
        out[..count].copy_from_slice(&words[..count]);
        out
    })?;
    let stats_readback_ms = t_stats.elapsed().as_secs_f64() * 1000.0;

    let t_full = Instant::now();
    let mut full_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("full_readback_encoder"),
    });
    full_encoder.copy_buffer_to_buffer(&out_buffer, 0, &full_staging, 0, out_byte_size);
    queue.submit(Some(full_encoder.finish()));
    let output_checksum = read_mapped_buffer(&device, &full_staging, |bytes| {
        let words: &[u32] = bytemuck::cast_slice(bytes);
        words.iter().fold(0u64, |acc, &w| acc.wrapping_add(w as u64))
    })?;
    let full_readback_ms = t_full.elapsed().as_secs_f64() * 1000.0;

    Ok(GpuBenchResult {
        adapter_name: adapter_info.name,
        adapter_backend: format!("{:?}", adapter_info.backend),
        adapter_device_type: format!("{:?}", adapter_info.device_type),
        init_ms,
        upload_ms,
        dispatch_cold_ms,
        dispatch_warm_ms,
        stats_readback_ms,
        full_readback_ms,
        peaking_count: stats_arr[0],
        clipped_r: stats_arr[1],
        clipped_g: stats_arr[2],
        clipped_b: stats_arr[3],
        roi_count: stats_arr[4],
        roi_sum: stats_arr[5],
        roi_max: stats_arr[6],
        output_checksum,
        out_width,
        out_height,
    })
}
