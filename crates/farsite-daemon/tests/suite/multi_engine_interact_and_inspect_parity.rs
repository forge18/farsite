use crate::common::{eval_text, req, shared_daemon};
use farsite_proto::{
    ActionOp, AssertOp, EngineKind, ExtractFormat, GetProp, IpcCommand, IpcResponse, IsState,
    MouseOp, ReadFormat, RequestOptions, SnapshotRef, WaitSpec,
};
use farsite_testkit::start_html_server;

fn installed_engines() -> Vec<EngineKind> {
    let mut e = vec![EngineKind::Chrome];
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "Chrome is required"
    );
    if farsite_bidi::find_firefox_binary().is_some() {
        e.push(EngineKind::Firefox);
    }
    if farsite_webkit::find_webkit_binary(false).is_some() {
        e.push(EngineKind::Webkit);
    }
    e
}

async fn target(
    d: &mut crate::common::SessionGuard,
    o: &RequestOptions,
    selector: &str,
) -> SnapshotRef {
    let r = d
        .handle_request(req(
            IpcCommand::FindSelector {
                selector: selector.into(),
                xpath: false,
                limit: 1,
                pierce_shadow: true,
            },
            o.clone(),
        ))
        .await;
    let IpcResponse::Json { value } = r else {
        panic!("find {selector}: {r:?}")
    };
    value["hits"][0]["ref"].as_str().unwrap().parse().unwrap()
}

