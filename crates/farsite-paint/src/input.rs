//! Viewport input forwarding from an attached chromeless `winit` window into the trusted input pipeline.

use farsite_dom::{DomNodeId, SimDocument};
use farsite_layout::hit_test;
use farsite_proto::SnapshotRef;
use winit::event::{ElementState, MouseButton as WinitMouseButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::Key;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ViewportInput {
    PointerMove { x: f32, y: f32 },
    PointerDown { x: f32, y: f32, button: MouseButton },
    PointerUp { x: f32, y: f32, button: MouseButton },
    Scroll { x: f32, y: f32, dx: f32, dy: f32 },
    KeyDown { key: String, text: Option<String> },
    KeyUp { key: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DispatchReport {
    pub hit_node: Option<DomNodeId>,
    pub hit_ref: Option<SnapshotRef>,
    pub trusted: bool,
    pub event: ViewportInput,
}

pub trait InputSink {
    fn on_trusted_input(&mut self, report: DispatchReport);
}

/// Translate a raw `winit::event::WindowEvent` into a normalized [`ViewportInput`].
pub fn from_winit_window_event(
    event: &WindowEvent,
    cursor_pos: &mut (f32, f32),
) -> Option<ViewportInput> {
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            *cursor_pos = (position.x as f32, position.y as f32);
            Some(ViewportInput::PointerMove {
                x: cursor_pos.0,
                y: cursor_pos.1,
            })
        }
        WindowEvent::MouseInput { state, button, .. } => {
            let btn = match button {
                WinitMouseButton::Left => MouseButton::Left,
                WinitMouseButton::Right => MouseButton::Right,
                WinitMouseButton::Middle => MouseButton::Middle,
                _ => return None,
            };
            let (x, y) = *cursor_pos;
            Some(match state {
                ElementState::Pressed => ViewportInput::PointerDown { x, y, button: btn },
                ElementState::Released => ViewportInput::PointerUp { x, y, button: btn },
            })
        }
        WindowEvent::MouseWheel { delta, .. } => {
            let (dx, dy) = match delta {
                MouseScrollDelta::LineDelta(x, y) => (*x * 40.0, *y * 40.0),
                MouseScrollDelta::PixelDelta(pos) => (pos.x as f32, pos.y as f32),
            };
            Some(ViewportInput::Scroll {
                x: cursor_pos.0,
                y: cursor_pos.1,
                dx,
                dy,
            })
        }
        WindowEvent::KeyboardInput { event, .. } => {
            let key = match &event.logical_key {
                Key::Character(s) => s.to_string(),
                Key::Named(named) => format!("{named:?}"),
                _ => "Unidentified".to_string(),
            };
            match event.state {
                ElementState::Pressed => Some(ViewportInput::KeyDown {
                    key,
                    text: event.text.as_ref().map(|t| t.to_string()),
                }),
                ElementState::Released => Some(ViewportInput::KeyUp { key }),
            }
        }
        _ => None,
    }
}

/// Resolve spatial hit target against `SimDocument` and emit a trusted [`DispatchReport`].
pub fn dispatch_to_document(
    doc: &SimDocument,
    input: ViewportInput,
    sink: &mut impl InputSink,
) -> DispatchReport {
    let hit_node = match &input {
        ViewportInput::PointerMove { x, y }
        | ViewportInput::PointerDown { x, y, .. }
        | ViewportInput::PointerUp { x, y, .. }
        | ViewportInput::Scroll { x, y, .. } => hit_test(doc, *x, *y),
        ViewportInput::KeyDown { .. } | ViewportInput::KeyUp { .. } => {
            doc.base().get_focussed_node_id()
        }
    };
    let hit_ref = hit_node.map(|id| doc.snapshot_ref(id));
    let report = DispatchReport {
        hit_node,
        hit_ref,
        trusted: true,
        event: input,
    };
    sink.on_trusted_input(report.clone());
    report
}
