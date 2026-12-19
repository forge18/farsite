//! RGBA frames and PNG encoding.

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
