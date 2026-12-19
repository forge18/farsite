//! Bounded inline screenshot and timed filmstrip capture helpers shared across
//! `native`, `chrome`, and `firefox` engines.

use farsite_paint::{RenderedFrame, compose_filmstrip, optimize_frame};
use farsite_proto::{
    FilmstripStart, InlineCaptureOptions, IpcResponse, ShotFormat,
};
use serde_json::json;
use std::future::Future;
use std::time::{Duration, Instant};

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
