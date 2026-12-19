//! Deterministic, zero-LLM-cost page-health and obstacle classifier.
//!
//! Runs directly on the engine-agnostic [`PageSnapshot`] IR so Chrome,
//! Firefox, and WebKit all emit identical classifications.

use farsite_proto::{NodeState, PageHealthReport, PageHealthStatus, PageSnapshot, RawNode};

const IGNORED_TEXT_TAGS: &[&str] = &[
    "script", "style", "head", "meta", "link", "noscript", "title", "template",
];

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "tab",
    "option",
    "menuitem",
];

const CHALLENGE_ATTR_MARKERS: &[&str] = &[
    "challenges.cloudflare.com",
    "cf-turnstile",
    "cf-chl-",
    "hcaptcha.com",
    "h-captcha",
    "g-recaptcha",
    "recaptcha/api",
    "px-captcha",
    "arkoselabs",
    "datadome",
];

const CHALLENGE_TEXT_MARKERS: &[&str] = &[
    "just a moment...",
    "checking your browser",
    "verify you are human",
    "verifying you are human",
    "attention required! | cloudflare",
    "please complete the security check",
    "enable javascript and cookies to continue",
];

const RATE_LIMIT_MARKERS: &[&str] = &[
    "too many requests",
    "rate limit exceeded",
    "rate-limit exceeded",
    "http 429",
    "error 429",
];

const SOFT_404_MARKERS: &[&str] = &[
    "404",
    "page not found",
    "not found",
    "cannot be found",
    "could not be found",
    "doesn't exist",
    "does not exist",
];

const LOGIN_PATH_MARKERS: &[&str] = &[
    "/login",
    "/signin",
    "/sign-in",
    "/log-in",
    "/auth",
    "/sso",
    "/oauth",
    "/session/new",
];

const LOGIN_TEXT_MARKERS: &[&str] = &[
    "sign in",
    "log in",
    "login",
    "sign-in",
    "authenticate",
    "enter your password",
];

