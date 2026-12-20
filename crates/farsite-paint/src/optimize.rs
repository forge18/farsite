//! Screenshot optimization pipeline: optional element crop, aspect-preserving downscale,
//! compact WebP/JPEG/PNG encoding, and base64 data-URI delivery for agent contexts.

use crate::offscreen::{PaintError, RenderedFrame};
use base64::Engine as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder, ImageFormat, RgbaImage};
use farsite_proto::{Rect, ShotFormat};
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
            let enc = PngEncoder::new_with_quality(
                &mut out,
                CompressionType::Best,
                PngFilter::Adaptive,
            );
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

/// Crop an RGBA frame by physical pixel coordinates, without an encode/decode round trip.
pub fn crop_frame(frame: &RenderedFrame, rect: Rect) -> Result<RenderedFrame, PaintError> {
    let rect = crate::RasterTransform::IDENTITY
        .pixel_rect(rect, frame)
        .ok_or_else(|| PaintError::Image("crop is outside the image".into()))?;
    let x = rect.x.floor() as u32;
    let y = rect.y.floor() as u32;
    let width = (rect.x + rect.width).ceil() as u32 - x;
    let height = (rect.y + rect.height).ceil() as u32 - y;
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

/// Decode encoded PNG/JPEG/WebP bytes back into a [`RenderedFrame`] (used by `diff-shot`).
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

/// Pure-Rust PDF 1.4 encoder wrapping a rendered frame as an embedded JPEG XObject image.
/// Encodes a captured RGBA frame as a PDF using pure Rust.
pub fn encode_frame_as_pdf(frame: &RenderedFrame) -> Result<Vec<u8>, PaintError> {
    encode_frame_as_pdf_with_options(frame, None, false, 0.0)
}

/// Pure-Rust PDF 1.4 encoder supporting standard page formats (`A4`, `Letter`, `Legal`, `Tabloid`),
/// landscape orientation, and margins (in points).
pub fn encode_frame_as_pdf_with_options(
    frame: &RenderedFrame,
    format: Option<&str>,
    landscape: bool,
    margin_pt: f32,
) -> Result<Vec<u8>, PaintError> {
    let jpeg = optimize_frame(frame, ShotFormat::Jpeg, 88, None, None)?;
    let img_w = jpeg.width.max(1) as f32;
    let img_h = jpeg.height.max(1) as f32;
    let (mut page_w, mut page_h) = match format.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("a4") => (595.28_f32, 841.89_f32),
        Some("letter") => (612.0_f32, 792.0_f32),
        Some("legal") => (612.0_f32, 1008.0_f32),
        Some("tabloid") => (792.0_f32, 1224.0_f32),
        _ => (img_w, img_h),
    };
    if landscape && page_h > page_w {
        std::mem::swap(&mut page_w, &mut page_h);
    }
    let m = margin_pt.max(0.0).min((page_w.min(page_h) / 3.0).max(0.0));
    let avail_w = (page_w - 2.0 * m).max(1.0);
    let avail_h = (page_h - 2.0 * m).max(1.0);
    let scale = (avail_w / img_w).min(avail_h / img_h);
    let draw_w = img_w * scale;
    let draw_h = img_h * scale;
    let draw_x = m + (avail_w - draw_w) * 0.5;
    let draw_y = m + (avail_h - draw_h) * 0.5;
    let w = jpeg.width.max(1);
    let h = jpeg.height.max(1);
    let content = format!("q\n{draw_w:.2} 0 0 {draw_h:.2} {draw_x:.2} {draw_y:.2} cm\n/Im0 Do\nQ\n");

    let mut pdf = Vec::with_capacity(jpeg.bytes.len() + 1024);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0usize];

    let mut push_obj = |body: &[u8]| {
        offsets.push(pdf.len());
        let id = offsets.len() - 1;
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    push_obj(b"<< /Type /Catalog /Pages 2 0 R >>");
    push_obj(b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    push_obj(
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.2} {page_h:.2}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"
        )
        .as_bytes(),
    );

    let mut img_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.bytes.len()
    )
    .into_bytes();
    img_obj.extend_from_slice(&jpeg.bytes);
    img_obj.extend_from_slice(b"\nendstream");
    push_obj(&img_obj);

    push_obj(
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        )
        .as_bytes(),
    );

    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    Ok(pdf)
}
