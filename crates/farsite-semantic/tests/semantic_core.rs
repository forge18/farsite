//! Consolidated `farsite-semantic` core tests: causal diffs, loop detection, ref validation, extraction, and token budgets.

use farsite_dom::SimDocument;
use farsite_proto::{DiagnosticCode, ExtractFormat, RegionKind};
use farsite_semantic::{
    ExtractedContent, LoopDetector, SemanticGraph, compute_causal_diff, extract_page_hints,
    extract_region, inspect_dom_node, validate_action_target,
};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
struct Manifest {
    pages: Vec<PageEntry>,
}

#[derive(Deserialize)]
struct PageEntry {
    file: String,
}

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join("fixtures/corpus")
}

fn load_corpus(file: &str) -> SimDocument {
    let html = std::fs::read_to_string(corpus_dir().join(file)).unwrap();
    SimDocument::from_html(&html, format!("http://localhost/{file}"), 1280, 720)
}

#[test]
fn causal_diff_captures_dialogs_and_inline_errors() {
    let html = r#"<!doctype html><html><body><main>
        <button id="open">Open</button><span id="err" role="alert"></span>
        <div id="dlg" role="dialog" aria-modal="true" aria-label="Confirm" class="hidden">
            <button id="yes">Confirm</button>
        </div></main></body></html>"#;
    let mut doc = SimDocument::from_html(html, "http://localhost/diff", 1024, 768);
    let before = SemanticGraph::build(&doc);
    let prev_url = doc.url().to_string();
    doc.clear_dirty();

    let (dlg, err) = (doc.get_element_by_id("dlg").unwrap(), doc.get_element_by_id("err").unwrap());
    {
        let mut m = doc.mutate();
        m.clear_attribute(dlg, "class");
        m.set_element_text_content(err, "Field is required");
    }
    doc.resolve();
    let diff = compute_causal_diff(&doc, &before, &SemanticGraph::build(&doc), &prev_url);
    assert!(!diff.no_effect && diff.from_gen == 1 && diff.to_gen == 2);
    assert_eq!(diff.dialogs_opened[0].label.as_deref(), Some("Confirm"));
    assert_eq!(diff.errors_appeared, vec!["Field is required".to_string()]);
    assert!(diff.added.iter().any(|n| n.name.as_deref() == Some("Confirm")));
}

#[test]
fn dead_click_and_loop_detector_suggest_clickable_ancestor() {
    let mut doc = load_corpus("12-div-soup-buttons.html");
    let (parent, inner) = (doc.get_element_by_id("parent-clickable").unwrap(), doc.get_element_by_id("inner-label").unwrap());
    doc.register_listener(parent, "click");
    doc.clear_dirty();

    let g1 = SemanticGraph::build(&doc);
    let no_diff = compute_causal_diff(&doc, &g1, &g1, doc.url());
    assert!(no_diff.no_effect);

    let mut detector = LoopDetector::default();
    let (inner_ref, parent_ref) = (doc.snapshot_ref(inner), doc.snapshot_ref(parent));
    let d1 = detector.record_and_diagnose(&doc, "click", inner, inner_ref, &no_diff).unwrap();
    assert_eq!((d1.code, d1.suggested_ref), (DiagnosticCode::NoListener, Some(parent_ref)));
    let d2 = detector.record_and_diagnose(&doc, "click", inner, inner_ref, &no_diff).unwrap();
    assert_eq!((d2.code, d2.suggested_ref), (DiagnosticCode::LoopDetected, Some(parent_ref)));
}

#[test]
fn snapshot_refs_fail_closed_on_stale_and_detached_nodes() {
    let mut doc = load_corpus("02-login-form.html");
    let email = doc.get_element_by_id("email").unwrap();
    let old_ref = doc.snapshot_ref(email);
    assert!(validate_action_target(&doc, old_ref).is_ok());

    doc.mutate().set_attribute(email, "value", "user@example.com");
    assert_eq!(validate_action_target(&doc, old_ref).unwrap_err().code, DiagnosticCode::StaleRef);

    let raw_id = email.as_u64();
    doc.mutate().remove_node(email);
    let detached_ref = farsite_proto::SnapshotRef::new(doc.generation(), raw_id);
    assert_eq!(validate_action_target(&doc, detached_ref).unwrap_err().code, DiagnosticCode::Detached);
}

