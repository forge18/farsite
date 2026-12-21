use crate::{Engine, Result, entity_id};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    thread,
    time::{Duration, Instant},
};

const BASE: &str = "/automation-bridge/v2";
pub(crate) const HEALTH: &str = "/automation-bridge/v2/health";

#[derive(Deserialize)]
struct Health {
    debug: bool,
    capabilities: Vec<String>,
    #[serde(default)]
    capability_versions: BTreeMap<String, String>,
}

pub(crate) fn data(reply: Value) -> Result<Value> {
    if reply["ok"] != true {
        return Err(reply["error"]["message"]
            .as_str()
            .unwrap_or("Invalid Defold Automation Bridge response")
            .to_owned()
            .into());
    }
    Ok(reply["data"].clone())
}

#[derive(Clone)]
pub(crate) struct UiTarget {
    element: String,
    logical: Option<String>,
    sequence: u64,
    clickable: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Bridge {
    caps: Vec<String>,
    key_version: u32,
    ui_targets: BTreeMap<u64, UiTarget>,
    request_id: u64,
    owner: String,
}

impl Bridge {
    pub(crate) fn discover(get: &impl Fn(&str) -> Result<Value>, instance: &str) -> Self {
        // Stock engines can return profiler HTML for unknown routes.
        let health = get(HEALTH)
            .and_then(data)
            .ok()
            .and_then(|value| serde_json::from_value::<Health>(value).ok())
            .filter(|health| health.debug);
        match health {
            Some(health) => Self {
                key_version: health
                    .capability_versions
                    .get("input.key")
                    .and_then(|version| version.parse().ok())
                    .unwrap_or(0),
                ..Self::new(health.capabilities, instance)
            },
            None => Self::new(Vec::new(), instance),
        }
    }

    pub(crate) fn new(caps: Vec<String>, instance: &str) -> Self {
        Self {
            caps,
            owner: format!("{}-{:x}", std::process::id(), entity_id(instance, "input")),
            ..Self::default()
        }
    }

    pub(crate) fn has(&self, cap: &str) -> bool {
        self.caps.iter().any(|value| value == cap)
    }

    fn input_route(&self, route: &str) -> bool {
        self.has("input.receipts") && self.has(&format!("input.{route}"))
    }

    pub(crate) fn native_input(&self) -> bool {
        ["key", "click", "drag", "wheel"]
            .iter()
            .any(|route| self.input_route(route))
    }

    pub(crate) fn ui_click(&self) -> bool {
        self.has("scene") && self.input_route("click")
    }

    pub(crate) fn invalidate_ui(&mut self) {
        self.ui_targets.clear();
    }

    pub(crate) fn ui(&mut self, engine: &impl Engine, instance: &str) -> Result<Vec<Value>> {
        self.ui_targets.clear();
        let scene = data(engine.get(&format!("{BASE}/scene?visible=1&include=bounds,children"))?)?;
        let sequence = scene["scene_sequence"]
            .as_u64()
            .ok_or("Missing Defold scene sequence")?;
        let root = &scene["root"];
        let mut pending = vec![(root, None::<u64>)];
        let mut ui = Vec::new();
        while let Some((element, mut parent)) = pending.pop() {
            let kind = element["type"].as_str().unwrap_or_default();
            let role = element["role"].as_str().filter(|s| !s.is_empty());
            if element["kind"] == "gui_node"
                || kind.starts_with("gui_node_")
                || kind == "labelc"
                || role.is_some()
            {
                let raw_id = element["id"]
                    .as_str()
                    .ok_or("Defold UI element has no ID")?;
                let id = entity_id(instance, &format!("ui:{raw_id}"));
                let rect = screen_rect(&element["bounds"]["screen"]);
                let visible = element["visible"] == true;
                let enabled = element["enabled"] == true;
                let clickable = self.ui_click() && visible && enabled && rect.is_some();
                let name = ["text", "automation_id", "name"]
                    .into_iter()
                    .find_map(|key| element[key].as_str().filter(|s| !s.is_empty()));
                let role = match role {
                    Some("button_label") => "button",
                    Some(role) => role,
                    None if kind == "gui_node_text" || kind == "labelc" => "label",
                    None => "group",
                };
                let states: Vec<_> = [(visible, "visible"), (enabled, "enabled")]
                    .into_iter()
                    .filter_map(|(present, state)| present.then_some(state))
                    .collect();
                if self
                    .ui_targets
                    .insert(
                        id,
                        UiTarget {
                            element: raw_id.to_owned(),
                            logical: element["logical_id"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned),
                            sequence,
                            clickable,
                        },
                    )
                    .is_some()
                {
                    return Err("Ambiguous Defold UI element ID".into());
                }
                ui.push(
                    json!({"id":id,"parent_id":parent,"name":name,"role":role,"rect":rect,
                    "states":states,"actions":if clickable {vec!["click"]} else {vec![]}}),
                );
                parent = Some(id);
            }
            if let Some(children) = element["children"].as_array() {
                pending.extend(children.iter().rev().map(|child| (child, parent)));
            }
        }
        Ok(ui)
    }