/// Classify the current page into a deterministic [`PageHealthReport`].
pub fn classify_page_health(
    snapshot: &PageSnapshot,
    http_status: Option<u16>,
) -> PageHealthReport {
    let title_lc = snapshot.title.trim().to_ascii_lowercase();
    let url_lc = snapshot.url.to_ascii_lowercase();

    let mut headings_lc = Vec::new();
    let mut visible_text = String::new();
    let mut visible_interactive = 0usize;
    let mut has_visible_password_input = false;
    let mut challenge_evidence = Vec::new();

    for node in &snapshot.nodes {
        let tag_lc = node.tag.to_ascii_lowercase();
        let is_hidden = node.states.contains(&NodeState::Hidden);

        // Inspect attributes even on iframes/scripts/divs for challenge widgets.
        collect_challenge_attr_evidence(node, &mut challenge_evidence);

        if is_hidden || IGNORED_TEXT_TAGS.contains(&tag_lc.as_str()) {
            continue;
        }

        let has_box = node
            .rect
            .is_some_and(|r| r.width > 0.0 && r.height > 0.0);

        if matches!(tag_lc.as_str(), "h1" | "h2") {
            let h = node.text.trim().to_ascii_lowercase();
            if !h.is_empty() {
                headings_lc.push(h);
            }
        }

        let txt = node.text.trim();
        if !txt.is_empty() && visible_text.len() < 4096 {
            if !visible_text.is_empty() {
                visible_text.push(' ');
            }
            visible_text.push_str(txt);
        }

        if has_box && is_interactive_node(node) {
            visible_interactive += 1;
        }

        if has_box
            && tag_lc == "input"
            && node
                .attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("password"))
        {
            has_visible_password_input = true;
        }
    }

    let body_lc = visible_text.to_ascii_lowercase();
    let headings_joined = headings_lc.join(" ");

    // 1. Rate limiting (HTTP 429 or explicit rate-limit copy).
    if http_status == Some(429) {
        return PageHealthReport {
            status: PageHealthStatus::RateLimited,
            confidence: 0.98,
            evidence: vec!["http_status=429".into()],
            handoff_recommended: false,
        };
    }
    if let Some(m) = find_marker(&title_lc, RATE_LIMIT_MARKERS)
        .or_else(|| find_marker(&headings_joined, RATE_LIMIT_MARKERS))
        .or_else(|| {
            (body_lc.len() < 1200)
                .then(|| find_marker(&body_lc, RATE_LIMIT_MARKERS))
                .flatten()
        })
    {
        return PageHealthReport {
            status: PageHealthStatus::RateLimited,
            confidence: 0.88,
            evidence: vec![format!("text:{m}")],
            handoff_recommended: false,
        };
    }

    // 2. Anti-bot / challenge gate (never bypassed; recommends human handoff).
    if let Some(m) = find_marker(&title_lc, CHALLENGE_TEXT_MARKERS)
        .or_else(|| find_marker(&headings_joined, CHALLENGE_TEXT_MARKERS))
        .or_else(|| find_marker(&body_lc, CHALLENGE_TEXT_MARKERS))
    {
        challenge_evidence.push(format!("text:{m}"));
    }
    if !challenge_evidence.is_empty() {
        let boosted = matches!(http_status, Some(403 | 503));
        if let Some(st) = http_status
            && boosted
        {
            challenge_evidence.push(format!("http_status={st}"));
        }
        challenge_evidence.truncate(4);
        return PageHealthReport {
            status: PageHealthStatus::ChallengeGate,
            confidence: if boosted || challenge_evidence.len() >= 2 {
                0.96
            } else {
                0.88
            },
            evidence: challenge_evidence,
            handoff_recommended: true,
        };
    }

    // 3. Login wall (visible password input on auth route, auth heading, or compact login screen).
    if has_visible_password_input {
        let mut ev = vec!["input[type=password]".to_string()];
        let path_hit = find_marker(&url_lc, LOGIN_PATH_MARKERS);
        let text_hit = find_marker(&title_lc, LOGIN_TEXT_MARKERS)
            .or_else(|| find_marker(&headings_joined, LOGIN_TEXT_MARKERS));
        if let Some(p) = path_hit {
            ev.push(format!("url:{p}"));
        }
        if let Some(t) = text_hit {
            ev.push(format!("heading:{t}"));
        }
        if path_hit.is_some() || text_hit.is_some() || visible_interactive <= 8 {
            return PageHealthReport {
                status: PageHealthStatus::LoginWall,
                confidence: if path_hit.is_some() && text_hit.is_some() {
                    0.95
                } else {
                    0.85
                },
                evidence: ev,
                handoff_recommended: true,
            };
        }
    }

    // 4. Hard or soft 404.
    if matches!(http_status, Some(404 | 410)) {
        return PageHealthReport {
            status: PageHealthStatus::Soft404,
            confidence: 0.98,
            evidence: vec![format!("http_status={}", http_status.unwrap_or(404))],
            handoff_recommended: false,
        };
    }
    if let Some(m) = find_marker(&title_lc, SOFT_404_MARKERS)
        .or_else(|| find_marker(&headings_joined, SOFT_404_MARKERS))
        && body_lc.len() < 1200
    {
        return PageHealthReport {
            status: PageHealthStatus::Soft404,
            confidence: 0.85,
            evidence: vec![format!("heading_or_title:{m}")],
            handoff_recommended: false,
        };
    }

    // 5. Empty SPA shell / blank document.
    if visible_interactive == 0 && visible_text.trim().len() < 20 {
        return PageHealthReport {
            status: PageHealthStatus::EmptyShell,
            confidence: 0.90,
            evidence: vec![format!(
                "visible_interactive=0,visible_text_len={}",
                visible_text.trim().len()
            )],
            handoff_recommended: false,
        };
    }

    PageHealthReport {
        status: PageHealthStatus::Ready,
        confidence: 1.0,
        evidence: Vec::new(),
        handoff_recommended: false,
    }
}

