//! Lazy offscreen renderer using `blitz-paint` + `anyrender` (GPU Vello + CPU Vello fallback).

use anyrender::ImageRenderer;
use anyrender_vello::VelloImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use farsite_dom::SimDocument;
use std::panic::{AssertUnwindSafe, catch_unwind};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PaintError {
    #[error("invalid viewport dimensions ({width}x{height})")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("GPU renderer unavailable: {0}")]
    GpuUnavailable(String),
    #[error("PNG encoding error: {0}")]
    PngEncode(#[from] png::EncodingError),
    #[error("image processing error: {0}")]
    Image(String),
    #[error("viewport lifecycle error: {0}")]
    Viewport(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintBackend {
    /// Prefer GPU (`anyrender_vello`), automatically falling back to CPU (`anyrender_vello_cpu`).
    Auto,
    /// Force GPU Vello renderer.
    Gpu,
    /// Force pure-CPU software Vello renderer (works in bare headless containers).
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveBackend {
    Gpu,
    Cpu,
}

#[derive(Debug, Clone)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub backend: ActiveBackend,
}

impl RenderedFrame {
    pub fn has_non_empty_pixels(&self) -> bool {
        self.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0)
    }

    pub fn has_visual_variance(&self) -> bool {
        let Some(first) = self.rgba.as_chunks::<4>().0.first() else {
            return false;
        };
        self.rgba.as_chunks::<4>().0.iter().any(|px| px != first)
    }
}

/// Lazily paint the current `SimDocument` into an RGBA8 buffer.
/// No pixels are ever rasterized until this function (or an attached viewport) is called.
pub fn render_rgba(doc: &mut SimDocument, backend: PaintBackend) -> Result<RenderedFrame, PaintError> {
    render_rgba_with_height(doc, backend, None)
}

/// Lazily paint the current `SimDocument` into an RGBA8 buffer, optionally overriding
/// the rasterized height (used by `--full-page` screenshots).
pub fn render_rgba_with_height(
    doc: &mut SimDocument,
    backend: PaintBackend,
    override_height: Option<u32>,
) -> Result<RenderedFrame, PaintError> {
    let (w, h) = doc.base().viewport().window_size;
    let width = if w == 0 { 1280 } else { w };
    let base_height = if h == 0 { 720 } else { h };
    let height = override_height.unwrap_or(base_height).max(1);

    match backend {
        PaintBackend::Cpu => Ok(render_cpu(doc, width, height)),
        PaintBackend::Gpu => render_gpu(doc, width, height),
        PaintBackend::Auto => match render_gpu(doc, width, height) {
            Ok(frame) => Ok(frame),
            Err(_) => Ok(render_cpu(doc, width, height)),
        },
    }
}

fn render_cpu(doc: &mut SimDocument, width: u32, height: u32) -> RenderedFrame {
    let mut renderer = VelloCpuImageRenderer::new(width, height);
    let mut rgba = Vec::new();
    renderer.render_to_vec(
        |scene| {
            blitz_paint::paint_scene(scene, doc.base_mut(), 1.0, width, height, 0, 0);
        },
        &mut rgba,
    );
    RenderedFrame {
        width,
        height,
        rgba,
        backend: ActiveBackend::Cpu,
    }
}

fn render_gpu(doc: &mut SimDocument, width: u32, height: u32) -> Result<RenderedFrame, PaintError> {
    let init = catch_unwind(AssertUnwindSafe(|| VelloImageRenderer::new(width, height)));
    let mut renderer = match init {
        Ok(r) => r,
        Err(_) => {
            return Err(PaintError::GpuUnavailable(
                "no compatible wgpu adapter available".into(),
            ));
        }
    };

    let mut rgba = Vec::new();
    renderer.render_to_vec(
        |scene| {
            blitz_paint::paint_scene(scene, doc.base_mut(), 1.0, width, height, 0, 0);
        },
        &mut rgba,
    );
    Ok(RenderedFrame {
        width,
        height,
        rgba,
        backend: ActiveBackend::Gpu,
    })
}

/// Encode an RGBA8 [`RenderedFrame`] as PNG bytes.
pub fn encode_png(frame: &RenderedFrame) -> Result<Vec<u8>, PaintError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(PaintError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        });
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&frame.rgba)?;
    }
    Ok(out)
}

/// Convenience helper: render a document and encode directly to PNG bytes.
pub fn render_png(doc: &mut SimDocument, backend: PaintBackend) -> Result<Vec<u8>, PaintError> {
    let frame = render_rgba(doc, backend)?;
    encode_png(&frame)
}
