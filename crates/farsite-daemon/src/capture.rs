//! Bounded inline screenshot and timed filmstrip capture helpers shared across
//! `chrome`, `firefox`, and `webkit` engines.

use farsite_paint::{
    RasterTransform, RenderedFrame, compose_filmstrip, mask_frame_rects_scaled, optimize_frame,
    video::{VideoFrame, encode_video_frame, mux_mjpeg_matroska},
};
use farsite_proto::{
    EngineKind, FilmstripStart, InlineCaptureOptions, IpcResponse, Rect, ShotFormat,
};
use serde_json::json;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, task::JoinHandle};

pub const DEFAULT_FILMSTRIP_DURATION_MS: u64 = 1_000;
pub const MAX_FILMSTRIP_DURATION_MS: u64 = 10_000;
pub const DEFAULT_FILMSTRIP_INTERVAL_MS: u64 = 250;
pub const MIN_FILMSTRIP_INTERVAL_MS: u64 = 50;
pub const MAX_FILMSTRIP_FRAMES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilmstripSchedule {
    pub capture_before: bool,
    pub delay_ms: u64,
    pub duration_ms: u64,
    pub interval_ms: u64,
    pub max_frames: usize,
}

impl FilmstripSchedule {
    pub fn from_params(
        start: FilmstripStart,
        duration_ms: Option<u64>,
        interval_ms: Option<u64>,
    ) -> Self {
        let (capture_before, delay_ms) = match start {
            FilmstripStart::Before => (true, 0),
            FilmstripStart::DelayMs(ms) => (false, ms.min(MAX_FILMSTRIP_DURATION_MS)),
        };
        let duration_ms = duration_ms
            .unwrap_or(DEFAULT_FILMSTRIP_DURATION_MS)
            .min(MAX_FILMSTRIP_DURATION_MS);
        let interval_ms = interval_ms
            .unwrap_or(DEFAULT_FILMSTRIP_INTERVAL_MS)
            .max(MIN_FILMSTRIP_INTERVAL_MS);
        Self {
            capture_before,
            delay_ms,
            duration_ms,
            interval_ms,
            max_frames: MAX_FILMSTRIP_FRAMES,
        }
    }

    /// Relative sample offsets (in ms from window start) bounded by `duration_ms` and `max_frames`.
    pub fn sample_offsets_ms(&self, has_pre_frame: bool) -> Vec<u64> {
        let budget = self
            .max_frames
            .saturating_sub(usize::from(has_pre_frame))
            .max(1);
        let mut offsets = Vec::with_capacity(budget);
        let mut t = 0u64;
        while offsets.len() < budget {
            offsets.push(t);
            if t >= self.duration_ms {
                break;
            }
            let next = t.saturating_add(self.interval_ms);
            if next > self.duration_ms {
                break;
            }
            t = next;
        }
        offsets
    }
}

/// Sample frames over a bounded timed window, optionally prepending a pre-action frame.
/// `capture_fn(step_wait_ms)` is called at each tick after waiting `step_wait_ms`.
pub async fn sample_timed_filmstrip<F, Fut>(
    pre_frame: Option<RenderedFrame>,
    schedule: FilmstripSchedule,
    mut capture_fn: F,
) -> Result<Vec<(u64, RenderedFrame)>, String>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<RenderedFrame, String>>,
{
    let started = Instant::now();
    let mut frames: Vec<(u64, RenderedFrame)> = Vec::new();
    let has_pre = pre_frame.is_some();
    if let Some(pre) = pre_frame {
        frames.push((0, pre));
    }

    if schedule.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(schedule.delay_ms)).await;
    }

    let offsets = schedule.sample_offsets_ms(has_pre);
    let mut prev_offset = 0u64;
    for (idx, offset) in offsets.into_iter().enumerate() {
        let step = if idx == 0 {
            schedule.delay_ms
        } else {
            let delta = offset.saturating_sub(prev_offset);
            if delta > 0 {
                tokio::time::sleep(Duration::from_millis(delta)).await;
            }
            delta
        };
        prev_offset = offset;
        let frame = capture_fn(step).await?;
        let ts = if has_pre {
            started.elapsed().as_millis().max(1) as u64
        } else {
            schedule.delay_ms.saturating_add(offset)
        };
        frames.push((ts, frame));
    }

    Ok(frames)
}

