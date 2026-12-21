//! Check that UI refs round-trip to the correct engine element and that native
//! input cannot be reported successful before the engine releases the action.

use super::*;
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct Peer {
    requested: RefCell<Option<Value>>,
    polls: Cell<usize>,
    replaced: Cell<bool>,
}

impl Engine for Peer {
    fn get(&self, path: &str) -> Result<Value> {
        Ok(match path {
            "/automation-bridge/v2/scene?visible=1&include=bounds,children" => {
                json!({"ok":true,"data":{
                    "scene_sequence":43,"root":{"children":[{"id":"e:panel","kind":"gui_node","name":"panel","visible":true,"enabled":true,
                    "children":[{"id":"e:button","kind":"gui_node","type":"gui_node_text","text":"Play","role":"button",
                        "logical_id":"instance:button:g1","visible":true,"enabled":true,"bounds":{"screen":{"x":100,"y":50,"w":40,"h":22}}}]}]}
                }})
            }
            "/automation-bridge/v2/element?id=e%3Abutton&include=bounds,properties" => {
                let logical_id = if self.replaced.get() {
                    "instance:button:g2"
                } else {
                    "instance:button:g1"
                };
                json!({"ok":true,"data":{"element":{"id":"e:button","logical_id":logical_id,"properties":{"text":"Play"}}}})
            }
            "/automation-bridge/v2/input/status?input_id=9" => {
                self.polls.set(self.polls.get() + 1);
                json!({"ok":true, "data":{"input_id":9,"state":"released"}})
            }
            _ => return Err(format!("Unexpected route {path}").into()),
        })
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        assert_eq!(path, "/automation-bridge/v2/input/click");
        self.requested.replace(Some(body.clone()));
        Ok(json!({"ok":true,"data":{"input_id":9,"state":"accepted"}}))
    }
}

#[test]
fn ui_click_uses_cached_native_identity_and_waits_for_release() -> Result<()> {
    let peer = Peer::default();
    let mut bridge = Bridge::new(
        vec![
            "scene".into(),
            "input.click".into(),
            "input.receipts".into(),
        ],
        "instance-1",
    );
    let rows = bridge.ui(&peer, "instance-1")?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["parent_id"], rows[0]["id"]);
    assert_eq!(rows[1]["name"], "Play");
    assert_eq!(
        rows[1]["rect"],
        json!({"x":100.0,"y":50.0,"width":40.0,"height":22.0})
    );
    let id = &rows[1]["id"];
    assert_eq!(rows[1]["actions"], json!(["click"]));
    for (op, expected) in [
        (json!({"op":"focus"}), "no native element focus"),
        (
            json!({"op":"set_value","value":"Example"}),
            "no native element value setter",
        ),
    ] {
        let Err(error) = bridge.action(&peer, &json!({"id":id,"op":op})) else {
            return Err("Unsupported UI operation was accepted".into());
        };
        assert!(error.to_string().contains(expected));
    }
    assert!(peer.requested.borrow().is_none());
    assert_eq!(peer.polls.get(), 0);
    bridge.action(&peer, &json!({"id":id,"op":{"op":"click"}}))?;
    let sent = peer.requested.borrow();
    let sent = sent.as_ref().ok_or("No native input posted")?;
    assert_eq!(sent["id"], "e:button");
    assert_eq!(sent["expected_logical_id"], "instance:button:g1");
    assert_eq!(peer.polls.get(), 1);
    assert!(
        bridge
            .action(&peer, &json!({"id":0,"op":{"op":"click"}}))
            .is_err()
    );
    Ok(())
}

#[test]
fn ui_inspect_rejects_a_reused_native_element() -> Result<()> {
    let peer = Peer::default();
    let mut bridge = Bridge::new(vec!["scene".into()], "instance-1");
    let rows = bridge.ui(&peer, "instance-1")?;
    let id = rows[1]["id"].as_u64().ok_or("missing UI ref")?;
    let result = bridge
        .props(&peer, id)?
        .ok_or("missing native UI properties")?;
    assert_eq!(result["properties"]["text"], "Play");
    peer.replaced.set(true);
    assert!(bridge.props(&peer, id).is_err());
    assert!(bridge.props(&peer, 0)?.is_none());
    Ok(())
}

