//! `wgpu` 64x64 tile compute shader engine with a 4-slot GPU texture ring
//! (`f[t-2]`, `f[t-1]`, `f[t]`, `f[anchor]`) and compact ~2-3 KB tile-table readback.

use bytemuck::{Pod, Zeroable};
use farsite_core::Rect;
use std::sync::mpsc;

pub const TILE_SIZE: u32 = 64;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShaderParams {
    width: u32,
    height: u32,
    tiles_x: u32,
    tiles_y: u32,
    roi_x0: u32,
    roi_y0: u32,
    roi_x1: u32,
    roi_y1: u32,
    delta_threshold: f32,
    flicker_epsilon: f32,
    has_prev2: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
pub struct TileStat {
    pub adjacent_changed: u32,
    pub anchor_changed: u32,
    pub flicker_changed: u32,
}

/// Summary of one 64x64 tile-grid pass across the viewport (or ROI).
#[derive(Debug, Clone)]
pub struct TileGridSummary {
    pub width: u32,
    pub height: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    pub roi_pixels: u64,
    pub tiles: Vec<TileStat>,
    pub used_gpu: bool,
}

impl TileGridSummary {
    pub fn adjacent_changed_pct(&self) -> f32 {
        if self.roi_pixels == 0 {
            return 0.0;
        }
        let sum: u64 = self.tiles.iter().map(|t| u64::from(t.adjacent_changed)).sum();
        (sum as f32 / self.roi_pixels as f32) * 100.0
    }

    pub fn anchor_changed_pct(&self) -> f32 {
        if self.roi_pixels == 0 {
            return 0.0;
        }
        let sum: u64 = self.tiles.iter().map(|t| u64::from(t.anchor_changed)).sum();
        (sum as f32 / self.roi_pixels as f32) * 100.0
    }

    pub fn flicker_pct(&self) -> f32 {
        if self.roi_pixels == 0 {
            return 0.0;
        }
        let sum: u64 = self.tiles.iter().map(|t| u64::from(t.flicker_changed)).sum();
        (sum as f32 / self.roi_pixels as f32) * 100.0
    }
}

/// Which per-tile counter `TileGridSummary::dirty_boxes_for` merges into bounding boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirtyMetric {
    AdjacentOrFlicker,
    FlickerOnly,
    Anchor,
}

impl TileGridSummary {
    /// Merge adjacent dirty 64x64 tiles into compact screen-space bounding boxes.
    pub fn dirty_boxes(&self, min_tile_pixels: u32, flicker_only: bool) -> Vec<Rect> {
        let metric = if flicker_only {
            DirtyMetric::FlickerOnly
        } else {
            DirtyMetric::AdjacentOrFlicker
        };
        self.dirty_boxes_for(min_tile_pixels, metric)
    }

    pub fn dirty_boxes_for(&self, min_tile_pixels: u32, metric: DirtyMetric) -> Vec<Rect> {
        let tx = self.tiles_x as usize;
        let ty = self.tiles_y as usize;
        let mut visited = vec![false; tx * ty];
        let mut boxes = Vec::new();
        let is_dirty = |idx: usize| {
            let t = self.tiles[idx];
            match metric {
                DirtyMetric::FlickerOnly => t.flicker_changed >= min_tile_pixels,
                DirtyMetric::Anchor => t.anchor_changed >= min_tile_pixels,
                DirtyMetric::AdjacentOrFlicker => {
                    t.adjacent_changed >= min_tile_pixels || t.flicker_changed >= min_tile_pixels
                }
            }
        };
        for y in 0..ty {
            for x in 0..tx {
                let start = y * tx + x;
                if visited[start] || !is_dirty(start) {
                    continue;
                }
                let mut stack = vec![(x, y)];
                visited[start] = true;
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (x, y, x, y);
                while let Some((cx, cy)) = stack.pop() {
                    min_x = min_x.min(cx);
                    min_y = min_y.min(cy);
                    max_x = max_x.max(cx);
                    max_y = max_y.max(cy);
                    for (nx, ny) in [
                        (cx.wrapping_sub(1), cy),
                        (cx + 1, cy),
                        (cx, cy.wrapping_sub(1)),
                        (cx, cy + 1),
                    ] {
                        if nx < tx && ny < ty {
                            let nidx = ny * tx + nx;
                            if !visited[nidx] && is_dirty(nidx) {
                                visited[nidx] = true;
                                stack.push((nx, ny));
                            }
                        }
                    }
                }
                let rx = (min_x as u32 * TILE_SIZE) as f32;
                let ry = (min_y as u32 * TILE_SIZE) as f32;
                let rx1 = ((max_x as u32 + 1) * TILE_SIZE).min(self.width) as f32;
                let ry1 = ((max_y as u32 + 1) * TILE_SIZE).min(self.height) as f32;
                boxes.push(Rect {
                    x: rx,
                    y: ry,
                    width: (rx1 - rx).max(1.0),
                    height: (ry1 - ry).max(1.0),
                });
            }
        }
        boxes
    }
}

