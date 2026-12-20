//! Screenshot optimization pipeline: optional crop, aspect-preserving downscale,
//! compact WebP/JPEG/PNG encoding, and base64 data-URI delivery.

use crate::geom::{Rect, ShotFormat};
use crate::image_ops::frame::{PaintError, RenderedFrame};
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder, ImageFormat, RgbaImage};
use std::io::Cursor;

#[derive(Debug, Clone)]
pub struct OptimizedImage {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub format: ShotFormat,
    pub width: u32,
    pub height: u32,
    pub original_bytes: usize,
    pub encoded_bytes: usize,
}

impl OptimizedImage {
    pub fn to_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    pub fn to_data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.to_base64())
    }
}

/// Crop (optional), downscale if wider than `max_width`, and encode a [`RenderedFrame`]
/// into compact WebP, JPEG, or PNG bytes.
pub fn optimize_frame(
    frame: &RenderedFrame,
    format: ShotFormat,
    quality: u8,
    max_width: Option<u32>,
    crop: Option<Rect>,
) -> Result<OptimizedImage, PaintError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(PaintError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        });
    }
    let rgba = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| PaintError::Image("invalid RGBA buffer length".into()))?;
    let mut img = DynamicImage::ImageRgba8(rgba);
    let original_bytes = frame.rgba.len();

    if let Some(rect) = crop {
        let cx = (rect.x.floor().max(0.0) as u32).min(img.width().saturating_sub(1));
        let cy = (rect.y.floor().max(0.0) as u32).min(img.height().saturating_sub(1));
        let cw = (rect.width.ceil().max(1.0) as u32).min(img.width().saturating_sub(cx));
        let ch = (rect.height.ceil().max(1.0) as u32).min(img.height().saturating_sub(cy));
        if cw > 0 && ch > 0 {
            img = img.crop_imm(cx, cy, cw, ch);
        }
    }

    if let Some(limit) = max_width
        && limit > 0
        && img.width() > limit
    {
        let new_h = ((img.height() as u64 * limit as u64) / img.width() as u64).max(1) as u32;
        img = img.resize_exact(limit, new_h, FilterType::Triangle);
    }

    let width = img.width();
    let height = img.height();
    let q = quality.clamp(1, 100);
    let mut out = Vec::new();

    let mime = match format {
        ShotFormat::Jpeg => {
            let rgb = img.to_rgb8();
            let mut enc = JpegEncoder::new_with_quality(&mut out, q);
            enc.encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|e| PaintError::Image(e.to_string()))?;
            "image/jpeg"
        }
        ShotFormat::Webp => {
            let mut cursor = Cursor::new(&mut out);
            img.write_to(&mut cursor, ImageFormat::WebP)
                .map_err(|e| PaintError::Image(e.to_string()))?;
            "image/webp"
        }
        ShotFormat::Png => {
            let rgba_out = img.to_rgba8();
            let enc =
                PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilter::Adaptive);
            enc.write_image(&rgba_out, width, height, image::ExtendedColorType::Rgba8)
                .map_err(|e| PaintError::Image(e.to_string()))?;
            "image/png"
        }
    };

    let encoded_bytes = out.len();
    Ok(OptimizedImage {
        bytes: out,
        mime: mime.to_string(),
        format,
        width,
        height,
        original_bytes,
        encoded_bytes,
    })
}
