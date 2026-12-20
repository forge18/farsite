//! RGBA frames and PNG encoding/decoding.

use crate::geom::Rect;
use crate::image_ops::annotate::RasterTransform;
use image::RgbaImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PaintError {
    #[error("invalid viewport dimensions ({width}x{height})")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("PNG encoding error: {0}")]
    PngEncode(#[from] png::EncodingError),
    #[error("image processing error: {0}")]
    Image(String),
}

#[derive(Debug, Clone)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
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

/// Crop an RGBA frame by physical pixel coordinates, without an encode/decode round trip.
pub fn crop_frame(frame: &RenderedFrame, rect: Rect) -> Result<RenderedFrame, PaintError> {
    let (x, y, width, height) = RasterTransform::IDENTITY
        .pixel_bounds(rect, frame)
        .ok_or_else(|| PaintError::Image("crop is outside the image".into()))?;
    let img = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| PaintError::Image("invalid RGBA buffer length".into()))?;
    let rgba = image::imageops::crop_imm(&img, x, y, width, height)
        .to_image()
        .into_raw();
    Ok(RenderedFrame {
        width,
        height,
        rgba,
    })
}

/// Decode encoded PNG/JPEG/WebP bytes back into a [`RenderedFrame`].
pub fn decode_image_to_frame(bytes: &[u8]) -> Result<RenderedFrame, PaintError> {
    let img = image::load_from_memory(bytes).map_err(|e| PaintError::Image(e.to_string()))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(RenderedFrame {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}
