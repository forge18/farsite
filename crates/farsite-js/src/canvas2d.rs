//! Native pure-Rust HTML `<canvas>` 2D rasterizer backing `CanvasRenderingContext2D`
//! inside QuickJS-ng (`--engine native`) and compositing onto `farsite-paint` screenshots.

use base64::Engine as _;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct CanvasSurface {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
struct CanvasState {
    fill_style: [u8; 4],
    stroke_style: [u8; 4],
    line_width: f32,
    global_alpha: f32,
    tx: f32,
    ty: f32,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            fill_style: [0, 0, 0, 255],
            stroke_style: [0, 0, 0, 255],
            line_width: 1.0,
            global_alpha: 1.0,
            tx: 0.0,
            ty: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
enum PathSeg {
    Move(f32, f32),
    Line(f32, f32),
    Circle(f32, f32, f32),
    Rect(f32, f32, f32, f32),
}

#[derive(Debug, Clone)]
pub struct Canvas2dContext {
    pub surface: CanvasSurface,
    state: CanvasState,
    stack: Vec<CanvasState>,
    path: Vec<PathSeg>,
}

impl Canvas2dContext {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        Self {
            surface: CanvasSurface {
                width: w,
                height: h,
                rgba: vec![0u8; (w as usize) * (h as usize) * 4],
            },
            state: CanvasState::default(),
            stack: Vec::new(),
            path: Vec::new(),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        if self.surface.width != w || self.surface.height != h {
            self.surface.width = w;
            self.surface.height = h;
            self.surface.rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        }
    }

    pub fn set_fill_style(&mut self, css: &str) {
        if let Some(c) = parse_css_color(css) {
            self.state.fill_style = c;
        }
    }

    pub fn set_stroke_style(&mut self, css: &str) {
        if let Some(c) = parse_css_color(css) {
            self.state.stroke_style = c;
        }
    }

    pub fn set_line_width(&mut self, w: f32) {
        if w > 0.0 && w.is_finite() {
            self.state.line_width = w;
        }
    }

    pub fn set_global_alpha(&mut self, a: f32) {
        if a.is_finite() {
            self.state.global_alpha = a.clamp(0.0, 1.0);
        }
    }

    pub fn save(&mut self) {
        self.stack.push(self.state.clone());
    }

    pub fn restore(&mut self) {
        if let Some(prev) = self.stack.pop() {
            self.state = prev;
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.state.tx += dx;
        self.state.ty += dy;
    }

    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let x0 = (x + self.state.tx).floor().max(0.0) as u32;
        let y0 = (y + self.state.ty).floor().max(0.0) as u32;
        let x1 = ((x + self.state.tx + w).ceil().max(0.0) as u32).min(self.surface.width);
        let y1 = ((y + self.state.ty + h).ceil().max(0.0) as u32).min(self.surface.height);
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = ((py as usize) * (self.surface.width as usize) + (px as usize)) * 4;
                self.surface.rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let color = self.effective_color(self.state.fill_style);
        self.paint_rect(x + self.state.tx, y + self.state.ty, w, h, color);
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let color = self.effective_color(self.state.stroke_style);
        let lw = self.state.line_width.max(1.0);
        let rx = x + self.state.tx;
        let ry = y + self.state.ty;
        self.paint_rect(rx, ry, w, lw, color);
        self.paint_rect(rx, ry + h - lw, w, lw, color);
        self.paint_rect(rx, ry, lw, h, color);
        self.paint_rect(rx + w - lw, ry, lw, h, color);
    }

    pub fn begin_path(&mut self) {
        self.path.clear();
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.path.push(PathSeg::Move(x + self.state.tx, y + self.state.ty));
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.path.push(PathSeg::Line(x + self.state.tx, y + self.state.ty));
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.path
            .push(PathSeg::Rect(x + self.state.tx, y + self.state.ty, w, h));
    }

    pub fn arc(&mut self, cx: f32, cy: f32, r: f32) {
        self.path
            .push(PathSeg::Circle(cx + self.state.tx, cy + self.state.ty, r.abs()));
    }

    pub fn fill(&mut self) {
        let color = self.effective_color(self.state.fill_style);
        let segs = self.path.clone();
        let mut poly: Vec<(f32, f32)> = Vec::new();
        for seg in segs {
            match seg {
                PathSeg::Move(x, y) | PathSeg::Line(x, y) => poly.push((x, y)),
                PathSeg::Rect(x, y, w, h) => self.paint_rect(x, y, w, h, color),
                PathSeg::Circle(cx, cy, r) => self.paint_circle(cx, cy, r, color),
            }
        }
        if poly.len() >= 3 {
            self.fill_polygon(&poly, color);
        }
    }

    pub fn stroke(&mut self) {
        let color = self.effective_color(self.state.stroke_style);
        let lw = self.state.line_width.max(1.0);
        let segs = self.path.clone();
        let mut cur: Option<(f32, f32)> = None;
        for seg in segs {
            match seg {
                PathSeg::Move(x, y) => cur = Some((x, y)),
                PathSeg::Line(x, y) => {
                    if let Some((x0, y0)) = cur {
                        self.paint_line(x0, y0, x, y, lw, color);
                    }
                    cur = Some((x, y));
                }
                PathSeg::Rect(x, y, w, h) => {
                    self.paint_rect(x, y, w, lw, color);
                    self.paint_rect(x, y + h - lw, w, lw, color);
                    self.paint_rect(x, y, lw, h, color);
                    self.paint_rect(x + w - lw, y, lw, h, color);
                }
                PathSeg::Circle(cx, cy, r) => self.stroke_circle(cx, cy, r, lw, color),
            }
        }
    }

    pub fn fill_text(&mut self, text: &str, x: f32, y: f32) {
        let color = self.effective_color(self.state.fill_style);
        let mut cx = (x + self.state.tx).round() as i32;
        let cy = (y + self.state.ty).round() as i32 - 7;
        for ch in text.chars() {
            if !ch.is_whitespace() {
                self.paint_rect(cx as f32, cy as f32, 4.0, 6.0, color);
            }
            cx += 6;
        }
    }

    pub fn get_image_data(&self, x: i32, y: i32, w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
        for dy in 0..h {
            for dx in 0..w {
                let sx = x + dx as i32;
                let sy = y + dy as i32;
                if sx >= 0
                    && sy >= 0
                    && (sx as u32) < self.surface.width
                    && (sy as u32) < self.surface.height
                {
                    let sidx = ((sy as usize) * (self.surface.width as usize) + (sx as usize)) * 4;
                    let didx = ((dy as usize) * (w as usize) + (dx as usize)) * 4;
                    out[didx..didx + 4].copy_from_slice(&self.surface.rgba[sidx..sidx + 4]);
                }
            }
        }
        out
    }

    pub fn put_image_data(&mut self, data: &[u8], w: u32, h: u32, dx: i32, dy: i32) {
        for sy in 0..h {
            for sx in 0..w {
                let tx = dx + sx as i32;
                let ty = dy + sy as i32;
                if tx >= 0
                    && ty >= 0
                    && (tx as u32) < self.surface.width
                    && (ty as u32) < self.surface.height
                {
                    let sidx = ((sy as usize) * (w as usize) + (sx as usize)) * 4;
                    if sidx + 4 <= data.len() {
                        let didx =
                            ((ty as usize) * (self.surface.width as usize) + (tx as usize)) * 4;
                        self.surface.rgba[didx..didx + 4].copy_from_slice(&data[sidx..sidx + 4]);
                    }
                }
            }
        }
    }

    pub fn to_png_data_url(&self) -> Result<String, String> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, self.surface.width, self.surface.height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc
                .write_header()
                .map_err(|e| format!("PNG header error: {e}"))?;
            writer
                .write_image_data(&self.surface.rgba)
                .map_err(|e| format!("PNG write error: {e}"))?;
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&out);
        Ok(format!("data:image/png;base64,{b64}"))
    }

    fn effective_color(&self, base: [u8; 4]) -> [u8; 4] {
        let a = ((base[3] as f32) * self.state.global_alpha).round().clamp(0.0, 255.0) as u8;
        [base[0], base[1], base[2], a]
    }

    fn blend_pixel(&mut self, x: i32, y: i32, src: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.surface.width as i32 || y >= self.surface.height as i32 {
            return;
        }
        let idx = ((y as usize) * (self.surface.width as usize) + (x as usize)) * 4;
        if src[3] == 255 {
            self.surface.rgba[idx..idx + 4].copy_from_slice(&src);
            return;
        }
        if src[3] == 0 {
            return;
        }
        let sa = src[3] as f32 / 255.0;
        let da = self.surface.rgba[idx + 3] as f32 / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            return;
        }
        for (c, &sc_u8) in src.iter().enumerate().take(3) {
            let sc = sc_u8 as f32;
            let dc = self.surface.rgba[idx + c] as f32;
            self.surface.rgba[idx + c] =
                ((sc * sa + dc * da * (1.0 - sa)) / out_a).round().clamp(0.0, 255.0) as u8;
        }
        self.surface.rgba[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    fn paint_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
        let x0 = x.floor().max(0.0) as i32;
        let y0 = y.floor().max(0.0) as i32;
        let x1 = (x + w).ceil().min(self.surface.width as f32) as i32;
        let y1 = (y + h).ceil().min(self.surface.height as f32) as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend_pixel(px, py, color);
            }
        }
    }

    fn paint_circle(&mut self, cx: f32, cy: f32, r: f32, color: [u8; 4]) {
        let r2 = r * r;
        let x0 = (cx - r).floor().max(0.0) as i32;
        let y0 = (cy - r).floor().max(0.0) as i32;
        let x1 = (cx + r).ceil().min(self.surface.width as f32) as i32;
        let y1 = (cy + r).ceil().min(self.surface.height as f32) as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                if dx * dx + dy * dy <= r2 {
                    self.blend_pixel(px, py, color);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, lw: f32, color: [u8; 4]) {
        let outer = (r + lw * 0.5).powi(2);
        let inner = (r - lw * 0.5).max(0.0).powi(2);
        let bound = r + lw;
        let x0 = (cx - bound).floor().max(0.0) as i32;
        let y0 = (cy - bound).floor().max(0.0) as i32;
        let x1 = (cx + bound).ceil().min(self.surface.width as f32) as i32;
        let y1 = (cy + bound).ceil().min(self.surface.height as f32) as i32;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let dx = (px as f32 + 0.5) - cx;
                let dy = (py as f32 + 0.5) - cy;
                let d2 = dx * dx + dy * dy;
                if d2 <= outer && d2 >= inner {
                    self.blend_pixel(px, py, color);
                }
            }
        }
    }

    fn paint_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, lw: f32, color: [u8; 4]) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).ceil().max(1.0) as i32;
        let radius = (lw * 0.5).max(0.5);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let px = x0 + (x1 - x0) * t;
            let py = y0 + (y1 - y0) * t;
            if radius <= 0.75 {
                self.blend_pixel(px.round() as i32, py.round() as i32, color);
            } else {
                self.paint_circle(px, py, radius, color);
            }
        }
    }

    fn fill_polygon(&mut self, pts: &[(f32, f32)], color: [u8; 4]) {
        let min_y = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min).floor().max(0.0) as i32;
        let max_y = pts
            .iter()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.surface.height as f32) as i32;
        let n = pts.len();
        for y in min_y..max_y {
            let fy = y as f32 + 0.5;
            let mut xs = Vec::new();
            for i in 0..n {
                let (x1, y1) = pts[i];
                let (x2, y2) = pts[(i + 1) % n];
                if (y1 <= fy && y2 > fy) || (y2 <= fy && y1 > fy) {
                    let t = (fy - y1) / (y2 - y1);
                    xs.push(x1 + t * (x2 - x1));
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for pair in xs.as_chunks::<2>().0 {
                let x0 = pair[0].floor().max(0.0) as i32;
                let x1 = pair[1].ceil().min(self.surface.width as f32) as i32;
                for x in x0..x1 {
                    self.blend_pixel(x, y, color);
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Canvas2dStore {
    contexts: HashMap<u64, Canvas2dContext>,
}

impl Canvas2dStore {
    pub fn get_or_create(&mut self, node_id: u64, width: u32, height: u32) -> &mut Canvas2dContext {
        self.contexts
            .entry(node_id)
            .or_insert_with(|| Canvas2dContext::new(width, height))
    }

    pub fn snapshot_surfaces(&self) -> Vec<(u64, CanvasSurface)> {
        self.contexts
            .iter()
            .map(|(&id, ctx)| (id, ctx.surface.clone()))
            .collect()
    }
}

pub fn parse_css_color(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "black" => return Some([0, 0, 0, 255]),
        "white" => return Some([255, 255, 255, 255]),
        "red" => return Some([255, 0, 0, 255]),
        "green" => return Some([0, 128, 0, 255]),
        "lime" => return Some([0, 255, 0, 255]),
        "blue" => return Some([0, 0, 255, 255]),
        "yellow" => return Some([255, 255, 0, 255]),
        "orange" => return Some([255, 165, 0, 255]),
        "purple" => return Some([128, 0, 128, 255]),
        "cyan" => return Some([0, 255, 255, 255]),
        "magenta" => return Some([255, 0, 255, 255]),
        "gray" | "grey" => return Some([128, 128, 128, 255]),
        "transparent" => return Some([0, 0, 0, 0]),
        _ => {}
    }

    if let Some(hex) = s.strip_prefix('#') {
        let bytes = hex.as_bytes();
        return match bytes.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some([r, g, b, 255])
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some([r, g, b, 255])
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some([r, g, b, a])
            }
            _ => None,
        };
    }

    if let Some(inner) = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))
        .and_then(|v| v.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let g = parts[1].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let b = parts[2].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let a = if parts.len() >= 4 {
                (parts[3].parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
            } else {
                255
            };
            return Some([r, g, b, a]);
        }
    }

    None
}