pub fn infer_shot_format(out: Option<&str>, default_fmt: ShotFormat) -> ShotFormat {
    if let Some(path) = out {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".png") {
            return ShotFormat::Png;
        }
        if lower.ends_with(".webp") {
            return ShotFormat::Webp;
        }
        if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
            return ShotFormat::Jpeg;
        }
    }
    default_fmt
}

/// Stitch (for filmstrip) or encode a single frame into a compact inline JSON payload.
pub fn encode_inline_capture(
    engine: &str,
    frames: Vec<(u64, RenderedFrame)>,
    cap: &InlineCaptureOptions,
) -> Result<serde_json::Value, String> {
    if frames.is_empty() {
        return Err("no frames captured".into());
    }
    let timestamps_ms: Vec<u64> = frames.iter().map(|(ts, _)| *ts).collect();
    let frame_count = frames.len();
    let final_frame = if cap.filmstrip {
        compose_filmstrip(&frames, 320).map_err(|e| format!("filmstrip compose failed: {e}"))?
    } else {
        frames.into_iter().last().unwrap().1
    };

    let format = infer_shot_format(cap.out.as_deref(), ShotFormat::Jpeg);
    let max_width = cap.max_width.or(Some(1024));
    let optimized = optimize_frame(&final_frame, format, 78, max_width, None)
        .map_err(|e| format!("capture encode failed: {e}"))?;

    let mut payload = json!({
        "engine": engine,
        "format": optimized.format,
        "width": optimized.width,
        "height": optimized.height,
        "bytes": optimized.bytes.len(),
        "filmstrip": cap.filmstrip,
        "frame_count": frame_count,
        "timestamps_ms": timestamps_ms,
    });

    if let Some(ref out_path) = cap.out {
        let path = farsite_proto::normalize_os_path(out_path);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, &optimized.bytes)
            .map_err(|e| format!("failed to write capture to {}: {e}", path.display()))?;
        payload["out_path"] = json!(farsite_proto::format_display_path(&path));
    } else {
        payload["data_uri"] = json!(optimized.to_data_uri());
    }

    Ok(payload)
}

/// Honor the requested screenshot format even when returning inline base64.
pub fn encode_shot_frame(
    shot: &crate::engine_tab::ShotCapture,
    opts: &farsite_proto::ShotOptions,
) -> Result<farsite_paint::OptimizedImage, farsite_paint::PaintError> {
    let max_width = opts.max_width.or_else(|| opts.base64.then_some(1024));
    optimize_frame(
        &shot.frame,
        opts.format,
        opts.quality,
        max_width,
        shot.crop_rect,
    )
}

/// Encode a single frame for `query --include ...,shot`.
pub fn encode_query_shot(engine: &str, frame: &RenderedFrame) -> Result<serde_json::Value, String> {
    let optimized = optimize_frame(frame, ShotFormat::Jpeg, 78, Some(1024), None)
        .map_err(|e| format!("query shot encode failed: {e}"))?;
    Ok(json!({
        "engine": engine,
        "format": optimized.format,
        "width": optimized.width,
        "height": optimized.height,
        "bytes": optimized.bytes.len(),
        "data_uri": optimized.to_data_uri(),
    }))
}

/// Attach an inline capture payload to any non-error `IpcResponse`.
pub fn attach_capture_to_response(
    resp: IpcResponse,
    capture: serde_json::Value,
) -> IpcResponse {
    match resp {
        IpcResponse::Error { .. } => resp,
        IpcResponse::Json { mut value } => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("capture".into(), capture);
                IpcResponse::Json { value }
            } else {
                IpcResponse::Json {
                    value: json!({
                        "result": value,
                        "capture": capture,
                    }),
                }
            }
        }
        IpcResponse::Map(map) => {
            let text = map.format_compact();
            IpcResponse::Json {
                value: json!({
                    "result": map,
                    "text": text,
                    "capture": capture,
                }),
            }
        }
        IpcResponse::Zoom(view) => {
            let text = view.format_compact();
            IpcResponse::Json {
                value: json!({
                    "result": view,
                    "text": text,
                    "capture": capture,
                }),
            }
        }
        IpcResponse::Diff { diff, diagnostic } => {
            let text = diff.format_compact();
            IpcResponse::Json {
                value: json!({
                    "result": diff,
                    "diagnostic": diagnostic,
                    "text": text,
                    "capture": capture,
                }),
            }
        }
        IpcResponse::Text { content } => IpcResponse::Json {
            value: json!({
                "text": content,
                "capture": capture,
            }),
        },
    }
}