#[test]
fn input_maps_only_gestures_the_bridge_can_deliver() -> Result<()> {
    let (route, body) =
        input_body(&json!({"kind":"key_chord","keys":["shift","alt","H"],"duration_ms":250}))?;
    assert_eq!(route, "key");
    assert_eq!(
        body,
        json!({"keys":"{KEY_H}","modifiers":"KEY_LSHIFT,KEY_LALT","hold":0.25})
    );
    let (route, body) = input_body(
        &json!({"kind":"mouse_drag","from_x":3,"from_y":4,"to_x":5,"to_y":8,"button":"right"}),
    )?;
    assert_eq!(route, "drag");
    assert_eq!(
        body,
        json!({"x1":3.0,"y1":4.0,"x2":5.0,"y2":8.0,"button":"right","duration":0.25,"device":"mouse"})
    );
    let (route, body) = input_body(&json!({"kind":"mouse_scroll","dx":0,"dy":-2,"x":3,"y":4}))?;
    assert_eq!(route, "wheel");
    assert_eq!(body["steps"], -2);
    for kind in [
        "key_down",
        "key_up",
        "mouse_move",
        "mouse_delta",
        "gamepad_axis",
        "gamepad_button",
    ] {
        assert!(input_body(&json!({"kind":kind})).is_err(), "{kind}");
    }
    assert!(input_body(&json!({"kind":"mouse_scroll","dx":1,"dy":2,"x":3,"y":4})).is_err());
    Ok(())
}

struct InputPeer {
    status: Value,
    requests: RefCell<Vec<(String, Value)>>,
}

impl InputPeer {
    fn new(status: Value) -> Self {
        Self {
            status,
            requests: RefCell::new(Vec::new()),
        }
    }
}

impl Engine for InputPeer {
    fn get(&self, path: &str) -> Result<Value> {
        assert_eq!(path, "/automation-bridge/v2/input/status?input_id=9");
        if self.status.is_null() {
            return Err("status connection closed".into());
        }
        Ok(json!({"ok":true,"data":self.status}))
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.requests.borrow_mut().push((path.into(), body.clone()));
        Ok(json!({"ok":true,"data":{"input_id":9,"state":"accepted"}}))
    }
}

#[test]
fn native_gestures_post_ids_parameters_and_wait_for_release() -> Result<()> {
    let mut bridge = Bridge::discover(
        &|path| {
            assert_eq!(path, HEALTH);
            Ok(json!({"ok":true,"data":{"debug":true,
            "capabilities":["input.key","input.modifiers","input.click","input.button","input.drag","input.wheel","input.receipts"],
            "capability_versions":{"input.key":"2"}}}))
        },
        "instance",
    );
    let peer = InputPeer::new(json!({"input_id":9,"state":"released"}));
    let cases = [
        (
            json!({"kind":"key_press","key":"Escape"}),
            "key",
            json!({"keys":"{KEY_ESCAPE}","hold":0.0}),
        ),
        (
            json!({"kind":"key_press","key":"space","duration_ms":125}),
            "key",
            json!({"keys":"{KEY_SPACE}","hold":0.125}),
        ),
        (
            json!({"kind":"key_chord","keys":["shift","a"]}),
            "key",
            json!({"keys":"{KEY_A}","modifiers":"KEY_LSHIFT","hold":0.0}),
        ),
        (
            json!({"kind":"text_type","text":"héllo {KEY_A}"}),
            "key",
            json!({"text":"héllo {KEY_A}"}),
        ),
        (
            json!({"kind":"mouse_click","x":1,"y":2,"button":"right"}),
            "click",
            json!({"x":1.0,"y":2.0,"button":"right","device":"mouse"}),
        ),
        (
            json!({"kind":"mouse_drag","from_x":1,"from_y":2,"to_x":3,"to_y":4,"duration_ms":500}),
            "drag",
            json!({"x1":1.0,"y1":2.0,"x2":3.0,"y2":4.0,"duration":0.5,"button":"left","device":"mouse"}),
        ),
        (
            json!({"kind":"mouse_scroll","dx":0,"dy":-2,"x":3,"y":4}),
            "wheel",
            json!({"x":3.0,"y":4.0,"steps":-2,"device":"mouse"}),
        ),
    ];
    for (index, (event, route, mut expected)) in cases.into_iter().enumerate() {
        assert_eq!(bridge.input(&peer, &event)?, json!({}));
        expected["visualize"] = json!(false);
        expected["client_id"] = json!(bridge.owner);
        expected["session_id"] = json!("farsite");
        expected["request_id"] = json!((index + 1).to_string());
        assert_eq!(
            peer.requests.borrow()[index],
            (format!("{BASE}/input/{route}"), expected)
        );
    }
    Ok(())
}

