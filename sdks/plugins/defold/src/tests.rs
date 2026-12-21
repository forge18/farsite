//! Protect scene identities from aliasing or surviving a Defold restart, and keep
//! unsupported operations from appearing successful to an automation client.

use super::*;
use std::{cell::Cell, io::Cursor};

#[path = "tests/audio.rs"]
mod audio;
#[path = "tests/http.rs"]
mod http;
#[cfg(unix)]
#[path = "tests/launch.rs"]
mod launch;

const PID: NonZeroU32 = NonZeroU32::new(1234).unwrap();

fn info() -> Value {
    json!({"version":"1.14.2", "service_api_version":2})
}

fn ready() -> Value {
    json!({"engine_instance_id":"ab-cd-4d2-1", "ready":true})
}

fn call(
    session: &mut Session,
    method: &str,
    params: Value,
    get: &impl Fn(&str) -> Result<Value>,
) -> Value {
    let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
    reply(session, request.to_string().as_bytes(), PID, get)
}

fn scene() -> Value {
    json!({"id":"main", "type":"collectionc", "children":[
        {"id":"/player", "type":"goc", "world_position":[1,2,3],
         "world_rotation":[0,0,0,1], "hp":100, "children":[
            {"id":"sprite", "type":"spritec", "children":[]}
        ]},
        {"id":"/enemy", "type":"goc", "children":[
            {"id":"sprite", "type":"spritec", "children":[]}
        ]}
    ]})
}

#[test]
fn mapping_preserves_hierarchy_and_ids_across_sibling_reordering() {
    let mut graph = scene();
    let before = flatten(serde_json::from_value(graph.clone()).unwrap(), "instance").unwrap();
    graph["children"].as_array_mut().unwrap().reverse();
    let after = flatten(serde_json::from_value(graph).unwrap(), "instance").unwrap();
    assert_eq!(before[1].name, "player");
    assert_eq!(before[1].parent_id, Some(before[0].id));
    assert_eq!(before[2].parent_id, Some(before[1].id));
    assert_ne!(before[2].id, before[4].id);
    assert_eq!(before[2].id, after[4].id);
    assert_eq!(before[1].transform.as_ref().unwrap()["position"]["y"], 2.0);
    assert!(before[2].transform.is_none());
}

#[test]
fn ambiguous_nodes_are_not_assigned_reusable_references() {
    let mut graph = scene();
    let duplicate = graph["children"][0].clone();
    graph["children"].as_array_mut().unwrap().push(duplicate);
    let err = flatten(serde_json::from_value(graph).unwrap(), "instance")
        .err()
        .unwrap();
    assert!(err.to_string().contains("Ambiguous Defold scene node"));
}

#[test]
fn rpc_rejects_restarted_engine_and_does_not_claim_unsupported_methods() {
    let instance = Cell::new("ab-cd-4d2-1");
    let get = |path: &str| match path {
        "/info" => Ok(json!({"version":"1.14.2", "service_api_version":2})),
        "/state" => Ok(json!({"engine_instance_id":instance.get(), "ready":true})),
        capture::HEALTH => Err("stock engine".into()),
        "/scene_graph" => Ok(scene()),
        _ => panic!("Unexpected Defold route: {path}"),
    };
    let pid = NonZeroU32::new(1234).unwrap();
    let mut session = Session::default();
    let mut call = |method, params| {
        reply(
            &mut session,
            &serde_json::to_vec(&json!({"id":1,"method":method,"params":params})).unwrap(),
            pid,
            &get,
        )
    };
    let handshake = call("handshake", json!({}));
    assert_eq!(handshake["result"]["pid"], 1234);
    assert_eq!(handshake["result"]["capabilities"]["clock"], "core_default");
    let snapshot = call("snapshot", json!({}));
    let entity = &snapshot["result"]["entities"][1];
    assert!(snapshot["result"].get("clock").is_none());
    assert!(snapshot["result"].get("perf").is_none());
    assert_eq!(
        call("get_props", json!({"id":entity["id"]}))["result"]["hp"],
        100
    );
    assert_eq!(call("set_prop", json!({}))["error"]["code"], -32601);
    instance.set("second");
    assert_eq!(
        call("get_props", json!({"id":entity["id"]}))["error"]["code"],
        -32000
    );
    assert_eq!(call("snapshot", json!({}))["error"]["code"], -32000);
}