// Video recording retains a bounded compressed frame buffer per recording. Chrome feeds
// screencast events into it; the daemon's timer can sample other engines at 5 fps.
const VIDEO_INTERVAL_MS: u64 = 200;
const VIDEO_MAX_FRAMES: usize = 1_500;
const VIDEO_MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug)]
struct VideoBuffer {
    frames: Vec<VideoFrame>,
    bytes: usize,
    width: u32,
    height: u32,
    truncated: bool,
}

impl VideoBuffer {
    fn push(
        &mut self,
        timestamp_ms: u64,
        mut frame: RenderedFrame,
        css_width: f32,
        masks: &[Rect],
    ) -> Result<(), String> {
        if self.truncated {
            return Ok(());
        }
        let transform = RasterTransform::for_capture(&frame, css_width, 0.0, 0.0);
        mask_frame_rects_scaled(&mut frame, masks, transform);
        let jpeg = encode_video_frame(frame, self.width, self.height).map_err(|e| e.to_string())?;
        if self.frames.len() >= VIDEO_MAX_FRAMES || self.bytes + jpeg.len() > VIDEO_MAX_BYTES {
            self.truncated = true;
        } else {
            self.bytes += jpeg.len();
            self.frames.push(VideoFrame { timestamp_ms, jpeg });
        }
        Ok(())
    }
}

/// Session-owned video recorder. Stop is retryable when output writing fails.
#[derive(Debug)]
pub struct VideoRecorder {
    path: PathBuf,
    pub engine: EngineKind,
    pub tab_id: u64,
    masks: Vec<Rect>,
    started: Instant,
    stopped_ms: Option<u64>,
    buffer: Arc<Mutex<VideoBuffer>>,
    stop_worker: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<Result<(), String>>>,
    worker_error: Option<String>,
}