    pub(crate) fn props(&self, engine: &impl Engine, id: u64) -> Result<Option<Value>> {
        let Some(target) = self.ui_targets.get(&id) else {
            return Ok(None);
        };
        // Bridge IDs are generated as e:<hex>; do not put arbitrary text in the route.
        let encoded = crate::escape_segment(&target.element);
        let response = data(engine.get(&format!(
            "{BASE}/element?id={encoded}&include=bounds,properties"
        ))?)?;
        let element = response.get("element").unwrap_or(&response);
        if element["id"] != target.element
            || target
                .logical
                .as_ref()
                .is_some_and(|id| element["logical_id"] != *id)
        {
            return Err("Defold UI element changed; refresh the UI map".into());
        }
        Ok(Some(element.clone()))
    }

    pub(crate) fn action(&mut self, engine: &impl Engine, params: &Value) -> Result<Value> {
        match params["op"]["op"].as_str() {
            Some("click") => {}
            Some("focus") => {
                return Err("Defold Automation Bridge has no native element focus operation; use an explicit click or key action if the game supports it".into());
            }
            Some("set_value") => {
                return Err("Defold Automation Bridge has no native element value setter; use a game-defined SDK UI handler if the project opted in".into());
            }
            _ => return Err("Unknown Defold UI operation".into()),
        }
        let target = params["id"]
            .as_u64()
            .and_then(|id| self.ui_targets.get(&id))
            .filter(|target| target.clickable)
            .ok_or("Defold UI element is not clickable in the last snapshot")?;
        let mut body = json!({"id":target.element,"device":"mouse","visualize":false});
        if let Some(logical) = &target.logical {
            body["expected_logical_id"] = json!(logical);
        } else {
            body["expected_scene_sequence"] = json!(target.sequence);
        }
        self.submit(engine, "click", body)
    }

    pub(crate) fn input(&mut self, engine: &impl Engine, event: &Value) -> Result<Value> {
        let (route, mut body) = input_body(event)?;
        if !self.input_route(route) {
            return Err(
                format!("Defold Automation Bridge does not advertise input.{route}").into(),
            );
        }
        if body["hold"].as_f64().is_some_and(|hold| hold > 0.0) && self.key_version < 2 {
            return Err("Defold Automation Bridge key holds require input.key version 2".into());
        }
        if body.get("modifiers").is_some() && !self.has("input.modifiers") {
            return Err("Defold Automation Bridge does not advertise input modifiers".into());
        }
        if body.get("button").is_some_and(|v| v != "left") && !self.has("input.button") {
            return Err(
                "Defold Automation Bridge does not advertise mouse button selection".into(),
            );
        }
        body["visualize"] = json!(false);
        self.submit(engine, route, body)
    }

    fn submit(&mut self, engine: &impl Engine, route: &str, body: Value) -> Result<Value> {
        self.submit_with_clock(engine, route, body, Instant::now, thread::sleep)
    }

