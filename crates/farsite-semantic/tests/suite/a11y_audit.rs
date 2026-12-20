use farsite_proto::{EngineKind, PageSnapshot, RawNode, Rect, RegionId, WcagLevel};
use farsite_semantic::{
    SemanticGraph, SemanticOptions, audit_snapshot, diff_a11y_reports, diff_aria_snapshots,
    extract_with_schema, render_aria_snapshot_yaml,
};

#[allow(clippy::too_many_arguments)]
fn mk_node(
    id: u64,
    parent: Option<u64>,
    tag: &str,
    role: &str,
    name: Option<&str>,
    text: &str,
    attrs: &[(&str, &str)],
    rect: Option<Rect>,
) -> RawNode {
    RawNode {
        id,
        parent_id: parent,
        frame_id: 0,
        tag: tag.into(),
        role: role.into(),
        name: name.map(ToString::to_string),
        value: None,
        attrs: attrs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        text: text.into(),
        states: Vec::new(),
        rect,
        occluded_by: None,
        listeners: Vec::new(),
        opacity: 1.0,
        offscreen: false,
        untrusted_content: false,
        aria_level: None,
        aria_controls: None,
        aria_owns: None,
        aria_activedescendant: None,
        aria_describedby: None,
        aria_errormessage: None,
        is_modal_top_layer: false,
        is_popover_open: false,
        is_content_editable: false,
    }
}

#[test]
fn a11y_audit_catches_wcag_violations_and_diffs_fixes() {
    let broken = PageSnapshot {
        engine: EngineKind::Chrome,
        url: "https://a11y.test/broken".into(),
        title: String::new(),
        generation: 1,
        tab_id: 0,
        doc_epoch: 0,
        viewport: (1280, 720),
        frames: Vec::new(),
        nodes: vec![
            mk_node(1, None, "div", "generic", None, "", &[("id", "dup")], None),
            mk_node(2, Some(1), "img", "img", None, "", &[("id", "dup"), ("src", "/a.png")], None),
            mk_node(3, Some(1), "button", "button", None, "", &[("aria-labelledby", "ghost")], Some(Rect { x: 0.0, y: 0.0, width: 20.0, height: 20.0 })),
            mk_node(4, Some(1), "h1", "heading", Some("Top"), "Top", &[], None),
            mk_node(5, Some(1), "h3", "heading", Some("Skipped"), "Skipped", &[], None),
            mk_node(6, Some(1), "input", "textbox", None, "", &[("type", "text")], None),
        ],
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    };

    let rep = audit_snapshot(&broken, WcagLevel::Aaa);
    let rules: Vec<&str> = rep.violations.iter().map(|v| v.rule.as_str()).collect();
    for expected in [
        "document-title",
        "landmark-main",
        "duplicate-id",
        "image-alt",
        "button-name",
        "aria-broken-ref",
        "heading-order",
        "label",
        "target-size-aaa",
    ] {
        assert!(rules.contains(&expected), "missing rule {expected} in {rules:?}");
    }

    // Fix document title and main landmark -> diff shows those resolved.
    let fixed = PageSnapshot {
        title: "Accessible Page".into(),
        nodes: vec![
            mk_node(1, None, "main", "main", None, "", &[], None),
            mk_node(2, Some(1), "button", "button", Some("Submit"), "Submit", &[], Some(Rect { x: 0.0, y: 0.0, width: 48.0, height: 48.0 })),
        ],
        ..broken
    };
    let rep2 = audit_snapshot(&fixed, WcagLevel::Aaa);
    assert_eq!(rep2.violation_count, 0);
    let diff = diff_a11y_reports(&rep, &rep2);
    assert!(diff.introduced.is_empty());
    assert_eq!(diff.resolved.len(), rep.violation_count);
}

#[test]
fn aria_snapshot_diff_and_zero_llm_schema_extraction() {
    let snap = PageSnapshot {
        engine: EngineKind::Chrome,
        url: "https://shop.test/product".into(),
        title: "Widget".into(),
        generation: 1,
        tab_id: 0,
        doc_epoch: 0,
        viewport: (1280, 720),
        frames: Vec::new(),
        nodes: vec![
            mk_node(1, None, "main", "main", Some("Product"), "", &[], None),
            mk_node(2, Some(1), "h1", "heading", Some("Super Widget"), "Super Widget", &[], None),
            mk_node(3, Some(1), "p", "generic", None, "Price: $49.99", &[], None),
            mk_node(4, Some(1), "ul", "list", None, "", &[], None),
            mk_node(5, Some(4), "li", "listitem", None, "Fast", &[], None),
            mk_node(6, Some(4), "li", "listitem", None, "Quiet", &[], None),
            mk_node(7, Some(1), "button", "button", Some("Buy Now"), "Buy Now", &[], Some(Rect { x: 0.0, y: 0.0, width: 100.0, height: 32.0 })),
        ],
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    };
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let main_id = graph
        .regions()
        .iter()
        .find(|r| r.raw_node_id == 1)
        .map(|r| r.summary.id)
        .unwrap_or(RegionId(0));

    let yaml = render_aria_snapshot_yaml(&graph, main_id).expect("aria yaml");
    assert!(yaml.contains("button \"Buy Now\""));
    let same = diff_aria_snapshots(&yaml, &yaml);
    assert!(same.matched);
    let changed = diff_aria_snapshots(&yaml, &yaml.replace("Buy Now", "Sold Out"));
    assert!(!changed.matched);
    assert!(changed.diff_lines.iter().any(|l| l.starts_with("- ")));
    assert!(changed.diff_lines.iter().any(|l| l.starts_with("+ ")));

    let schema = r#"{
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "price": { "type": "number" },
            "features": { "type": "array" },
            "sku": { "type": "string" }
        },
        "required": ["title", "price", "sku"]
    }"#;
    let extracted = extract_with_schema(&snap, &graph, main_id, schema).unwrap();
    assert_eq!(extracted.data["title"], "Super Widget");
    assert_eq!(extracted.data["price"], 49.99);
    assert_eq!(extracted.data["features"].as_array().unwrap().len(), 2);
    assert_eq!(extracted.missing_fields, vec!["sku"]);
}