#[test]
fn input_fails_closed_when_capabilities_or_receipts_do_not_match() -> Result<()> {
    let peer = InputPeer::new(json!({"input_id":9,"state":"released"}));
    let key = json!({"kind":"key_press","key":"a"});
    let mut no_receipts = Bridge::new(vec!["input.key".into()], "instance");
    assert!(no_receipts.input(&peer, &key).is_err());
    let mut limited = Bridge::new(
        ["input.key", "input.click", "input.receipts"]
            .map(str::to_owned)
            .to_vec(),
        "instance",
    );
    for unsupported in [
        json!({"kind":"key_press","key":"a","duration_ms":3001}),
        json!({"kind":"key_chord","keys":["ctrl","a"]}),
        json!({"kind":"mouse_click","x":1,"y":2,"button":"middle"}),
        json!({"kind":"mouse_scroll","dx":0,"dy":1.5,"x":1,"y":2}),
        json!({"kind":"gamepad_button","button":"a"}),
        json!({"kind":"gamepad_axis","axis":"lx","value":0.5}),
    ] {
        assert!(limited.input(&peer, &unsupported).is_err());
    }
    assert!(peer.requests.borrow().is_empty());
    for (status, expected) in [
        (Value::Null, "status connection closed"),
        (
            json!({"input_id":10,"state":"released"}),
            "different input receipt",
        ),
        (
            json!({"input_id":9,"state":"cancelled","reason":"lease expired"}),
            "lease expired",
        ),
        (
            json!({"input_id":9,"state":"failed","reason":"not focused"}),
            "not focused",
        ),
        (
            json!({"input_id":9,"state":"unknown"}),
            "Invalid Defold input receipt state",
        ),
    ] {
        let peer = InputPeer::new(status);
        let Err(error) = limited.input(&peer, &key) else {
            return Err("invalid receipt accepted".into());
        };
        assert!(error.to_string().contains(expected), "{error}");
        let requests = peer.requests.borrow();
        let terminal = matches!(expected, "lease expired" | "not focused");
        assert_eq!(requests.len(), if terminal { 1 } else { 2 });
        if !terminal {
            assert_eq!(requests[1].1["input_id"], 9);
            assert_eq!(requests[1].1["client_id"], requests[0].1["client_id"]);
            assert_eq!(requests[1].1["release"], true);
        }
    }
    Ok(())
}

#[test]
fn partial_bridge_does_not_advertise_click_or_submit_unversioned_holds() {
    let mut bridge = Bridge::discover(
        &|path| {
            assert_eq!(path, HEALTH);
            Ok(json!({"ok":true,"data":{"debug":true,"capabilities":["scene","input.click"]}}))
        },
        "instance",
    );
    assert!(!bridge.ui_click());
    assert!(!bridge.native_input());
    bridge
        .caps
        .extend(["input.key".into(), "input.receipts".into()]);
    let peer = InputPeer::new(json!({"input_id":9,"state":"released"}));
    assert!(
        bridge
            .input(
                &peer,
                &json!({"kind":"key_press","key":"a","duration_ms":100})
            )
            .is_err()
    );
    assert!(peer.requests.borrow().is_empty());
}

#[test]
fn unreleased_input_is_cancelled_with_its_original_owner() -> Result<()> {
    let peer = InputPeer::new(json!({"input_id":9,"state":"started"}));
    let mut bridge = Bridge::new(
        vec!["input.key".into(), "input.receipts".into()],
        "instance",
    );
    let start = Instant::now();
    let elapsed = Cell::new(Duration::ZERO);
    let Err(error) = bridge.submit_with_clock(
        &peer,
        "key",
        json!({"keys":"{KEY_A}","hold":0.0}),
        || start + elapsed.get(),
        |_| elapsed.set(Duration::from_secs(4)),
    ) else {
        return Err("stuck input was accepted".into());
    };
    assert!(error.to_string().contains("did not release before timeout"));
    let requests = peer.requests.borrow();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].0, format!("{BASE}/input/cancel"));
    let cancel = &requests[1].1;
    let original = &requests[0].1;
    assert_eq!(cancel["input_id"], 9);
    assert_eq!(cancel["release"], true);
    assert_eq!(cancel["client_id"], original["client_id"]);
    assert_eq!(cancel["session_id"], original["session_id"]);
    assert_ne!(cancel["request_id"], original["request_id"]);
    Ok(())
}