async fn run_forms_widgets_and_drag_actions() {
    let base = start_html_server(r#"<input id=txt><select id=sel><option value=a>A</option><option value=b>B</option></select><input id=chk type=checkbox><button id=hov>Hover</button><div id=src draggable=true>Src</div><div id=dst>Dst</div><script>window.events=[];for(const x of ['hov','src','dst'])document.getElementById(x).addEventListener('click',()=>events.push(x));document.getElementById('dst').addEventListener('drop',()=>events.push('drop'));document.getElementById('dst').addEventListener('dragover',e=>e.preventDefault())</script>"#).await;
    for engine in installed_engines() {
        let mut d = shared_daemon("multi-interact").await;
        let o = RequestOptions {
            engine,
            ..Default::default()
        };
        assert!(matches!(
            d.handle_request(req(
                IpcCommand::Open {
                    url: base.clone(),
                    headed: false
                },
                o.clone()
            ))
            .await,
            IpcResponse::Map(_)
        ));
        for (s, a) in [
            (
                "#txt",
                ActionOp::Type {
                    text: "typed".into(),
                    clear: true,
                },
            ),
            ("#sel", ActionOp::Select { value: "b".into() }),
            ("#chk", ActionOp::Check),
            ("#chk", ActionOp::Uncheck),
            ("#hov", ActionOp::Hover),
            ("#txt", ActionOp::Focus),
            ("#txt", ActionOp::Press { key: "End".into() }),
        ] {
            let t = target(&mut d, &o, s).await;
            let r = d
                .handle_request(req(
                    IpcCommand::Act {
                        target: t,
                        action: a,
                        adaptive_key: None,
                    },
                    o.clone(),
                ))
                .await;
            assert!(!r.is_failure(), "{engine:?}: {r:?}");
        }
        let src = target(&mut d, &o, "#src").await;
        let dst = target(&mut d, &o, "#dst").await;
        let dragged = d.handle_request(req(IpcCommand::Act { target: src, action: ActionOp::DragTo { target: dst }, adaptive_key: None }, o.clone())).await;
        assert!(!dragged.is_failure(), "{engine:?}: {dragged:?}");
        let r = d
            .handle_request(req(
                IpcCommand::Mouse {
                    op: MouseOp::Click {
                        x: 10.0,
                        y: 10.0,
                        button: "left".into(),
                        click_count: 1,
                        modifiers: vec![],
                    },
                },
                o.clone(),
            ))
            .await;
        assert!(!r.is_failure(), "{engine:?}: {r:?}");
        assert_eq!(
            eval_text(&mut d, &o, "JSON.stringify([txt.value,sel.value,chk.checked])").await,
            "[\"typed\",\"b\",false]"
        );
    }
}

#[tokio::test]
async fn forms_widgets_and_drag_actions_work_across_engines() {
    run_forms_widgets_and_drag_actions().await;
}

async fn run_assertions_wait_read_extract_get_and_is() {
    let base=start_html_server(r#"<!doctype html><title>Inspect</title><main><h1>Parity Title</h1><input id=email aria-label=Email value='a@b.test'><input id=c type=checkbox checked><button id=btn class='primary'>Save</button></main>"#).await;
    for engine in installed_engines() {
        let mut d = shared_daemon("multi-inspect").await;
        let o = RequestOptions {
            engine,
            ..Default::default()
        };
        assert!(matches!(
            d.handle_request(req(
                IpcCommand::Open {
                    url: base.clone(),
                    headed: false
                },
                o.clone()
            ))
            .await,
            IpcResponse::Map(_)
        ));
        let email = target(&mut d, &o, "#email").await;
        let check = target(&mut d, &o, "#c").await;
        let btn = target(&mut d, &o, "#btn").await;
        for op in [
            AssertOp::Text {
                needle: "Parity Title".into(),
            },
            AssertOp::TextRegex {
                pattern: "Parity.*Title".into(),
            },
            AssertOp::Url {
                pattern: format!("{base}*"),
            },
            AssertOp::Title {
                pattern: "Inspect".into(),
            },
            AssertOp::Visible { target: btn },
            AssertOp::Enabled { target: btn },
            AssertOp::Checked { target: check },
            AssertOp::Editable { target: email },
            AssertOp::AccessibleName {
                target: email,
                expected: "Email".into(),
            },
            AssertOp::Class {
                target: btn,
                class_name: "primary".into(),
                exact: false,
            },
            AssertOp::Not {
                inner: Box::new(AssertOp::Text {
                    needle: "missing".into(),
                }),
            },
        ] {
            let r = d
                .handle_request(req(
                    IpcCommand::Assert {
                        op,
                        timeout_ms: None,
                    },
                    o.clone(),
                ))
                .await;
            assert!(!r.is_failure(), "{engine:?}: {r:?}");
        }
        for w in [
            WaitSpec {
                target: Some(btn),
                state: Some(farsite_proto::WaitElementState::Visible),
                ..Default::default()
            },
            WaitSpec {
                network_idle: true,
                ..Default::default()
            },
            WaitSpec {
                fn_expr: Some("document.title==='Inspect'".into()),
                ..Default::default()
            },
        ] {
            let r = d.handle_request(req(IpcCommand::Wait(w), o.clone())).await;
            assert!(!r.is_failure(), "{engine:?}: {r:?}");
        }
        for f in [ReadFormat::Md, ReadFormat::Text, ReadFormat::Json] {
            assert!(
                !d.handle_request(req(IpcCommand::Read { format: f }, o.clone()))
                    .await
                    .is_failure()
            );
        }
        let IpcResponse::Map(map) = d.handle_request(req(IpcCommand::Map, o.clone())).await else {
            panic!("map")
        };
        let region = map.regions[0].id;
        for f in [ExtractFormat::Md, ExtractFormat::Json, ExtractFormat::Csv] {
            assert!(
                !d.handle_request(req(
                    IpcCommand::Extract {
                        region,
                        format: f,
                        schema: None,
                        out: None
                    },
                    o.clone()
                ))
                .await
                .is_failure()
            );
        }
        for p in [
            GetProp::Text,
            GetProp::Html,
            GetProp::Value,
            GetProp::Attr {
                name: "aria-label".into(),
            },
            GetProp::Box,
            GetProp::Title,
            GetProp::Url,
        ] {
            let t = if matches!(p, GetProp::Text | GetProp::Html | GetProp::Value | GetProp::Attr { .. } | GetProp::Box) {
                Some(email)
            } else {
                None
            };
            assert!(
                !d.handle_request(req(IpcCommand::Get { prop: p, target: t }, o.clone()))
                    .await
                    .is_failure()
            );
        }
        for (state, t) in [
            (IsState::Visible, btn),
            (IsState::Enabled, btn),
            (IsState::Checked, check),
        ] {
            assert!(
                !d.handle_request(req(IpcCommand::Is { state, target: t }, o.clone()))
                    .await
                    .is_failure()
            );
        }
    }
}

#[tokio::test]
async fn assertions_wait_read_extract_get_and_is_work_across_engines() {
    run_assertions_wait_read_extract_get_and_is().await;
}
