//! Shared CPU RGBA frame primitives, annotation overlays, image optimization, and contact-sheet strips.

pub mod annotate;
pub mod filmstrip;
pub mod frame;
pub mod optimize;

pub use annotate::{
    LabelTarget, RasterTransform, annotate_frame_labels, annotate_frame_labels_scaled,
    draw_rect_outline, draw_text, fill_rect, mask_frame_rects, mask_frame_rects_scaled,
};
pub use filmstrip::{
    compose_filmstrip, compose_probe_strip, compose_probe_strip_scaled, frames_differ_significantly,
};
pub use frame::{PaintError, RenderedFrame, crop_frame, decode_image_to_frame, encode_png};
pub use optimize::{OptimizedImage, optimize_frame};