#[test]
fn scene_keeps_world_transforms_and_raw_properties_separate() -> Result<()> {
    let graph = json!({"id":"/ui:日本%", "type":"game/object", "children":[],
        "world_position":[1,2,3], "world_rotation":[0,0,0,1], "world_scale":[2,3,4],
        "position":[9,9,9], "enabled":1});
    let entities = flatten(serde_json::from_value(graph.clone())?, "first")?;
    let entity = &entities[0];
    assert_eq!(entity.path, "/game%2Fobject:%2Fui%3A%E6%97%A5%E6%9C%AC%25");
    assert_eq!(entity.id, entity_id("first", &entity.path));
    assert_ne!(entity.id, entity_id("other", &entity.path));
    assert_ne!(entity.id, 0);
    assert_eq!(entity.parent_id, None);
    assert_eq!(entity.properties["id"], graph["id"]);
    assert_eq!(entity.properties["type"], graph["type"]);
    assert_eq!(entity.properties["position"], graph["position"]);
    assert_eq!(entity.properties["enabled"], 1);
    assert!(!entity.properties.contains_key("children"));
    assert_eq!(
        entity.transform,
        Some(json!({
            "position":{"x":1.0,"y":2.0,"z":3.0},
            "rotation":{"x":0.0,"y":0.0,"z":0.0,"w":1.0},
            "scale":{"x":2.0,"y":3.0,"z":4.0}
        }))
    );
    Ok(())
}

#[test]
fn scene_does_not_fabricate_transforms_or_accept_invalid_identity() -> Result<()> {
    let mut graph = json!({"id":"main", "type":"goc", "children":[],
        "position":[9,9,9], "world_position":[1,"invalid",3]});
    assert!(
        flatten(serde_json::from_value(graph.clone())?, "first")?[0]
            .transform
            .is_none()
    );
    graph["world_position"] = json!([0, 0, 0]);
    graph["world_rotation"] = json!([0, 0, 1]);
    graph["world_scale"] = json!(null);
    assert_eq!(
        flatten(serde_json::from_value(graph.clone())?, "first")?[0].transform,
        Some(json!({"position":{"x":0.0,"y":0.0,"z":0.0}}))
    );
    for key in ["id", "type"] {
        let mut invalid = graph.clone();
        invalid[key] = json!("");
        assert!(flatten(serde_json::from_value(invalid)?, "first").is_err());
    }
    Ok(())
}

#[test]
fn handshake_returns_only_supported_capabilities_and_the_supplied_pid() {
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" => Ok(ready()),
        capture::HEALTH => Err("stock engine".into()),
        _ => panic!("Unexpected handshake route: {path}"),
    };
    assert_eq!(
        call(&mut Session::default(), "handshake", json!({}), &get),
        json!({
            "jsonrpc":"2.0", "id":1, "result":{
                "title":"Defold 1.14.2", "pid":1234, "audio_snapshot_rpc":false, "gamepad_supported":false, "capabilities": {
                    "lifecycle":"engine_native", "scene":"engine_native", "ui":"core_default",
                    "input":"core_default", "renderer":"core_default", "clock":"core_default",
                    "telemetry":"core_default", "deep_buffers":false, "invoke":false,
                    "single_step":false
                }
            }
        })
    );
}