pub struct GpuTileDiffEngine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    width: u32,
    height: u32,
    tiles_x: u32,
    tiles_y: u32,
    ring: [wgpu::Texture; 3],
    anchor: wgpu::Texture,
    ring_cursor: usize,
    frames_pushed: usize,
    params_buf: wgpu::Buffer,
    tiles_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
}

impl GpuTileDiffEngine {
    /// Attempt to initialize a `wgpu` compute engine for `(width, height)`.
    /// Returns `None` cleanly if no compatible GPU adapter is available.
    pub fn try_new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let instance = wgpu::Instance::default();
        let adapter = block_on_once(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .ok()?;
        let (device, queue) =
            block_on_once(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("farsite-game-tile-diff"),
            source: wgpu::ShaderSource::Wgsl(include_str!("tile_diff.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tile-diff-bgl"),
            entries: &[
                uniform_entry(0),
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
                storage_rw_entry(5),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tile-diff-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("tile-diff-pipeline"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        let tiles_x = width.div_ceil(TILE_SIZE);
        let tiles_y = height.div_ceil(TILE_SIZE);
        let tile_bytes = (tiles_x as u64) * (tiles_y as u64) * (std::mem::size_of::<TileStat>() as u64);

        let mk_tex = |label| create_rgba_texture(&device, width, height, label);
        let ring = [mk_tex("ring-0"), mk_tex("ring-1"), mk_tex("ring-2")];
        let anchor = mk_tex("anchor");

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile-diff-params"),
            size: std::mem::size_of::<ShaderParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tiles_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile-diff-stats"),
            size: tile_bytes.max(16),
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tile-diff-readback"),
            size: tile_bytes.max(16),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Some(Self {
            device,
            queue,
            pipeline,
            bind_group_layout,
            width,
            height,
            tiles_x,
            tiles_y,
            ring,
            anchor,
            ring_cursor: 0,
            frames_pushed: 0,
            params_buf,
            tiles_buf,
            readback_buf,
        })
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Promote the most recently pushed frame to become the rolling "last clean anchor" frame.
    pub fn promote_current_to_anchor(&mut self) {
        if self.frames_pushed == 0 {
            return;
        }
        let curr_idx = (self.ring_cursor + 2) % 3;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("promote-anchor"),
            });
        encoder.copy_texture_to_texture(
            self.ring[curr_idx].as_image_copy(),
            self.anchor.as_image_copy(),
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));
    }

    /// Push RGBA8 pixels (including padded GPU surface strides like `IOSurface` / DXGI)
    /// into the GPU ring and compute 64x64 tile deltas, reading back only ~12 bytes per tile.
    pub fn push_strided_rgba_and_diff(
        &mut self,
        rgba: &[u8],
        bytes_per_row: u32,
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        let min_bpr = self.width * 4;
        if bytes_per_row < min_bpr {
            return Err(format!(
                "bytes_per_row {bytes_per_row} < minimum row size {min_bpr}"
            ));
        }
        let expected_len = (bytes_per_row as usize) * (self.height as usize);
        if rgba.len() < expected_len {
            return Err(format!(
                "frame byte length {} < expected {} ({}x{}, stride {})",
                rgba.len(),
                expected_len,
                self.width,
                self.height,
                bytes_per_row
            ));
        }
        let curr_idx = self.ring_cursor;
        let prev1_idx = (self.ring_cursor + 2) % 3;
        let prev2_idx = (self.ring_cursor + 1) % 3;

        let extent = wgpu::Extent3d {
            width: self.width,
            height: self.height,
            depth_or_array_layers: 1,
        };
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: Some(self.height),
        };
        self.queue
            .write_texture(self.ring[curr_idx].as_image_copy(), &rgba[..expected_len], layout, extent);
        if self.frames_pushed == 0 {
            self.queue
                .write_texture(self.anchor.as_image_copy(), &rgba[..expected_len], layout, extent);
            self.ring_cursor = (self.ring_cursor + 1) % 3;
            self.frames_pushed = 1;
            let count = (self.tiles_x as usize) * (self.tiles_y as usize);
            let (rx0, ry0, rx1, ry1) = clamp_roi(roi, self.width, self.height);
            return Ok(TileGridSummary {
                width: self.width,
                height: self.height,
                tiles_x: self.tiles_x,
                tiles_y: self.tiles_y,
                roi_pixels: u64::from(rx1 - rx0) * u64::from(ry1 - ry0),
                tiles: vec![TileStat::default(); count],
                used_gpu: true,
            });
        }

        let summary = self.dispatch_compute(
            curr_idx,
            prev1_idx,
            prev2_idx,
            roi,
            delta_threshold,
            flicker_epsilon,
            self.frames_pushed >= 2,
        )?;
        self.ring_cursor = (self.ring_cursor + 1) % 3;
        self.frames_pushed += 1;
        Ok(summary)
    }

    /// Push tightly packed RGBA8 pixels into the GPU ring and compute 64x64 tile deltas.
    pub fn push_rgba_and_diff(
        &mut self,
        rgba: &[u8],
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        let expected_len = (self.width as usize) * (self.height as usize) * 4;
        if rgba.len() != expected_len {
            return Err(format!(
                "frame byte length {} != expected {} ({}x{})",
                rgba.len(),
                expected_len,
                self.width,
                self.height
            ));
        }
        self.push_strided_rgba_and_diff(rgba, self.width * 4, roi, delta_threshold, flicker_epsilon)
    }

    /// Download the most recently submitted GPU ring slot via `map_async` (called ONLY on
    /// triggered keyframes, keeping steady-state filmstrip frames GPU-resident).
    pub fn readback_current_rgba(&self) -> Result<farsite_core::image_ops::RenderedFrame, String> {
        if self.frames_pushed == 0 {
            return Err("no GPU frame pushed yet".into());
        }
        let curr_idx = (self.ring_cursor + 2) % 3;
        let unpadded_bpr = self.width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let buf_size = u64::from(padded_bpr) * u64::from(self.height);

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("keyframe-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("keyframe-copy"),
            });
        encoder.copy_texture_to_buffer(
            self.ring[curr_idx].as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| format!("keyframe channel error: {e}"))?
            .map_err(|e| format!("keyframe map_async error: {e}"))?;
        let mapped = slice
            .get_mapped_range()
            .map_err(|e| format!("keyframe mapped range error: {e}"))?;

        let mut rgba = vec![0u8; (unpadded_bpr as usize) * (self.height as usize)];
        for y in 0..(self.height as usize) {
            let src_start = y * (padded_bpr as usize);
            let dst_start = y * (unpadded_bpr as usize);
            rgba[dst_start..dst_start + (unpadded_bpr as usize)]
                .copy_from_slice(&mapped[src_start..src_start + (unpadded_bpr as usize)]);
        }
        drop(mapped);
        staging.unmap();
        Ok(farsite_core::image_ops::RenderedFrame {
            width: self.width,
            height: self.height,
            rgba,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_compute(
        &self,
        curr_idx: usize,
        prev1_idx: usize,
        prev2_idx: usize,
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
        has_prev2: bool,
    ) -> Result<TileGridSummary, String> {
        let (rx0, ry0, rx1, ry1) = clamp_roi(roi, self.width, self.height);
        let params = ShaderParams {
            width: self.width,
            height: self.height,
            tiles_x: self.tiles_x,
            tiles_y: self.tiles_y,
            roi_x0: rx0,
            roi_y0: ry0,
            roi_x1: rx1,
            roi_y1: ry1,
            delta_threshold,
            flicker_epsilon,
            has_prev2: u32::from(has_prev2),
            _pad: 0,
        };
        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));

        let tile_count = (self.tiles_x as usize) * (self.tiles_y as usize);
        let zeroed = vec![TileStat::default(); tile_count];
        self.queue
            .write_buffer(&self.tiles_buf, 0, bytemuck::cast_slice(&zeroed));

        let v_curr = self.ring[curr_idx].create_view(&Default::default());
        let v_prev1 = self.ring[prev1_idx].create_view(&Default::default());
        let v_prev2 = self.ring[prev2_idx].create_view(&Default::default());
        let v_anchor = self.anchor.create_view(&Default::default());

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("tile-diff-bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&v_curr),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&v_prev1),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&v_prev2),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&v_anchor),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: self.tiles_buf.as_entire_binding(),
                },
            ],
        });

        let byte_size = (tile_count * std::mem::size_of::<TileStat>()) as u64;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("tile-diff-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("tile-diff-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(self.width.div_ceil(8), self.height.div_ceil(8), 1);
        }
        encoder.copy_buffer_to_buffer(&self.tiles_buf, 0, &self.readback_buf, 0, byte_size);
        self.queue.submit(Some(encoder.finish()));

        let slice = self.readback_buf.slice(0..byte_size);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| format!("readback channel error: {e}"))?
            .map_err(|e| format!("GPU tile readback map error: {e}"))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| format!("GPU tile map range error: {e}"))?;
        let tiles: Vec<TileStat> = bytemuck::cast_slice(&mapped).to_vec();
        drop(mapped);
        self.readback_buf.unmap();

        Ok(TileGridSummary {
            width: self.width,
            height: self.height,
            tiles_x: self.tiles_x,
            tiles_y: self.tiles_y,
            roi_pixels: u64::from(rx1 - rx0) * u64::from(ry1 - ry0),
            tiles,
            used_gpu: true,
        })
    }
}

pub(crate) fn clamp_roi(roi: Option<Rect>, width: u32, height: u32) -> (u32, u32, u32, u32) {
    match roi {
        None => (0, 0, width, height),
        Some(r) => {
            let x0 = (r.x.floor().max(0.0) as u32).min(width);
            let y0 = (r.y.floor().max(0.0) as u32).min(height);
            let x1 = ((r.x + r.width).ceil().max(0.0) as u32).clamp(x0, width);
            let y1 = ((r.y + r.height).ceil().max(0.0) as u32).clamp(y0, height);
            (x0, y0, x1, y1)
        }
    }
}

fn create_rgba_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn storage_rw_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn block_on_once<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut fut = std::pin::pin!(fut);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    loop {
        if let Poll::Ready(val) = fut.as_mut().poll(&mut cx) {
            return val;
        }
        std::thread::yield_now();
    }
}
