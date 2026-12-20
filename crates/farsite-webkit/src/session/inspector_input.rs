use super::WebKitTab;
use crate::pipe::transport;
use crate::transport::WebKitError;
use farsite_proto::{MouseOp, TouchOp};
use serde_json::{Value, json};

fn modifier(key: &str) -> u8 {
    match key.to_ascii_lowercase().as_str() {
        "alt" => 4,
        "ctrl" | "control" => 2,
        "meta" | "command" => 8,
        "shift" => 1,
        _ => 0,
    }
}

fn button_mask(button: &str) -> u8 {
    match button {
        "left" => 1,
        "right" => 2,
        "middle" => 4,
        "back" => 8,
        "forward" => 16,
        _ => 0,
    }
}

impl WebKitTab {
    pub(super) async fn inspector_click(
        &self,
        x: i32,
        y: i32,
        button: &str,
        count: u8,
        modifiers: &[String],
    ) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        let old = page.state.lock().unwrap().modifiers;
        page.state.lock().unwrap().modifiers =
            old | modifiers.iter().fold(0, |mask, key| mask | modifier(key));
        let result = async {
            self.inspector_pointer("move", x, y, "none", 0).await?;
            for click in 1..=count.max(1) {
                self.inspector_pointer("down", x, y, button, click).await?;
                self.inspector_pointer("up", x, y, button, click).await?;
            }
            Ok(())
        }
        .await;
        page.state.lock().unwrap().modifiers = old;
        result
    }

    async fn inspector_pointer(
        &self,
        kind: &str,
        x: i32,
        y: i32,
        button: &str,
        count: u8,
    ) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        let (buttons, modifiers) = {
            let mut state = page.state.lock().unwrap();
            state.mouse = (x, y);
            if kind == "down" {
                state.buttons |= button_mask(button);
            }
            if kind == "up" {
                state.buttons &= !button_mask(button);
            }
            (state.buttons, state.modifiers)
        };
        page.proxy("Input.dispatchMouseEvent",json!({"type":kind,"x":x,"y":y,"button":button,"buttons":buttons,"modifiers":modifiers,"clickCount":count})).await?;
        Ok(())
    }

    pub(super) async fn inspector_mouse(&self, op: &MouseOp) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        let (x, y, modifiers) = {
            let state = page.state.lock().unwrap();
            (state.mouse.0, state.mouse.1, state.modifiers)
        };
        match op {
            MouseOp::Move { x, y } => {
                self.inspector_pointer("move", x.round() as i32, y.round() as i32, "none", 0)
                    .await
            }
            MouseOp::Down { button } => self.inspector_pointer("down", x, y, button, 1).await,
            MouseOp::Up { button } => self.inspector_pointer("up", x, y, button, 1).await,
            MouseOp::Click {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                self.inspector_click(
                    x.round() as i32,
                    y.round() as i32,
                    button,
                    *click_count,
                    modifiers,
                )
                .await
            }
            MouseOp::DoubleClick { x, y, button } => {
                self.inspector_click(x.round() as i32, y.round() as i32, button, 2, &[])
                    .await
            }
            MouseOp::Wheel { dx, dy } => {
                page.proxy(
                    "Input.dispatchWheelEvent",
                    json!({"x":x,"y":y,"deltaX":dx,"deltaY":dy,"modifiers":modifiers}),
                )
                .await?;
                Ok(())
            }
        }
    }

    pub(super) async fn inspector_key(&self, kind: &str, key: &str) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        if !matches!(kind, "keyDown" | "keyUp") {
            return Err(transport(format!("invalid key event {kind}")));
        }
        let (key, code, vk, text) = key_description(key);
        let modifiers = {
            let mut state = page.state.lock().unwrap();
            let mask = modifier(&key);
            if kind == "keyDown" {
                state.modifiers |= mask;
            } else {
                state.modifiers &= !mask;
            }
            state.modifiers
        };
        let mut params = json!({"type":kind,"key":key,"code":code,"windowsVirtualKeyCode":vk,"modifiers":modifiers});
        if kind == "keyDown" && modifiers & 14 == 0 && !text.is_empty() {
            params["text"] = json!(text);
            params["unmodifiedText"] = json!(text);
        }
        if kind == "keyDown" {
            let command = match (modifiers, code.as_str()) {
                (0 | 1, "Backspace") => Some("deleteBackward:"),
                (0 | 1, "Delete") => Some("deleteForward:"),
                (0 | 1, "Enter") => Some("insertNewline:"),
                (0, "ArrowLeft") => Some("moveLeft:"),
                (0, "ArrowRight") => Some("moveRight:"),
                (0, "ArrowUp") => Some("moveUp:"),
                (0, "ArrowDown") => Some("moveDown:"),
                (1, "ArrowLeft") => Some("moveLeftAndModifySelection:"),
                (1, "ArrowRight") => Some("moveRightAndModifySelection:"),
                (8, "KeyA") => Some("selectAll:"),
                _ => None,
            };
            if let Some(command) = command {
                params["macCommands"] = json!([command]);
            }
        }
        page.proxy("Input.dispatchKeyEvent", params).await?;
        Ok(())
    }

    pub(super) async fn inspector_swipe(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        steps: u8,
    ) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        let points = |x: f32, y: f32| json!([{"id":1,"x":x.round() as i32,"y":y.round() as i32}]);
        page.target("Page.setTouchEmulationEnabled", json!({"enabled":true}))
            .await?;
        page.proxy(
            "Input.dispatchTouchEvent",
            json!({"type":"touchStart","touchPoints":points(from.0,from.1)}),
        )
        .await?;
        let result = async {
            for i in 1..=steps.max(1) {
                let t=f32::from(i)/f32::from(steps.max(1));
                page.proxy("Input.dispatchTouchEvent",json!({"type":"touchMove","touchPoints":points(from.0+(to.0-from.0)*t,from.1+(to.1-from.1)*t)})).await?;
            }
            Ok(())
        }.await;
        let release = page
            .proxy(
                "Input.dispatchTouchEvent",
                json!({"type":"touchEnd","touchPoints":[]}),
            )
            .await;
        result.and(release.map(|_| ()))
    }

    pub async fn touch(&mut self, op: &TouchOp) -> Result<Value, WebKitError> {
        let page = self.inspector_page()?;
        match op {
            TouchOp::Tap { x, y } => {
                page.proxy(
                    "Input.dispatchTapEvent",
                    json!({"x":x.round() as i32,"y":y.round() as i32}),
                )
                .await?;
            }
            TouchOp::Pinch {
                x,
                y,
                start_distance,
                end_distance,
                steps,
                angle_deg,
            } => {
                if ![x, y, start_distance, end_distance, angle_deg]
                    .iter()
                    .all(|n| n.is_finite())
                    || *start_distance <= 0.0
                    || *end_distance <= 0.0
                {
                    return Err(transport(
                        "pinch requires finite coordinates and positive distances",
                    ));
                }
                let angle = angle_deg.to_radians();
                let count = (*steps).max(1);
                let points = |distance: f32| {
                    let dx = angle.cos() * distance / 2.0;
                    let dy = angle.sin() * distance / 2.0;
                    json!([{"id":1,"x":(x-dx).round() as i32,"y":(y-dy).round() as i32},
                        {"id":2,"x":(x+dx).round() as i32,"y":(y+dy).round() as i32}])
                };
                page.target("Page.setTouchEmulationEnabled", json!({"enabled":true}))
                    .await?;
                page.proxy(
                    "Input.dispatchTouchEvent",
                    json!({"type":"touchStart","touchPoints":points(*start_distance)}),
                )
                .await?;
                let movement = async {
                    for i in 1..=count {
                        let distance = start_distance
                            + (end_distance - start_distance) * f32::from(i) / f32::from(count);
                        page.proxy(
                            "Input.dispatchTouchEvent",
                            json!({"type":"touchMove","touchPoints":points(distance)}),
                        )
                        .await?;
                    }
                    Ok(())
                }
                .await;
                let release = page
                    .proxy(
                        "Input.dispatchTouchEvent",
                        json!({"type":"touchEnd","touchPoints":[]}),
                    )
                    .await;
                movement.and(release.map(|_| ()))?;
            }
        }
        Ok(json!({"ok":true}))
    }
}

