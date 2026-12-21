//! Only publish completed frames from the negotiated bridge. Wrong receipts or
//! paths must not make the daemon inspect an unrelated local file.

use super::*;
use std::{cell::Cell, fs};

fn receipt(id: u64, state: &str) -> Value {
    json!({"ok":true, "data":{
        "capture_id":id, "state":state, "path": "/tmp/automation-bridge/screenshot-173-1.png",
        "width":1, "height":1, "format":"png", "sha256":null, "failure_reason":null
    }})
}

#[test]
fn health_must_advertise_screenshot_on_a_debug_bridge() {
    for (reply, expected) in [
        (
            json!({"ok":true,"data":{"debug":true,"capabilities":["screenshot"]}}),
            true,
        ),
        (
            json!({"ok":true,"data":{"debug":true,"capabilities":["scene"]}}),
            false,
        ),
        (
            json!({"ok":true,"data":{"debug":false,"capabilities":["screenshot"]}}),
            false,
        ),
        (
            json!({"ok":false,"data":{"debug":true,"capabilities":["screenshot"]}}),
            false,
        ),
        (json!("stock profiler HTML"), false),
    ] {
        assert_eq!(
            available(&|route| {
                assert_eq!(route, HEALTH);
                Ok(reply.clone())
            }),
            expected
        );
    }
    assert!(!available(&|_| Err("bridge not present".into())));
}

#[test]
fn capture_polls_the_requested_id_to_completion() -> Result<()> {
    let polled = Cell::new(false);
    let frame = wait_for_frame(
        &|route| match route {
            START => Ok(receipt(1, "pending")),
            "/automation-bridge/v2/screenshot/status?capture_id=1" => {
                assert!(!polled.replace(true));
                Ok(receipt(1, "complete"))
            }
            _ => panic!("Unexpected route: {route}"),
        },
        Duration::from_secs(1),
    )?;
    assert!(polled.get());
    assert_eq!(frame.capture_id, 1);
    assert!(matches!(frame.state, State::Complete));
    Ok(())
}

#[test]
fn capture_rejects_timeout_failure_and_mismatched_receipts() {
    let timed_out = wait_for_frame(
        &|route| {
            assert_eq!(route, START);
            Ok(receipt(1, "pending"))
        },
        Duration::ZERO,
    );
    assert!(timed_out.err().unwrap().to_string().contains("timeout"));
    let failed = wait_for_frame(
        &|_| {
            let mut failed = receipt(1, "failed");
            failed["data"]["failure_reason"] = json!("readback failed");
            Ok(failed)
        },
        Duration::from_secs(1),
    );
    assert!(
        failed
            .err()
            .unwrap()
            .to_string()
            .contains("readback failed")
    );
    for (id, changed_path) in [(2, false), (1, true)] {
        let result = wait_for_frame(
            &|route| {
                if route == START {
                    return Ok(receipt(1, "pending"));
                }
                let mut changed = receipt(id, "complete");
                if changed_path {
                    changed["data"]["path"] = json!("/tmp/automation-bridge/screenshot-999-1.png");
                }
                Ok(changed)
            },
            Duration::from_secs(1),
        );
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("different screenshot receipt")
        );
    }
}

#[test]
fn capture_checks_temp_path_png_dimensions_and_receipt_hash() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("automation-bridge");
    fs::create_dir(&dir)?;
    let path = dir.join("screenshot-173-1.png");
    // Header of a 1x1 PNG; the daemon is responsible for decoding the full image.
    let bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
    fs::write(&path, bytes)?;
    let mut frame: Receipt = data(receipt(1, "complete"))?;
    frame.path = path.to_str().ok_or("non-UTF-8 test path")?.to_owned();
    frame.sha256 = Some(format!("{:x}", Sha256::digest(bytes)));
    assert_eq!(verify_frame(&frame, temp.path())?, path.canonicalize()?);
    frame.width = 2;
    assert!(verify_frame(&frame, temp.path()).is_err());
    frame.width = 1;
    frame.capture_id = 2;
    assert!(verify_frame(&frame, temp.path()).is_err());
    frame.capture_id = 1;
    let unrelated = temp.path().join("screenshot-173-1.png");
    fs::write(&unrelated, bytes)?;
    frame.path = unrelated.to_str().ok_or("non-UTF-8 test path")?.to_owned();
    assert!(verify_frame(&frame, temp.path()).is_err());
    frame.path = path.to_str().ok_or("non-UTF-8 test path")?.to_owned();
    frame.sha256 = None;
    assert!(verify_frame(&frame, temp.path()).is_err());
    Ok(())
}
