//! Lazy offscreen painting, annotated screenshots, chromeless attachable viewports,
//! and trusted viewport input forwarding for farsite.

pub mod annotate;
pub mod diff;
pub mod filmstrip;
pub mod input;
pub mod offscreen;
pub mod optimize;
pub mod viewport;

pub use annotate::{
    AnnotationTarget, annotate_frame, collect_annotation_targets, mask_frame_rects,
};
pub use diff::diff_frames;
pub use filmstrip::{compose_filmstrip, compose_probe_strip, frames_differ_significantly};
pub use input::{DispatchReport, InputSink, MouseButton, ViewportInput, dispatch_to_document};
pub use offscreen::{
    ActiveBackend, PaintBackend, PaintError, RenderedFrame, encode_png, render_png, render_rgba,
    render_rgba_with_height,
};
pub use optimize::{
    OptimizedImage, decode_image_to_frame, encode_frame_as_pdf, encode_frame_as_pdf_with_options,
    optimize_frame,
};
pub use viewport::{ChromelessWindowConfig, SurfaceDriver, ViewportHost, ViewportMode};
