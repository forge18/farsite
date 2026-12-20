//! Timestamped MJPEG frames in a Matroska container, also usable as an ffmpeg input.

use crate::{PaintError, RenderedFrame};
use image::{DynamicImage, RgbaImage, codecs::jpeg::JpegEncoder, imageops::FilterType};

#[derive(Debug)]
pub struct VideoFrame {
    pub timestamp_ms: u64,
    pub jpeg: Vec<u8>,
}

pub fn encode_video_frame(
    frame: RenderedFrame,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, PaintError> {
    let image = RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .ok_or_else(|| PaintError::Image("invalid video frame".into()))?;
    let rgb = DynamicImage::ImageRgba8(image)
        .resize_exact(width, height, FilterType::Triangle)
        .to_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 75)
        .encode_image(&rgb)
        .map_err(|e| PaintError::Image(e.to_string()))?;
    Ok(jpeg)
}

/// Mux a finite, timestamped Motion JPEG track. Each block's duration includes gaps
/// between screencast updates, so static content stays visible until the next frame.
pub fn mux_mjpeg_matroska(
    frames: &[VideoFrame],
    width: u32,
    height: u32,
    duration_ms: u64,
) -> Vec<u8> {
    let mut file = Vec::new();
    let mut header = Vec::new();
    uint(&mut header, 0x4286, 1); // EBMLVersion
    uint(&mut header, 0x42F7, 1); // EBMLReadVersion
    uint(&mut header, 0x42F2, 4); // EBMLMaxIDLength
    uint(&mut header, 0x42F3, 8); // EBMLMaxSizeLength
    element(&mut header, 0x4282, b"matroska");
    uint(&mut header, 0x4287, 4);
    uint(&mut header, 0x4285, 2);
    element(&mut file, 0x1A45DFA3, &header);

    let mut segment = Vec::new();
    let mut info = Vec::new();
    uint(&mut info, 0x2AD7B1, 1_000_000); // one millisecond per timestamp unit
    element(&mut info, 0x4489, &(duration_ms as f64).to_be_bytes());
    element(&mut info, 0x4D80, b"farsite");
    element(&mut info, 0x5741, b"farsite");
    element(&mut segment, 0x1549A966, &info);

    let mut track = Vec::new();
    uint(&mut track, 0xD7, 1); // TrackNumber
    uint(&mut track, 0x73C5, 1); // TrackUID
    uint(&mut track, 0x83, 1); // video track
    uint(&mut track, 0x9C, 0); // FlagLacing
    element(&mut track, 0x86, b"V_MJPEG");
    let mut video = Vec::new();
    uint(&mut video, 0xB0, u64::from(width));
    uint(&mut video, 0xBA, u64::from(height));
    element(&mut track, 0xE0, &video);
    let mut tracks = Vec::new();
    element(&mut tracks, 0xAE, &track);
    element(&mut segment, 0x1654AE6B, &tracks);

    for (index, frame) in frames.iter().enumerate() {
        let next_timestamp = frames
            .get(index + 1)
            .map_or(duration_ms, |f| f.timestamp_ms);
        let mut cluster = Vec::new();
        uint(&mut cluster, 0xE7, frame.timestamp_ms);
        let mut block = vec![0x81, 0, 0, 0]; // track 1, relative timestamp 0, no lacing
        block.extend_from_slice(&frame.jpeg);
        let mut group = Vec::new();
        element(&mut group, 0xA1, &block);
        uint(
            &mut group,
            0x9B,
            next_timestamp.saturating_sub(frame.timestamp_ms).max(1),
        );
        element(&mut cluster, 0xA0, &group);
        element(&mut segment, 0x1F43B675, &cluster);
    }
    element(&mut file, 0x18538067, &segment);
    file
}

fn element(out: &mut Vec<u8>, id: u32, data: &[u8]) {
    let id = id.to_be_bytes();
    out.extend_from_slice(&id[id.iter().position(|&b| b != 0).unwrap_or(3)..]);
    let size = data.len() as u64;
    let width = (1..=8)
        .find(|n| size < (1u64 << (7 * n)) - 1)
        .expect("EBML size");
    let encoded = (size | (1u64 << (7 * width))).to_be_bytes();
    out.extend_from_slice(&encoded[8 - width..]);
    out.extend_from_slice(data);
}

fn uint(out: &mut Vec<u8>, id: u32, value: u64) {
    let bytes = value.to_be_bytes();
    element(
        out,
        id,
        &bytes[bytes.iter().position(|&b| b != 0).unwrap_or(7)..],
    );
}
