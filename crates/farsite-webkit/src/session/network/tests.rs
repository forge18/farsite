//! Partial emulation updates must not reset the user's device profile.
use super::*;

#[test]
fn partial_emulation_preserves_device_and_network_settings() {
    let mut cfg = EmulateConfig {
        viewport: Some((320, 640)),
        dpr: Some(2.0),
        is_mobile: Some(true),
        offline: Some(true),
        throttle: Some("3g".into()),
        ..Default::default()
    };
    merge_emulation(
        &mut cfg,
        &EmulateConfig {
            color_scheme: Some("dark".into()),
            offline: Some(false),
            ..Default::default()
        },
    );
    assert_eq!(cfg.viewport, Some((320, 640)));
    assert_eq!(cfg.dpr, Some(2.0));
    assert_eq!(cfg.is_mobile, Some(true));
    assert_eq!(cfg.offline, Some(false));
    assert_eq!(cfg.throttle.as_deref(), Some("3g"));
    assert_eq!(cfg.color_scheme.as_deref(), Some("dark"));
}

#[test]
fn url_cookies_filter_domain_path_security_and_partition() {
    let url = reqwest::Url::parse("https://sub.example.test/app/page").unwrap();
    let mut cookie =
        json!({"domain":".example.test","path":"/app","httpOnly":true,"secure":true,"expires":-1});
    assert!(crate::inspector::cookie_matches(&cookie, &url, 1.0));
    cookie["domain"] = json!("example.test");
    assert!(!crate::inspector::cookie_matches(&cookie, &url, 1.0));
    cookie["domain"] = json!(".example.test");
    cookie["path"] = json!("/ap");
    assert!(!crate::inspector::cookie_matches(&cookie, &url, 1.0));
    cookie["path"] = json!("/app");
    cookie["partitionKey"] = json!("https://other.test");
    assert!(!crate::inspector::cookie_matches(&cookie, &url, 1.0));
    cookie["partitionKey"] = Value::Null;
    cookie["expires"] = json!(1);
    assert!(!crate::inspector::cookie_matches(&cookie, &url, 1.0));
}
