//! Read-only OS gamepad snapshots. This module never creates or writes to a HID device.

use farsite_game_proto::GameDiagnostic;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Serialize)]
pub struct GamepadRead {
    focused: bool,
    controllers: Vec<ControllerState>,
}

#[derive(Debug, PartialEq, Serialize)]
struct ControllerState {
    index: usize,
    name: String,
    buttons: BTreeMap<String, ButtonState>,
    axes: BTreeMap<String, f32>,
}

#[derive(Debug, PartialEq, Serialize)]
struct ButtonState {
    pressed: bool,
    value: f32,
}

/// Sample controllers visible to the OS without forwarding any input to the game.
#[cfg(target_os = "macos")]
pub fn read_gamepads(pid: u32) -> Result<GamepadRead, GameDiagnostic> {
    Ok(macos::read(pid))
}

#[cfg(not(target_os = "macos"))]
pub fn read_gamepads(_pid: u32) -> Result<GamepadRead, GameDiagnostic> {
    Err(GameDiagnostic {
        code: farsite_game_proto::DiagnosticCode::Unsupported,
        message: "focus-gated gamepad reads are currently available on macOS only".into(),
        target: None,
    })
}

#[cfg(any(target_os = "macos", test))]
fn read_if_focused(
    target_pid: u32,
    mut foreground_pid: impl FnMut() -> Option<u32>,
    sample: impl FnOnce() -> Vec<ControllerState>,
) -> GamepadRead {
    let mut reading = GamepadRead {
        focused: false,
        controllers: Vec::new(),
    };
    if target_pid == 0 || foreground_pid() != Some(target_pid) {
        return reading;
    }
    let controllers = sample();
    // Discard the read if focus changed while collecting it.
    if foreground_pid() == Some(target_pid) {
        reading.focused = true;
        reading.controllers = controllers;
    }
    reading
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use super::*;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;
    use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_game_controller::{GCController, GCDevice};
    use std::sync::Once;

    pub(super) fn read(pid: u32) -> GamepadRead {
        autoreleasepool(|_| {
            read_if_focused(
                pid,
                || {
                    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
                    u32::try_from(app.processIdentifier()).ok()
                },
                controllers,
            )
        })
    }

    fn controllers() -> Vec<ControllerState> {
        static MONITOR: Once = Once::new();
        MONITOR.call_once(|| {
            // SAFETY: this changes event visibility only for the reader process.
            // The game remains frontmost while a reading is permitted.
            // pi-lens-ignore: rust-unsafe-block
            unsafe { GCController::setShouldMonitorBackgroundEvents(true) };
        });
        // Give GameController time to discover devices and deliver values to
        // this short-lived CLI process. The caller rechecks focus afterward.
        // SAFETY: the framework's default run-loop mode is a static constant.
        // pi-lens-ignore: rust-unsafe-block
        unsafe { CFRunLoop::run_in_mode(kCFRunLoopDefaultMode, 0.3, false) };
        // SAFETY: all objects are retained framework objects used within the
        // autorelease pool. We read their current values, not event handlers.
        // pi-lens-ignore: rust-unsafe-block
        unsafe {
            let controllers = GCController::controllers();
            (0..controllers.count())
                .map(|index| {
                    let controller = controllers.objectAtIndex(index);
                    let profile = controller.physicalInputProfile();
                    let buttons = profile.buttons();
                    let button_keys = buttons.allKeys();
                    let axes = profile.axes();
                    let axis_keys = axes.allKeys();
                    ControllerState {
                        index,
                        name: controller.vendorName().map_or_else(
                            || controller.productCategory().to_string(),
                            |name| name.to_string(),
                        ),
                        buttons: (0..button_keys.count())
                            .filter_map(|index| {
                                let name = button_keys.objectAtIndex(index);
                                let button = buttons.objectForKey(&name)?;
                                let value = button.value();
                                value.is_finite().then(|| {
                                    (
                                        name.to_string(),
                                        ButtonState {
                                            pressed: button.isPressed(),
                                            value,
                                        },
                                    )
                                })
                            })
                            .collect(),
                        axes: (0..axis_keys.count())
                            .filter_map(|index| {
                                let name = axis_keys.objectAtIndex(index);
                                let value = axes.objectForKey(&name)?.value();
                                value.is_finite().then(|| (name.to_string(), value))
                            })
                            .collect(),
                    }
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    //! Losing focus must not expose another app's controller activity.
    use super::*;

    fn sample() -> Vec<ControllerState> {
        vec![ControllerState {
            index: 0,
            name: "Fixture controller".into(),
            buttons: BTreeMap::from([(
                "Button A".into(),
                ButtonState {
                    pressed: true,
                    value: 1.0,
                },
            )]),
            axes: BTreeMap::from([("Left Thumbstick X".into(), -0.5)]),
        }]
    }

    #[test]
    fn a_background_game_does_not_read_the_controller() {
        let reading = read_if_focused(42, || Some(12), || panic!("unfocused read"));
        assert!(!reading.focused && reading.controllers.is_empty());
    }

    #[test]
    fn a_foreground_game_reads_button_and_axis_values() {
        let reading = read_if_focused(42, || Some(42), sample);
        assert!(reading.focused);
        assert_eq!(reading.controllers, sample());
    }

    #[test]
    fn focus_loss_discards_a_sample() {
        let mut pids = [42, 12].into_iter();
        let reading = read_if_focused(42, || pids.next(), sample);
        assert!(!reading.focused && reading.controllers.is_empty());
    }
}