impl VideoRecorder {
    pub fn new(
        out: &str,
        engine: EngineKind,
        tab_id: u64,
        first: RenderedFrame,
        css_width: f32,
        masks: Vec<Rect>,
    ) -> Result<Self, String> {
        let path = farsite_proto::normalize_os_path(out);
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "webm" | "mp4" | "mkv") {
            return Err("video output must end in .webm, .mp4 or .mkv".into());
        }
        if first.width == 0 || first.height == 0 {
            return Err("empty video frame".into());
        }
        let scale = (960.0 / first.width as f64)
            .min(540.0 / first.height as f64)
            .min(1.0);
        let mut buffer = VideoBuffer {
            frames: Vec::new(),
            bytes: 0,
            width: (first.width as f64 * scale).round().max(1.0) as u32,
            height: (first.height as f64 * scale).round().max(1.0) as u32,
            truncated: false,
        };
        buffer.push(0, first, css_width, &masks)?;
        Ok(Self {
            path,
            engine,
            tab_id,
            masks,
            started: Instant::now(),
            stopped_ms: None,
            buffer: Arc::new(Mutex::new(buffer)),
            stop_worker: None,
            worker: None,
            worker_error: None,
        })
    }

    pub fn sample_due(&self) -> bool {
        if self.worker.is_some() || self.stopped_ms.is_some() {
            return false;
        }
        let buffer = self.buffer.lock().expect("video buffer");
        !buffer.truncated
            && buffer
                .frames
                .last()
                .is_none_or(|f| self.elapsed_ms() >= f.timestamp_ms + VIDEO_INTERVAL_MS)
    }

    fn elapsed_ms(&self) -> u64 {
        self.stopped_ms
            .unwrap_or_else(|| self.started.elapsed().as_millis() as u64)
    }

    pub fn sample(&mut self, frame: RenderedFrame, css_width: f32) -> Result<(), String> {
        if !self.sample_due() {
            return Ok(());
        }
        self.buffer.lock().expect("video buffer").push(
            self.elapsed_ms(),
            frame,
            css_width,
            &self.masks,
        )
    }

    /// Start a Chrome screencast on the tab's independent CDP connection.
    pub async fn start_screencast(
        &mut self,
        cdp: farsite_cdp::CdpConnection,
        session_id: String,
        css_width: f32,
    ) -> Result<(), String> {
        let mut events = cdp.subscribe();
        cdp.send(
            Some(&session_id),
            "Page.startScreencast",
            json!({"format": "jpeg", "quality": 80, "maxWidth": 960, "maxHeight": 540, "everyNthFrame": 1}),
        )
        .await
        .map_err(|e| e.to_string())?;
        let (stop, mut stopped) = oneshot::channel();
        self.stop_worker = Some(stop);
        let buffer = Arc::clone(&self.buffer);
        let masks = self.masks.clone();
        let started = self.started;
        self.worker = Some(tokio::spawn(async move {
            let result = loop {
                tokio::select! {
                    _ = &mut stopped => break Ok(()),
                    event = events.recv() => {
                        let event = match event {
                            Ok(event) => event,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(e) => break Err(e.to_string()),
                        };
                        if event.session_id.as_deref() != Some(&session_id) || event.method != "Page.screencastFrame" { continue; }
                        let ack = cdp.send(Some(&session_id), "Page.screencastFrameAck", json!({"sessionId": event.params["sessionId"]})).await;
                        if let Err(e) = ack { break Err(e.to_string()); }
                        let timestamp = started.elapsed().as_millis() as u64;
                        {
                            let buf = buffer.lock().expect("video buffer");
                            if buf.truncated { break Ok(()); }
                            if buf.frames.last().is_some_and(|f| timestamp < f.timestamp_ms + VIDEO_INTERVAL_MS) { continue; }
                        }
                        let Some(data) = event.params["data"].as_str() else { continue; };
                        use base64::Engine as _;
                        let result = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())
                            .and_then(|bytes| farsite_paint::decode_image_to_frame(&bytes).map_err(|e| e.to_string()))
                            .and_then(|frame| buffer.lock().expect("video buffer").push(timestamp, frame, css_width, &masks));
                        if let Err(e) = result { break Err(e); }
                    }
                }
            };
            let stop_result = cdp
                .send(Some(&session_id), "Page.stopScreencast", json!({}))
                .await
                .map_err(|e| e.to_string());
            result.and(stop_result.map(|_| ()))
        }));
        Ok(())
    }

    pub fn status(&self) -> serde_json::Value {
        let buffer = self.buffer.lock().expect("video buffer");
        json!({"recording": self.stopped_ms.is_none(), "path": farsite_proto::format_display_path(&self.path),
            "frames": buffer.frames.len(), "duration_ms": self.elapsed_ms(), "truncated": buffer.truncated,
            "capture_finished": self.worker.as_ref().is_some_and(|worker| worker.is_finished())})
    }

    pub async fn stop(&mut self) -> Result<serde_json::Value, String> {
        if self.stopped_ms.is_none() {
            self.stopped_ms = Some(self.elapsed_ms());
            if let Some(stop) = self.stop_worker.take() {
                let _ = stop.send(());
            }
        }
        if let Some(worker) = self.worker.as_mut() {
            self.worker_error = worker.await.map_err(|e| e.to_string()).and_then(|r| r).err();
            self.worker = None;
        }
        let path = self.path.clone();
        let buffer = Arc::clone(&self.buffer);
        let elapsed = self.elapsed_ms();
        let worker_error = self.worker_error.clone();
        tokio::task::spawn_blocking(move || {
            let (bytes, frames, duration_ms, truncated) = {
                let buffer = buffer.lock().expect("video buffer");
                let last = buffer.frames.last().ok_or("no video frames captured")?.timestamp_ms;
                let duration_ms = if buffer.truncated || worker_error.is_some() {
                    last + VIDEO_INTERVAL_MS
                } else {
                    elapsed.max(last + 1)
                };
                let bytes = mux_mjpeg_matroska(&buffer.frames, buffer.width, buffer.height, duration_ms);
                (bytes, buffer.frames.len(), duration_ms, buffer.truncated)
            };
            let (path, codec, encoder) = write_video(&path, &bytes)?;
            Ok(json!({
                "path": farsite_proto::format_display_path(&path), "frames": frames,
                "duration_ms": duration_ms, "codec": codec, "encoder": encoder,
                "truncated": truncated, "capture_error": worker_error,
            }))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

fn write_video(
    path: &Path,
    matroska: &[u8],
) -> Result<(PathBuf, &'static str, &'static str), String> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (encoder, codec, container) = match extension.as_str() {
        "webm" => ("libvpx-vp9", "vp9", "webm"),
        "mp4" => ("libx264", "h264", "mp4"),
        _ => ("", "mjpeg", "matroska"),
    };
    if !encoder.is_empty() {
        // Use a sibling temporary output so failed ffmpeg attempts cannot leave a bogus video.
        let mut nonce = [0u8; 8];
        getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
        let staged = std::path::absolute(path).map_err(|e| e.to_string())?
            .with_extension(format!("{:016x}.{}", u64::from_le_bytes(nonce), extension));
        let mut cmd = Command::new("ffmpeg");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let child = cmd
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "matroska",
                "-i",
                "pipe:0",
                "-an",
                "-vf",
                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                "-pix_fmt",
                "yuv420p",
                "-fps_mode",
                "vfr",
                "-c:v",
                encoder,
                "-f",
                container,
            ])
            .arg(&staged)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            let written = child
                .stdin
                .take()
                .expect("piped ffmpeg stdin")
                .write_all(matroska);
            let status = child.wait();
            if written.is_ok() && status.is_ok_and(|s| s.success()) {
                let renamed = std::fs::rename(&staged, path);
                if renamed.is_err() {
                    let _ = std::fs::remove_file(&staged);
                }
                renamed.map_err(|e| e.to_string())?;
                return Ok((path.to_owned(), codec, "ffmpeg"));
            }
            let _ = std::fs::remove_file(&staged);
        }
    }
    let fallback = path.with_extension("mkv");
    std::fs::write(&fallback, matroska).map_err(|e| e.to_string())?;
    Ok((fallback, "mjpeg", "rust"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_base64_uses_requested_format() {
        let shot = crate::engine_tab::ShotCapture {
            frame: RenderedFrame {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
            },
            crop_rect: None,
            annotated_count: 0,
            generation: 1,
            frame_count: 1,
            tab_id: 1,
        };
        let opts = farsite_proto::ShotOptions {
            base64: true,
            format: ShotFormat::Png,
            ..Default::default()
        };
        let result = encode_shot_frame(&shot, &opts).unwrap();
        assert_eq!(result.mime, "image/png");
        assert!(result.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn stored_video_frame_is_masked_before_encoding() {
        let mut buffer = VideoBuffer {
            frames: Vec::new(),
            bytes: 0,
            width: 64,
            height: 64,
            truncated: false,
        };
        let frame = RenderedFrame {
            width: 64,
            height: 64,
            rgba: vec![255; 64 * 64 * 4],
        };
        let mask = Rect {
            x: 8.0,
            y: 8.0,
            width: 16.0,
            height: 16.0,
        };
        buffer.push(0, frame, 32.0, &[mask]).unwrap();
        let output = farsite_paint::decode_image_to_frame(&buffer.frames[0].jpeg).unwrap();
        let offset = (32 * 64 + 32) * 4;
        let pixel = &output.rgba[offset..offset + 4];
        assert!(pixel[0] > 200 && pixel[1] < 30 && pixel[2] > 200);
    }

    #[test]
    fn mkv_video_uses_the_rust_fallback() {
        let sandbox = farsite_testkit::TestSandbox::new("video-fallback");
        let requested = sandbox.file("capture.mkv");
        let bytes = b"matroska fallback bytes";
        let (path, codec, encoder) = write_video(&requested, bytes).unwrap();
        assert_eq!(path, requested);
        assert_eq!((codec, encoder), ("mjpeg", "rust"));
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}
