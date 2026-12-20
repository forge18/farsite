//! Screenshot optimization (re-exported from `farsite-core`) and pure-Rust PDF encoding.

use crate::frame::{PaintError, RenderedFrame};
pub use farsite_core::image_ops::frame::{crop_frame, decode_image_to_frame};
pub use farsite_core::image_ops::optimize::{OptimizedImage, optimize_frame};
use farsite_proto::ShotFormat;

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
    encode_frame_as_pdf_with_margins(frame, format, landscape, [margin_pt; 4])
}

/// Pure-Rust PDF encoder with top, right, bottom, and left margins in points.
pub fn encode_frame_as_pdf_with_margins(
    frame: &RenderedFrame,
    format: Option<&str>,
    landscape: bool,
    margin_pt: [f32; 4],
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
    let max_margin = (page_w.min(page_h) / 3.0).max(0.0);
    let [top, right, bottom, left] = margin_pt.map(|m| m.max(0.0).min(max_margin));
    let avail_w = (page_w - left - right).max(1.0);
    let avail_h = (page_h - top - bottom).max(1.0);
    let scale = (avail_w / img_w).min(avail_h / img_h);
    let draw_w = img_w * scale;
    let draw_h = img_h * scale;
    let draw_x = left + (avail_w - draw_w) * 0.5;
    let draw_y = bottom + (avail_h - draw_h) * 0.5;
    let w = jpeg.width.max(1);
    let h = jpeg.height.max(1);
    let content =
        format!("q\n{draw_w:.2} 0 0 {draw_h:.2} {draw_x:.2} {draw_y:.2} cm\n/Im0 Do\nQ\n");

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