#[test]
fn handshake_guards_os_fallback_with_target_identity() {
    for (token, owned, expected_pid) in [
        ("opaque", false, Value::Null),
        ("opaque", true, json!(1234)),
    ] {
        let mut session = Session {
            owns_process: owned,
            ..Session::default()
        };
        let result = call(&mut session, "handshake", json!({}), &|path| match path {
            "/info" => Ok(info()),
            "/state" => Ok(json!({"engine_instance_id":token,"ready":true})),
            _ => Err("no bridge".into()),
        });
        assert_eq!(result["result"]["pid"], expected_pid);
        assert_eq!(
            result["result"]["capabilities"]["input"],
            if owned { "core_default" } else { "unsupported" }
        );
    }
    let result = call(
        &mut Session::default(),
        "handshake",
        json!({}),
        &|path| match path {
            "/info" => Ok(info()),
            "/state" => Ok(json!({"engine_instance_id":"ab-cd-4d3-1","ready":true})),
            _ => panic!("mismatched target must not be used"),
        },
    );
    assert!(
        result["error"]["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("PID does not match"))
    );
}

#[test]
fn frames_are_native_telemetry_without_claiming_simulation_clock_control() {
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" => Ok(json!({"engine_instance_id":"first","ready":true,"frame":78})),
        "/scene_graph" => Ok(scene()),
        capture::HEALTH => Err("stock engine".into()),
        _ => panic!("Unexpected route: {path}"),
    };
    let mut session = Session::default();
    let handshake = call(&mut session, "handshake", json!({}), &get);
    assert_eq!(
        handshake["result"]["capabilities"]["telemetry"],
        "engine_native"
    );
    assert_eq!(handshake["result"]["capabilities"]["clock"], "core_default");
    assert_eq!(handshake["result"]["gamepad_supported"], false);
    let answer = call(&mut session, "snapshot", json!({}), &get);
    assert_eq!(answer["result"]["perf"], json!({"engine_frame":78}));
    assert!(answer["result"].get("clock").is_none());
}

#[test]
fn handshake_prefers_a_bridge_renderer_and_surfaces_native_capture_errors() {
    let mut session = Session::default();
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" => Ok(ready()),
        capture::HEALTH => {
            Ok(json!({"ok":true,"data":{"debug":true,"capabilities":["screenshot"]}}))
        }
        "/automation-bridge/v2/screenshot" => Err("fixture: capture backend failed".into()),
        _ => panic!("Unexpected route: {path}"),
    };
    let handshake = call(&mut session, "handshake", json!({}), &get);
    assert_eq!(
        handshake["result"]["capabilities"]["renderer"],
        "engine_native"
    );
    assert_eq!(handshake["result"]["capabilities"]["deep_buffers"], false);
    let shot = call(&mut session, "capture_frame", json!({}), &get);
    assert_eq!(shot["error"]["message"], "fixture: capture backend failed");
}

#[test]
fn handshake_rejects_incompatible_dialects_and_unready_targets() {
    for info in [
        json!({"version":"1.14.2"}),
        json!({"service_api_version":1,"version":"1.14.2"}),
    ] {
        let mut session = Session::default();
        let result = call(&mut session, "handshake", json!({}), &|path| {
            assert_eq!(path, "/info", "an incompatible service must not be used");
            Ok(info.clone())
        });
        assert_eq!(result["error"]["code"], -32000);
        assert!(session.instance.is_none());
    }
    for state in [
        json!({"engine_instance_id":"first", "ready":false}),
        json!({"engine_instance_id":null, "ready":true}),
        json!({"engine_instance_id":"", "ready":true}),
    ] {
        let mut session = Session::default();
        let result = call(&mut session, "handshake", json!({}), &|path| match path {
            "/info" => Ok(info()),
            "/state" => Ok(state.clone()),
            _ => panic!("Unexpected handshake route: {path}"),
        });
        assert_eq!(result["error"]["message"], "Defold game is not ready");
        assert!(session.instance.is_none());
    }
}

