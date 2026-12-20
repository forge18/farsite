//! Image processing, annotated screenshots, visual diffs, filmstrips, and PDF encoding.

pub mod annotate;
pub mod diff;
pub mod filmstrip;
pub mod offscreen;
pub mod optimize;

pub use annotate::{
    AnnotationTarget, RasterTransform, annotate_frame, annotate_frame_scaled, mask_frame_rects,
    mask_frame_rects_scaled,
};
pub use diff::{diff_frames, diff_frames_scaled};
pub use filmstrip::{
    compose_filmstrip, compose_probe_strip, compose_probe_strip_scaled, frames_differ_significantly,
};
pub use offscreen::{PaintError, RenderedFrame, encode_png};
pub use optimize::{
    OptimizedImage, crop_frame, decode_image_to_frame, encode_frame_as_pdf,
    encode_frame_as_pdf_with_options, optimize_frame,
};

pub mod video;