#[test]
fn snapshot_refs_fail_closed_on_disabled_and_occluded_targets() {
    let val_doc = load_corpus("03-validation-errors.html");
    let submit = val_doc.get_element_by_id("submit-btn").unwrap();
    assert_eq!(validate_action_target(&val_doc, val_doc.snapshot_ref(submit)).unwrap_err().code, DiagnosticCode::Disabled);

    let cookie_doc = load_corpus("04-cookie-overlay.html");
    let dl = cookie_doc.get_element_by_id("download-btn").unwrap();
    let accept = cookie_doc.get_element_by_id("accept-cookies").unwrap();
    let occ = validate_action_target(&cookie_doc, cookie_doc.snapshot_ref(dl)).unwrap_err();
    assert_eq!(occ.code, DiagnosticCode::Occluded);
    assert!(occ.blocking_ref.is_some() && occ.suggested_ref == Some(cookie_doc.snapshot_ref(accept)));
}

#[test]
fn extracts_structured_table_and_markdown_article() {
    let table_doc = load_corpus("06-data-table.html");
    let tg = SemanticGraph::build(&table_doc);
    let tid = tg.regions().iter().find(|r| r.summary.kind == RegionKind::Table).unwrap().summary.id;
    let ExtractedContent::Json(val) = extract_region(&table_doc, &tg, tid, ExtractFormat::Table).unwrap() else {
        panic!("expected JSON table");
    };
    assert_eq!((val["headers"].as_array().unwrap().len(), val["rows"].as_array().unwrap().len()), (5, 4));
    assert_eq!(val["rows"][0][1], "Acme Corp");

    let art_doc = load_corpus("01-static-article.html");
    let ag = SemanticGraph::build(&art_doc);
    let mid = ag.regions().iter().find(|r| r.summary.kind == RegionKind::Main).unwrap().summary.id;
    let ExtractedContent::Markdown(md) = extract_region(&art_doc, &ag, mid, ExtractFormat::Md).unwrap() else {
        panic!("expected Markdown");
    };
    assert!(md.contains("# Agent-First Browsing") && md.contains("farsite open https://example.com"));
}

#[test]
fn extracts_json_ld_form_tools_and_dom_node_inspection() {
    let doc = load_corpus("23-structured-metadata.html");
    let hints = extract_page_hints(&doc);
    assert_eq!((hints.json_ld.len(), hints.json_ld[0]["name"].as_str()), (1, Some("FlightSearch")));
    assert_eq!((hints.form_tools[0].toolname.as_str(), hints.form_tools[0].fields.len()), ("search_flights", 2));

    let orig = doc.get_element_by_id("orig").unwrap();
    let insp = inspect_dom_node(&doc, doc.snapshot_ref(orig), true, true, true).unwrap();
    assert_eq!((insp.tag.as_str(), insp.role.as_str()), ("input", "textbox"));
    assert!(insp.html.unwrap().contains("name=\"origin\"") && !insp.styles.unwrap().is_empty());
}

#[test]
fn semantic_map_and_zoom_stay_within_token_budgets_across_all_25_corpus_pages() {
    let manifest: Manifest = serde_json::from_str(&std::fs::read_to_string(corpus_dir().join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.pages.len(), 25);
    for page in &manifest.pages {
        let doc = load_corpus(&page.file);
        let graph = SemanticGraph::build(&doc);
        let map = graph.region_map();
        assert!(!map.regions.is_empty(), "empty region map on {}", page.file);
        assert!(map.format_compact().len().div_ceil(4) < 500, "map budget exceeded on {}", page.file);
        for region in &map.regions {
            let zoom = graph.zoom(region.id).expect("zoom region");
            assert!(zoom.format_compact().len().div_ceil(4) < 1000, "zoom budget exceeded on {}", page.file);
        }
    }
}