fn key_description(input: &str) -> (String, String, u32, String) {
    let special = match input.to_ascii_lowercase().as_str() {
        "enter" => ("Enter", "Enter", 13, "\r"),
        "tab" => ("Tab", "Tab", 9, "\t"),
        "escape" | "esc" => ("Escape", "Escape", 27, ""),
        "backspace" => ("Backspace", "Backspace", 8, ""),
        "delete" => ("Delete", "Delete", 46, ""),
        "space" | " " => (" ", "Space", 32, " "),
        "arrowleft" => ("ArrowLeft", "ArrowLeft", 37, ""),
        "arrowup" => ("ArrowUp", "ArrowUp", 38, ""),
        "arrowright" => ("ArrowRight", "ArrowRight", 39, ""),
        "arrowdown" => ("ArrowDown", "ArrowDown", 40, ""),
        "home" => ("Home", "Home", 36, ""),
        "end" => ("End", "End", 35, ""),
        "pageup" => ("PageUp", "PageUp", 33, ""),
        "pagedown" => ("PageDown", "PageDown", 34, ""),
        "shift" => ("Shift", "ShiftLeft", 16, ""),
        "ctrl" | "control" => ("Control", "ControlLeft", 17, ""),
        "alt" => ("Alt", "AltLeft", 18, ""),
        "meta" | "command" => ("Meta", "MetaLeft", 91, ""),
        _ => {
            let c = input.chars().next().unwrap_or(' ');
            let code = if c.is_ascii_alphabetic() {
                format!("Key{}", c.to_ascii_uppercase())
            } else if c.is_ascii_digit() {
                format!("Digit{c}")
            } else {
                String::new()
            };
            return (
                input.into(),
                code,
                c.to_ascii_uppercase() as u32,
                input.into(),
            );
        }
    };
    (
        special.0.into(),
        special.1.into(),
        special.2,
        special.3.into(),
    )
}