    fn submit_with_clock(
        &mut self,
        engine: &impl Engine,
        route: &str,
        mut body: Value,
        now: impl Fn() -> Instant,
        wait: impl Fn(Duration),
    ) -> Result<Value> {
        self.request_id += 1;
        body["client_id"] = json!(self.owner);
        body["session_id"] = json!("farsite");
        body["request_id"] = json!(self.request_id.to_string());
        let receipt = data(engine.post(&format!("{BASE}/input/{route}"), &body)?)?;
        let id = receipt["input_id"]
            .as_u64()
            .ok_or("Defold input receipt has no ID")?;
        let path = format!("{BASE}/input/status?input_id={id}");
        let deadline = now() + Duration::from_millis(3600);
        let mut status = receipt;
        let error = loop {
            match status["state"].as_str() {
                Some("released") => return Ok(json!({})),
                Some("failed" | "cancelled") => {
                    return Err(format!("Defold input {id}: {}", status["reason"]).into());
                }
                Some("accepted" | "started") if now() < deadline => {}
                Some("accepted" | "started") => {
                    break format!("Defold input {id} did not release before timeout").into();
                }
                _ => break "Invalid Defold input receipt state".into(),
            }
            wait(Duration::from_millis(20));
            match engine.get(&path).and_then(data) {
                Ok(next) if next["input_id"].as_u64() == Some(id) => status = next,
                Ok(_) => break "Defold returned a different input receipt".into(),
                Err(error) => break error,
            }
        };
        let _ = engine.post(
            &format!("{BASE}/input/cancel"),
            &json!({"input_id":id,"release":true,"client_id":self.owner,
                "session_id":"farsite","request_id":format!("cancel-{}",self.request_id)}),
        );
        Err(error)
    }
}

fn screen_rect(rect: &Value) -> Option<Value> {
    let (x, y, w, h) = (
        rect["x"].as_f64()?,
        rect["y"].as_f64()?,
        rect["w"].as_f64()?,
        rect["h"].as_f64()?,
    );
    (w > 0.0 && h > 0.0).then(|| json!({"x":x,"y":y,"width":w,"height":h}))
}

fn key(name: &str) -> Result<String> {
    let upper = name.trim().to_ascii_uppercase();
    let upper = upper.strip_prefix("KEY_").unwrap_or(&upper);
    let code = match upper {
        "CTRL" | "CONTROL" => "LCTRL",
        "ALT" | "OPTION" => "LALT",
        "SHIFT" => "LSHIFT",
        "CMD" | "SUPER" | "META" => "LSUPER",
        "RETURN" => "ENTER",
        "ESC" => "ESCAPE",
        "ARROWUP" => "UP",
        "ARROWDOWN" => "DOWN",
        "ARROWLEFT" => "LEFT",
        "ARROWRIGHT" => "RIGHT",
        name => name,
    };
    if code.is_empty() || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err("Invalid Defold key name".into());
    }
    Ok(format!("KEY_{code}"))
}

fn input_body(event: &Value) -> Result<(&'static str, Value)> {
    let number = |field: &str| {
        event[field]
            .as_f64()
            .ok_or_else(|| format!("Expected a numeric input {field}"))
    };
    let text = |field: &str| {
        event[field]
            .as_str()
            .ok_or_else(|| format!("Expected an input {field}"))
    };
    let duration = || -> Result<Option<f64>> {
        let ms = event["duration_ms"].as_u64();
        if ms.is_some_and(|ms| ms > 3000) {
            return Err("Defold plugin input duration must not exceed 3000 ms".into());
        }
        Ok(ms.map(|ms| ms as f64 / 1000.0))
    };
    let button = event["button"].as_str().unwrap_or("left");
    Ok(match event["kind"].as_str() {
        Some("key_press") => (
            "key",
            json!({"keys":format!("{{{}}}",key(text("key")?)?),"hold":duration()?.unwrap_or(0.0)}),
        ),
        Some("key_chord") => {
            let keys = event["keys"]
                .as_array()
                .ok_or("Expected a Defold key chord")?;
            let (last, modifiers) = keys.split_last().ok_or("Empty Defold key chord")?;
            if modifiers.len() > 4 {
                return Err("Defold key chord allows at most four modifiers".into());
            }
            let modifiers = modifiers
                .iter()
                .map(|v| key(v.as_str().unwrap_or_default()))
                .collect::<Result<Vec<_>>>()?;
            let mut body = json!({"keys":format!("{{{}}}",key(last.as_str().unwrap_or_default())?),"hold":duration()?.unwrap_or(0.0)});
            if !modifiers.is_empty() {
                body["modifiers"] = json!(modifiers.join(","));
            }
            ("key", body)
        }
        Some("text_type") => ("key", json!({"text":text("text")?})),
        Some("mouse_click") => (
            "click",
            json!({"x":number("x")?,"y":number("y")?,"button":button,"device":"mouse"}),
        ),
        Some("mouse_drag") => (
            "drag",
            json!({"x1":number("from_x")?,"y1":number("from_y")?,"x2":number("to_x")?,"y2":number("to_y")?,"duration":duration()?.unwrap_or(0.25),"button":button,"device":"mouse"}),
        ),
        Some("mouse_scroll") => {
            let dy = number("dy")?;
            if number("dx")? != 0.0 || dy == 0.0 || dy.fract() != 0.0 || dy.abs() > 64.0 {
                return Err("Defold wheel supports 1–64 whole vertical detents only".into());
            }
            let (x, y) = match (event["x"].as_f64(), event["y"].as_f64()) {
                (Some(x), Some(y)) => (x, y),
                (None, None) => {
                    return Err("Defold wheel requires explicit x and y coordinates".into());
                }
                _ => return Err("Defold wheel requires both x and y coordinates".into()),
            };
            (
                "wheel",
                json!({"x":x,"y":y,"steps":dy as i32,"device":"mouse"}),
            )
        }
        Some("gamepad_axis" | "gamepad_button") => {
            return Err("Defold gamepad input is unsupported".into());
        }
        _ => {
            return Err(
                "Defold Automation Bridge has no native route for this input variant".into(),
            );
        }
    })
}

#[cfg(test)]
mod tests;
