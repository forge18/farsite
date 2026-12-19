use serde::Deserialize;
use farsite_dom::SimDocument;
use farsite_layout::{OcclusionStatus, all_visible_boxes, check_occlusion, is_ancestor_or_self};
use farsite_net::corpus_server::CorpusServer;
use farsite_net::NetClient;
use farsite_proto::NodeState;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
struct Manifest {
    count: usize,
    pages: Vec<PageEntry>,
}

#[derive(Debug, Deserialize)]
struct PageEntry {
    file: String,
    title: String,
}

#[tokio::test]
async fn phase1_static_pipeline_across_all_25_corpus_pages() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/corpus");
    let server = CorpusServer::start(&root).await.expect("start corpus server");
    let net = NetClient::new().expect("create NetClient");

    let manifest_resp = net
        .get(&format!("{}/manifest.json", server.base_url()))
        .await
        .expect("fetch manifest");
    assert_eq!(manifest_resp.status, 200);
    let manifest: Manifest =
        serde_json::from_str(&manifest_resp.text()).expect("parse manifest.json");
    assert_eq!(manifest.count, 25);

    for page in &manifest.pages {
        let url = format!("{}/{}", server.base_url(), page.file);
        let resp = net
            .get(&url)
            .await
            .unwrap_or_else(|e| panic!("fetch {}: {e}", page.file));
        assert_eq!(resp.status, 200);

        let doc = SimDocument::from_html(&resp.text(), &resp.final_url, 1280, 720);
        assert_eq!(doc.title(), page.title, "title mismatch on {}", page.file);

        let boxes = all_visible_boxes(&doc);
        assert!(
            !boxes.is_empty(),
            "expected visible laid-out boxes on {}",
            page.file
        );
        assert!(
            !doc.accessibility_tree().nodes.is_empty(),
            "expected non-empty accessibility tree on {}",
            page.file
        );

        match page.file.as_str() {
            "02-login-form.html" => {
                let email = doc.get_element_by_id("email").unwrap();
                let (role, name) = doc.semantic_role_and_name(email).unwrap();
                assert_eq!(role, "textbox");
                assert_eq!(name.as_deref(), Some("Email"));
                assert!(doc.node_states(email).contains(&NodeState::Required));
                assert_eq!(check_occlusion(&doc, email), OcclusionStatus::Clear);
            }
            "03-validation-errors.html" => {
                let username = doc.get_element_by_id("username").unwrap();
                let submit = doc.get_element_by_id("submit-btn").unwrap();
                assert!(doc.node_states(username).contains(&NodeState::Invalid));
                assert!(doc.node_states(submit).contains(&NodeState::Disabled));
            }
            "04-cookie-overlay.html" => {
                let dl = doc.get_element_by_id("download-btn").unwrap();
                let banner = doc.get_element_by_id("cookie-banner").unwrap();
                let accept = doc.get_element_by_id("accept-cookies").unwrap();
                assert_eq!(check_occlusion(&doc, accept), OcclusionStatus::Clear);
                match check_occlusion(&doc, dl) {
                    OcclusionStatus::Occluded { by, .. } => {
                        assert!(is_ancestor_or_self(&doc, banner, by));
                    }
                    other => panic!("expected download-btn occluded by cookie banner, got {other:?}"),
                }
            }
            "19-sticky-header-occlusion.html" => {
                let nav = doc.get_element_by_id("sticky-nav").unwrap();
                let covered = doc.get_element_by_id("covered-btn").unwrap();
                let visible = doc.get_element_by_id("visible-btn").unwrap();
                assert_eq!(check_occlusion(&doc, visible), OcclusionStatus::Clear);
                match check_occlusion(&doc, covered) {
                    OcclusionStatus::Occluded { by, .. } => {
                        assert!(is_ancestor_or_self(&doc, nav, by));
                    }
                    other => panic!("expected covered-btn occluded by sticky-nav, got {other:?}"),
                }
            }
            _ => {}
        }
    }

    assert_eq!(net.history().len(), 26); // manifest + 25 pages
}
