//! RGBA frames and PNG encoding (re-exported from `farsite-core`).

pub use farsite_core::image_ops::frame::{
    PaintError, RenderedFrame, crop_frame, decode_image_to_frame, encode_png,
};
