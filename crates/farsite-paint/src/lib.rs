//! Image processing, annotated screenshots, visual diffs, filmstrips, and PDF encoding.

pub mod annotate;
pub mod diff;
pub mod filmstrip;
pub mod offscreen;
pub mod optimize;

pub use annotate::{AnnotationTarget, annotate_frame, mask_frame_rects};
pub use diff::diff_frames;
pub use filmstrip::{compose_filmstrip, compose_probe_strip, frames_differ_significantly};
pub use offscreen::{PaintError, RenderedFrame, encode_png};
pub use optimize::{
    OptimizedImage, decode_image_to_frame, encode_frame_as_pdf, encode_frame_as_pdf_with_options,
    optimize_frame,
};