#[test]
fn successful_snapshots_replace_cached_entities_and_failed_snapshots_clear_them() {
    let frame = Cell::new(0);
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" => Ok(ready()),
        capture::HEALTH => Err("stock engine".into()),
        "/scene_graph" if frame.get() == 0 => Ok(scene()),
        "/scene_graph" if frame.get() == 1 => {
            Ok(json!({"id":"replacement", "type":"collectionc", "children":[]}))
        }
        "/scene_graph" => Ok(json!({"id":"invalid", "type":"collectionc", "children":null})),
        _ => panic!("Unexpected route: {path}"),
    };
    let mut session = Session::default();
    assert!(
        call(&mut session, "handshake", json!({}), &get)
            .get("result")
            .is_some()
    );
    let first = call(&mut session, "snapshot", json!({}), &get);
    let old_id = &first["result"]["entities"][1]["id"];
    frame.set(1);
    let new = call(&mut session, "snapshot", json!({}), &get);
    assert_eq!(new["result"]["scene"], "replacement");
    let new_id = &new["result"]["entities"][0]["id"];
    assert_eq!(
        call(&mut session, "get_props", json!({"id":old_id}), &get)["error"]["message"],
        "Defold entity is not in the last snapshot"
    );
    assert_eq!(
        call(&mut session, "get_props", json!({"id":new_id}), &get)["result"]["id"],
        "replacement"
    );
    frame.set(2);
    assert_eq!(
        call(&mut session, "snapshot", json!({}), &get)["error"]["code"],
        -32000
    );
    assert_eq!(
        call(&mut session, "get_props", json!({"id":new_id}), &get)["error"]["message"],
        "Defold entity is not in the last snapshot"
    );
}

#[test]
fn restart_during_scene_fetch_does_not_publish_mixed_state() {
    let restarted = Cell::new(false);
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" if !restarted.get() => Ok(ready()),
        "/state" => Ok(json!({"engine_instance_id":"second", "ready":true})),
        capture::HEALTH => Err("stock engine".into()),
        "/scene_graph" => {
            restarted.set(true);
            Ok(scene())
        }
        _ => panic!("Unexpected route: {path}"),
    };
    let mut session = Session::default();
    assert!(
        call(&mut session, "handshake", json!({}), &get)
            .get("result")
            .is_some()
    );
    let response = call(&mut session, "snapshot", json!({}), &get);
    assert_eq!(
        response["error"]["message"],
        "Defold engine instance changed; detach and reattach"
    );
    assert!(session.properties.is_empty());
}

#[test]
fn failed_snapshot_invalidates_both_world_and_ui_targets() {
    let fail_after_ui = Cell::new(false);
    let ui_read = Cell::new(false);
    let get = |path: &str| match path {
        "/info" => Ok(info()),
        "/state" if fail_after_ui.get() && ui_read.get() => Err("lost engine snapshot".into()),
        "/state" => Ok(ready()),
        bridge::HEALTH => Ok(
            json!({"ok":true,"data":{"debug":true,"capabilities":["scene","input.click","input.receipts"]}}),
        ),
        "/scene_graph" => Ok(scene()),
        "/automation-bridge/v2/scene?visible=1&include=bounds,children" => {
            ui_read.set(true);
            Ok(
                json!({"ok":true,"data":{"scene_sequence":1,"root":{"children":[{"id":"e:button","kind":"gui_node","role":"button","visible":true,"enabled":true,"bounds":{"screen":{"x":1,"y":1,"w":2,"h":2}}}]}}}),
            )
        }
        _ => panic!("unexpected route {path}"),
    };
    let mut session = Session::default();
    assert!(
        call(&mut session, "handshake", json!({}), &get)
            .get("result")
            .is_some()
    );
    let snapshot = call(&mut session, "snapshot", json!({}), &get);
    let ui_id = &snapshot["result"]["ui"][0]["id"];
    assert!(ui_id.is_u64());
    fail_after_ui.set(true);
    ui_read.set(false);
    assert!(
        call(&mut session, "snapshot", json!({}), &get)
            .get("error")
            .is_some()
    );
    assert!(ui_read.get());
    fail_after_ui.set(false);
    for id in [ui_id, &snapshot["result"]["entities"][0]["id"]] {
        assert_eq!(
            call(&mut session, "get_props", json!({"id":id}), &get)["error"]["message"],
            "Defold entity is not in the last snapshot"
        );
    }
}

