use farsite_bidi::{BidiConnection, collect_bidi_snapshot};
use farsite_proto::{EngineKind, FindQuery};
use farsite_semantic::{MASKED_PLACEHOLDER, SemanticGraph, SemanticOptions, find_targets};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_multiframe_bidi_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("");
            let result = match method {
                "browsingContext.getTree" => json!({
                    "contexts": [{
                        "context": "root-ctx",
                        "url": "https://app.example.test/",
                        "children": [{
                            "context": "child-ctx",
                            "url": "https://payments.thirdparty.test/embed",
                            "children": []
                        }]
                    }]
                }),
                "script.evaluate" => {
                    let target = req["params"]["target"]["context"].as_str().unwrap_or("");
                    let expr = req["params"]["expression"].as_str().unwrap_or("");
                    if expr.contains("__farsiteCollectSnapshot") {
                        let payload = if target == "root-ctx" {
                            json!({
                                "url": "https://app.example.test/",
                                "title": "Checkout App",
                                "viewport": [1280, 720],
                                "nodes": [
                                    { "id": 1, "parent_id": null, "frame_id": 0, "tag": "main", "role": "main", "name": null, "value": null, "attrs": [], "text": "Checkout", "states": [], "rect": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0 }, "occluded_by": null, "listeners": [], "opacity": 1.0, "offscreen": false, "untrusted_content": false },
                                    { "id": 2, "parent_id": 1, "frame_id": 0, "tag": "button", "role": "button", "name": "Review Order", "value": null, "attrs": [], "text": "Review Order", "states": [], "rect": { "x": 20.0, "y": 20.0, "width": 140.0, "height": 40.0 }, "occluded_by": null, "listeners": ["click"], "opacity": 1.0, "offscreen": false, "untrusted_content": false }
                                ],
                                "dirty_ids": [],
                                "removed_refs": [],
                                "iframe_rects": [{ "src": "https://payments.thirdparty.test/embed", "x": 100.0, "y": 200.0 }]
                            })
                        } else {
                            json!({
                                "url": "https://payments.thirdparty.test/embed",
                                "title": "Card Frame",
                                "viewport": [400, 150],
                                "nodes": [
                                    { "id": 1000001, "parent_id": null, "frame_id": 1, "tag": "main", "role": "main", "name": null, "value": null, "attrs": [], "text": "Card", "states": [], "rect": { "x": 100.0, "y": 200.0, "width": 400.0, "height": 150.0 }, "occluded_by": null, "listeners": [], "opacity": 1.0, "offscreen": false, "untrusted_content": false },
                                    { "id": 1000002, "parent_id": 1000001, "frame_id": 1, "tag": "button", "role": "button", "name": "Pay Now", "value": null, "attrs": [], "text": "Pay Now", "states": [], "rect": { "x": 120.0, "y": 230.0, "width": 120.0, "height": 36.0 }, "occluded_by": null, "listeners": ["click"], "opacity": 1.0, "offscreen": false, "untrusted_content": false }
                                ],
                                "dirty_ids": [],
                                "removed_refs": [],
                                "iframe_rects": []
                            })
                        };
                        json!({ "type": "success", "result": { "type": "string", "value": payload.to_string() } })
                    } else {
                        json!({ "type": "success", "result": { "type": "undefined" } })
                    }
                }
                _ => json!({}),
            };
            let _ = ws
                .send(Message::Text(
                    json!({ "type": "success", "id": id, "result": result }).to_string().into(),
                ))
                .await;
        }
    });
    format!("ws://{addr}/session")
}

#[tokio::test]
async fn bidi_stitches_cross_origin_child_frames_and_enforces_ucm_masking() {
    let ws_url = spawn_multiframe_bidi_server().await;
    let bidi = BidiConnection::connect(&ws_url).await.unwrap();

    let (snap, children) = collect_bidi_snapshot(&bidi, "root-ctx", 1, None)
        .await
        .unwrap();
    assert_eq!(snap.engine, EngineKind::Firefox);
    assert_eq!(snap.frames.len(), 2);
    assert_eq!(children.len(), 1);
    assert_eq!(snap.frames[1].offset_x, 100.0);
    assert_eq!(snap.frames[1].offset_y, 200.0);

    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let hits = find_targets(
        &snap,
        &graph,
        &FindQuery {
            query: "pay now".into(),
            role: Some("button".into()),
            region: None,
            limit: 3, ..FindQuery::default() },
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].r#ref.node_id, 1_000_002);

    // Cross-origin frame is automatically marked untrusted under `--mask-untrusted` (UCM)
    let masked = SemanticGraph::from_snapshot(
        &snap,
        SemanticOptions {
            mask_untrusted: true,
            ..Default::default()
        },
    );
    let names: Vec<String> = masked
        .regions()
        .iter()
        .flat_map(|r| r.nodes.iter().filter_map(|n| n.name.clone()))
        .collect();
    assert!(names.contains(&"Review Order".to_string()));
    assert!(names.contains(&MASKED_PLACEHOLDER.to_string()));
    assert!(!names.contains(&"Pay Now".to_string()));
}
