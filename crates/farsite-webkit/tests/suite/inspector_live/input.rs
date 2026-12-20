//! Native input, file chooser, and emulation regressions.

use super::{inspector_server, isolated_client, open};
use farsite_proto::{ActionOp, EmulateConfig, FileChooserOp, SnapshotRef, TouchOp};
use farsite_semantic::SemanticOptions;
use farsite_testkit::TestSandbox;
use farsite_webkit::WebKitTab;
use std::time::Duration;

fn node_ref(tab: &WebKitTab, id: &str) -> SnapshotRef {
    let node = tab
        .snapshot()
        .nodes
        .iter()
        .find(|n| n.attr("id") == Some(id))
        .unwrap();
    tab.snapshot().node_ref(node.id)
}

#[tokio::test]
async fn inspector_click_and_type_into_input_and_contenteditable() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    tab.act(
        node_ref(&tab, "button"),
        &ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(tab.eval("window.clicked").await.unwrap(), "true");
    for (id, text, expression) in [
        ("input", "hello", "document.getElementById('input').value"),
        ("edit", "new", "document.getElementById('edit').textContent"),
    ] {
        tab.act(
            node_ref(&tab, id),
            &ActionOp::Type {
                text: text.into(),
                clear: true,
            },
            Duration::from_secs(2),
            SemanticOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(tab.eval(expression).await.unwrap(), text);
    }
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_file_upload_and_chooser() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let sandbox = TestSandbox::new("webkit-upload");
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    let file = sandbox.file("upload.txt");
    std::fs::write(&file, b"upload content").unwrap();
    let upload = node_ref(&tab, "upload");
    let path = farsite_proto::format_display_path(&file);
    tab.act(
        upload,
        &ActionOp::Upload { path: path.clone() },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("document.getElementById('upload').files[0].text()")
            .await
            .unwrap(),
        "upload content"
    );
    assert!(
        tab.act(
            node_ref(&tab, "upload"),
            &ActionOp::Upload {
                path: farsite_proto::format_display_path(&sandbox.file("missing.txt"))
            },
            Duration::from_secs(2),
            SemanticOptions::default()
        )
        .await
        .is_err()
    );
    tab.eval("document.getElementById('upload').click();true")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while tab.file_chooser(&FileChooserOp::Status).await.unwrap()["pending"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending file chooser");
    tab.file_chooser(&FileChooserOp::Set { paths: vec![path] })
        .await
        .unwrap();
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Status).await.unwrap()["pending"],
        false
    );
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_emulation_and_pinch() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    tab.emulate(&EmulateConfig {
        viewport: Some((700, 500)),
        dpr: Some(1.5),
        color_scheme: Some("dark".into()),
        reduced_motion: Some(true),
        media: Some("print".into()),
        user_agent: Some("Farsite WebKit Test".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(tab.eval("JSON.stringify([innerWidth,innerHeight,devicePixelRatio,matchMedia('(prefers-color-scheme:dark)').matches,matchMedia('(prefers-reduced-motion:reduce)').matches, matchMedia('print').matches,navigator.userAgent])").await.unwrap(),r#"[700,500,1.5,true,true,true,"Farsite WebKit Test"]"#);
    tab.touch(&TouchOp::Pinch {
        x: 300.0,
        y: 200.0,
        start_distance: 40.0,
        end_distance: 100.0,
        steps: 3,
        angle_deg: 0.0,
    })
    .await
    .expect("pinch");
    tab.close().await;
    client.close_context().await.unwrap();
}