#[test]
fn rpc_rejects_unsupported_or_invalid_calls_without_contacting_defold() {
    let mut session = Session::default();
    let no_network = |path: &str| -> Result<Value> { panic!("Unnecessary HTTP request: {path}") };
    for method in [
        "set_prop",
        "invoke",
        "raycast",
        "ui_action",
        "send_input",
        "capture_frame",
        "capture_buffers",
        "set_debug_draw",
        "clock_op",
        "audio_set_muted",
        "audio_capture",
        "scene_load",
        "console",
    ] {
        assert_eq!(
            call(&mut session, method, json!({}), &no_network)["error"]["code"],
            -32601
        );
    }
    for id in [json!(null), json!(-1), json!("23"), json!(1.5)] {
        assert_eq!(
            call(&mut session, "get_props", json!({"id":id}), &no_network)["error"]["code"],
            -32602
        );
    }
    assert_eq!(
        call(&mut session, "snapshot", json!({}), &no_network)["error"]["message"],
        "Defold plugin is not attached"
    );
    assert_eq!(
        call(&mut session, "get_props", json!({"id":1}), &no_network)["error"]["message"],
        "Defold plugin is not attached"
    );
}

#[test]
fn stdio_frames_are_isolated_and_eof_leaves_the_engine_alone() -> Result<()> {
    let input = Cursor::new(concat!(
        "  \r\n",
        "not json\n",
        "{}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":\"begin\",\"method\":\"handshake\"}\r\n",
        "{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"snapshot\"}"
    ));
    let calls = std::cell::RefCell::new(Vec::new());
    let mut output = Vec::new();
    serve(input, &mut output, PID, &|path: &str| {
        calls.borrow_mut().push(path.to_owned());
        match path {
            "/info" => Ok(info()),
            "/state" => Ok(ready()),
            capture::HEALTH => Err("stock engine".into()),
            "/scene_graph" => Ok(scene()),
            _ => panic!("Unexpected route: {path}"),
        }
    })?;
    assert!(output.ends_with(b"\n"));
    let replies = std::str::from_utf8(&output)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[2]["id"], "begin");
    assert_eq!(replies[2]["result"]["pid"], 1234);
    assert_eq!(replies[3]["id"], 42);
    assert_eq!(replies[3]["result"]["scene"], "main");
    assert_eq!(
        *calls.borrow(),
        [
            "/info",
            "/state",
            capture::HEALTH,
            "/state",
            "/scene_graph",
            "/state"
        ]
    );
    Ok(())
}

#[test]
fn launch_requires_the_exact_network_opt_in() -> Result<()> {
    for args in [
        &["--launch", "dmengine", "game.projectc"][..],
        &[
            "--launch",
            "--allow-network=false",
            "dmengine",
            "game.projectc",
        ],
        &["--launch", "dmengine", "--allow-network"],
    ] {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        let Err(error) = launch_paths(&args) else {
            return Err("accepted launch without consent".into());
        };
        assert!(error.to_string().contains("unauthenticated services"));
    }
    let args = [
        "--launch",
        "--allow-network",
        "a path/dmengine",
        "game.projectc",
    ]
    .map(str::to_owned);
    assert_eq!(launch_paths(&args)?, ("a path/dmengine", "game.projectc"));
    Ok(())
}

#[test]
fn launch_refusal_is_visible_to_the_host_handshake() -> Result<()> {
    let request = Cursor::new(b"{\"id\":7,\"method\":\"handshake\"}\n");
    let mut output = Vec::new();
    report_launch_error(request, &mut output, "network opt-in required")?;
    let response: Value = serde_json::from_slice(&output)?;
    assert_eq!(response["id"], 7);
    assert_eq!(response["error"]["message"], "network opt-in required");
    assert!(response.get("result").is_none());
    Ok(())
}

#[test]
fn args_require_a_valid_port_and_explicit_nonzero_game_pid() -> Result<()> {
    assert_eq!(
        parse_args(&["65535", "4294967295"])?,
        (NonZeroU16::MAX, NonZeroU32::MAX)
    );
    for args in [
        &["8172"][..],
        &["8172", "1", "extra"],
        &["0", "1"],
        &["65536", "1"],
        &["8172", "0"],
        &["8172", "-1"],
        &["8172", "4294967296"],
        &["http://127.0.0.1", "1"],
    ] {
        assert!(parse_args(args).is_err(), "accepted {args:?}");
    }
    Ok(())
}
