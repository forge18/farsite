//! Consolidated `farsite-paint` lifecycle, headed input forwarding, and offscreen rendering tests.

use farsite_dom::SimDocument;
use farsite_layout::{bounding_rect, is_ancestor_or_self};
use farsite_paint::{
    ChromelessWindowConfig, DispatchReport, InputSink, MouseButton, PaintBackend, PaintError,
    RenderedFrame, SurfaceDriver, ViewportHost, ViewportInput, ViewportMode, annotate_frame,
    collect_annotation_targets, dispatch_to_document, encode_png, render_rgba,
};
use std::path::PathBuf;

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join("fixtures/corpus")
}

#[derive(Default)]
struct RecordingSurfaceDriver {
    next_id: u64,
    open_windows: Vec<(u64, u32, u32)>,
    presented_sizes: Vec<(u32, u32)>,
    closed_windows: Vec<u64>,
}

impl SurfaceDriver for RecordingSurfaceDriver {
    fn open(&mut self, config: &ChromelessWindowConfig) -> Result<u64, PaintError> {
        self.next_id += 1;
        let id = self.next_id;
        let _attrs = config.to_winit_attributes();
        self.open_windows.push((id, config.width, config.height));
        Ok(id)
    }

    fn present(&mut self, _window_id: u64, frame: &RenderedFrame) -> Result<(), PaintError> {
        assert!(frame.has_non_empty_pixels());
        self.presented_sizes.push((frame.width, frame.height));
        Ok(())
    }

    fn resize(&mut self, window_id: u64, width: u32, height: u32) -> Result<(), PaintError> {
        if let Some(entry) = self.open_windows.iter_mut().find(|(id, _, _)| *id == window_id) {
            entry.1 = width;
            entry.2 = height;
        }
        Ok(())
    }

    fn close(&mut self, window_id: u64) -> Result<(), PaintError> {
        self.open_windows.retain(|(id, _, _)| *id != window_id);
        self.closed_windows.push(window_id);
        Ok(())
    }
}

#[derive(Default)]
struct RecordingSink {
    events: Vec<DispatchReport>,
}

impl InputSink for RecordingSink {
    fn on_trusted_input(&mut self, report: DispatchReport) {
        self.events.push(report);
    }
}

#[test]
fn attach_resize_detach_preserves_live_document_state_and_skips_headless_paint() {
    let html = r#"<!doctype html><html><body><h1 id="h">Live Tab</h1><button id="b">Click</button></body></html>"#;
    let mut doc = SimDocument::from_html(html, "http://localhost/live", 640, 480);
    let h = doc.get_element_by_id("h").unwrap();
    doc.mutate().set_attribute(h, "data-live", "yes");
    let gen_before = doc.generation();

    let mut host = ViewportHost::new(RecordingSurfaceDriver::default(), PaintBackend::Cpu);
    assert_eq!(host.mode(), &ViewportMode::Headless);
    host.present_frame(&mut doc).unwrap();
    assert_eq!(host.presented_frames(), 0);

    let win_id = host
        .attach(&mut doc, ChromelessWindowConfig { title: "farsite".into(), width: 640, height: 480, decorations: false })
        .unwrap();
    assert!(host.is_attached() && host.presented_frames() == 1);

    host.resize(&mut doc, 800, 600).unwrap();
    assert_eq!(host.driver().presented_sizes, vec![(640, 480), (800, 600)]);

    host.detach().unwrap();
    assert_eq!(host.mode(), &ViewportMode::Headless);
    assert_eq!(host.driver().closed_windows, vec![win_id]);
    assert_eq!((doc.generation(), doc.attr_value(h, "data-live")), (gen_before, Some("yes")));

    host.present_frame(&mut doc).unwrap();
    assert_eq!(host.presented_frames(), 2);
}

#[test]
fn forwards_trusted_pointer_scroll_and_keyboard_inputs_to_hit_targets() {
    let html = r#"<!doctype html><html><head><style>
        body { margin: 0; }
        #btn { position: absolute; left: 40px; top: 60px; width: 140px; height: 40px; }
    </style></head><body><button id="btn">Submit</button></body></html>"#;
    let doc = SimDocument::from_html(html, "http://localhost/input", 640, 480);
    let btn = doc.get_element_by_id("btn").unwrap();
    let rect = bounding_rect(&doc, btn).unwrap();
    let (cx, cy) = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
    let mut sink = RecordingSink::default();

    let down = dispatch_to_document(&doc, ViewportInput::PointerDown { x: cx, y: cy, button: MouseButton::Left }, &mut sink);
    assert!(down.trusted && is_ancestor_or_self(&doc, btn, down.hit_node.unwrap()));
    assert_eq!(down.hit_ref.unwrap().generation, doc.generation());

    let scroll = dispatch_to_document(&doc, ViewportInput::Scroll { x: cx, y: cy, dx: 0.0, dy: 120.0 }, &mut sink);
    assert!(scroll.trusted && scroll.hit_node.is_some());

    let key = dispatch_to_document(&doc, ViewportInput::KeyDown { key: "Enter".into(), text: Some("\n".into()) }, &mut sink);
    assert!(key.trusted && sink.events.len() == 3);
}

#[test]
fn offscreen_renders_corpus_pages_to_valid_png_cpu_and_auto() {
    let corpus = corpus_dir();
    for file in ["01-static-article.html", "04-cookie-overlay.html", "06-data-table.html"] {
        let html = std::fs::read_to_string(corpus.join(file)).expect("read corpus file");
        let mut doc = SimDocument::from_html(&html, format!("http://localhost/{file}"), 800, 600);
        let cpu = render_rgba(&mut doc, PaintBackend::Cpu).expect("CPU render");
        assert_eq!((cpu.width, cpu.height, cpu.rgba.len()), (800, 600, 800 * 600 * 4));
        assert!(cpu.has_non_empty_pixels() && cpu.has_visual_variance());
        assert!(encode_png(&cpu).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));

        let auto = render_rgba(&mut doc, PaintBackend::Auto).expect("Auto render");
        assert_eq!((auto.width, auto.height), (800, 600));
        assert!(auto.has_non_empty_pixels());
    }
}

#[test]
fn annotated_shot_stamps_bounding_boxes_and_ref_badges() {
    let html = std::fs::read_to_string(corpus_dir().join("04-cookie-overlay.html")).unwrap();
    let mut doc = SimDocument::from_html(&html, "http://localhost/04-cookie-overlay.html", 800, 600);
    let targets = collect_annotation_targets(&doc);
    assert!(targets.len() >= 2 && targets.iter().any(|t| t.occluded) && targets.iter().any(|t| !t.occluded));

    let baseline = render_rgba(&mut doc, PaintBackend::Cpu).expect("render base");
    let mut annotated = baseline.clone();
    annotate_frame(&mut annotated, &targets);
    assert_ne!(baseline.rgba, annotated.rgba);
    assert!(encode_png(&annotated).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
}
