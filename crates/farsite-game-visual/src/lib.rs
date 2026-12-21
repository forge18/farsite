//! Visual diff & filmstrip engine for `farsite-game`:
//! - `wgpu` 64x64 tile compute shader (4-slot GPU texture ring, ~2-3 KB readback/frame)
//! - CPU `rayon` 64x64 tile fallback + SIMD `fast_image_resize` + `image-compare` (AA 3D) / `rendiff` (2D/UI)
//! - Temporal interval folding, flicker/z-fighting detection, and `@ref` correlation.

pub mod cpu;
pub mod filmstrip;
pub mod gpu;

#[cfg(test)]
mod tests;

pub use cpu::{
    BaselineDiffReport, CpuTileDiffEngine, VisualDiffMode, diff_baseline, diff_baseline_masked,
    downscale_rgba, sample_pixel_rgba,
};
pub use farsite_core::image_ops::{
    LabelTarget, OptimizedImage, PaintError, RasterTransform, RenderedFrame,
    annotate_frame_labels, annotate_frame_labels_scaled, compose_filmstrip, compose_probe_strip,
    crop_frame, decode_image_to_frame, encode_png, optimize_frame,
};
pub use filmstrip::{
    FilmstripConfig, FilmstripOutput, FilmstripSession, analyze_filmstrip, render_keyframe_strip,
};
pub use gpu::{GpuTileDiffEngine, TILE_SIZE, TileGridSummary, TileStat};