fn is_interactive_node(node: &RawNode) -> bool {
    INTERACTIVE_ROLES.contains(&node.role.as_str())
        || node.attr("contenteditable") == Some("true")
        || node
            .listeners
            .iter()
            .any(|l| matches!(l.as_str(), "click" | "mousedown" | "pointerdown"))
}

fn collect_challenge_attr_evidence(node: &RawNode, out: &mut Vec<String>) {
    if out.len() >= 3 {
        return;
    }
    for (k, v) in &node.attrs {
        if !matches!(
            k.to_ascii_lowercase().as_str(),
            "src" | "class" | "id" | "data-sitekey" | "name"
        ) {
            continue;
        }
        let v_lc = v.to_ascii_lowercase();
        if let Some(marker) = find_marker(&v_lc, CHALLENGE_ATTR_MARKERS) {
            let tag = format!("attr:{k}={marker}");
            if !out.contains(&tag) {
                out.push(tag);
            }
            return;
        }
    }
}

fn find_marker<'a>(haystack: &str, markers: &'a [&'a str]) -> Option<&'a str> {
    markers.iter().copied().find(|m| haystack.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{EngineKind, Rect};

    fn node(id: u64, tag: &str, role: &str, text: &str, attrs: Vec<(&str, &str)>) -> RawNode {
        RawNode {
            id,
            parent_id: Some(1),
            frame_id: 0,
            tag: tag.into(),
            role: role.into(),
            name: (!text.is_empty()).then(|| text.into()),
            text: text.into(),
            value: None,
            attrs: attrs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            states: Vec::new(),
            rect: Some(Rect {
                x: 10.0,
                y: 10.0,
                width: 100.0,
                height: 30.0,
            }),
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

    fn snap(url: &str, title: &str, nodes: Vec<RawNode>) -> PageSnapshot {
        PageSnapshot {
            url: url.into(),
            title: title.into(),
            generation: 1,
            tab_id: 0,
            doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (1280, 800),
            frames: Vec::new(),
            nodes,
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        }
    }

    #[test]
    fn classifies_all_six_statuses() {
        let ready = snap(
            "https://app.example/home",
            "Dashboard",
            vec![node(2, "button", "button", "Create Project", vec![])],
        );
        assert_eq!(classify_page_health(&ready, Some(200)).status, PageHealthStatus::Ready);

        let soft404 = snap(
            "https://app.example/missing",
            "404 - Page Not Found",
            vec![node(2, "h1", "heading", "Page Not Found", vec![])],
        );
        assert_eq!(classify_page_health(&soft404, Some(200)).status, PageHealthStatus::Soft404);

        let login = snap(
            "https://app.example/login",
            "Sign In",
            vec![node(2, "input", "textbox", "", vec![("type", "password")])],
        );
        let login_rep = classify_page_health(&login, Some(200));
        assert_eq!(login_rep.status, PageHealthStatus::LoginWall);
        assert!(login_rep.handoff_recommended);

        let gate = snap(
            "https://app.example/",
            "Just a moment...",
            vec![node(2, "div", "generic", "", vec![("class", "cf-turnstile")])],
        );
        let gate_rep = classify_page_health(&gate, Some(403));
        assert_eq!(gate_rep.status, PageHealthStatus::ChallengeGate);
        assert!(gate_rep.handoff_recommended);

        let empty = snap("https://app.example/spa", "App", vec![node(2, "div", "generic", "", vec![])]);
        assert_eq!(classify_page_health(&empty, Some(200)).status, PageHealthStatus::EmptyShell);

        let rate = snap("https://app.example/api", "Too Many Requests", vec![]);
        assert_eq!(classify_page_health(&rate, Some(429)).status, PageHealthStatus::RateLimited);
    }
}
