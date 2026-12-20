//! Shared browser-side JS expression builders for emulation, vitals, memory metrics,
//! storage export, inline scripts, and CSS/JS coverage across real-browser adapters.

use farsite_proto::EmulateConfig;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Evaluate Core Web Vitals JSON string installed by `PRELOAD_SCRIPT`.
pub const VITALS_EVAL_JS: &str =
    "globalThis.__farsiteVitals ? globalThis.__farsiteVitals() : JSON.stringify({})";

/// Evaluate detached-DOM / live-node / JS-heap memory metrics JSON string installed by `PRELOAD_SCRIPT`.
pub const MEMORY_METRICS_EVAL_JS: &str =
    "globalThis.__farsiteMemoryMetrics ? globalThis.__farsiteMemoryMetrics() : JSON.stringify({})";

/// Evaluate console logs & JS errors recorded by `PRELOAD_SCRIPT`.
pub const DIAGNOSTICS_EVAL_JS: &str =
    "JSON.stringify(globalThis.__farsiteDiagnostics ? globalThis.__farsiteDiagnostics() : { console: [], js_errors: [] })";

/// Evaluate client-side intercepted route hit counts recorded by `PRELOAD_SCRIPT`.
pub const ROUTE_HITS_EVAL_JS: &str =
    "globalThis.__farsiteRouteHits ? globalThis.__farsiteRouteHits() : '{}'";

/// Read `localStorage` and `sessionStorage` into a JSON object.
pub const STORAGE_SNAPSHOT_JS: &str = r#"(() => {
    const out = { origin: location.origin || '', local: {}, session: {} };
    try { for (let i = 0; i < localStorage.length; i++) { const k = localStorage.key(i); out.local[k] = localStorage.getItem(k); } } catch (_) {}
    try { for (let i = 0; i < sessionStorage.length; i++) { const k = sessionStorage.key(i); out.session[k] = sessionStorage.getItem(k); } } catch (_) {}
    return JSON.stringify(out);
})()"#;

/// Extract all inline `<script>` source bodies in the current document as a JSON array.
pub const INLINE_SCRIPTS_JS: &str =
    "JSON.stringify(Array.from(document.querySelectorAll('script:not([src])')).map(s => s.textContent || ''))";

/// Build the DOM CSS/JS coverage audit snippet used by engines without CDP Profiler coverage.
pub fn build_coverage_stop_js(engine: &str) -> String {
    let eng_json = serde_json::to_string(engine).unwrap_or_else(|_| "\"browser\"".into());
    format!(
        r#"(() => {{
            let cssTotal = 0, cssUsed = 0;
            for (const sheet of Array.from(document.styleSheets || [])) {{
                try {{
                    for (const rule of Array.from(sheet.cssRules || [])) {{
                        if (rule.selectorText) {{
                            cssTotal++;
                            try {{ if (document.querySelector(rule.selectorText)) cssUsed++; }} catch (_) {{}}
                        }}
                    }}
                }} catch (_) {{}}
            }}
            const scripts = Array.from(document.scripts || []);
            const jsBytes = scripts.reduce((a, s) => a + (s.textContent || '').length, 0);
            return JSON.stringify({{
                engine: {eng_json},
                js_files: scripts.length,
                js_used_bytes: jsBytes,
                js_total_bytes: jsBytes,
                js_pct: scripts.length ? 100.0 : 0.0,
                css_rules_used: cssUsed,
                css_rules_total: cssTotal,
                css_pct: cssTotal ? Math.round((cssUsed / cssTotal) * 1000) / 10 : 0.0,
            }});
        }})()"#
    )
}

/// Build the shared JS emulation patch (touch, offline, `matchMedia`, permissions, CPU throttle)
/// for real-browser adapters (Firefox BiDi & WebKit WebDriver).
pub fn build_browser_emulation_js(cfg: &EmulateConfig) -> String {
    let mut parts = Vec::new();
    let touch = cfg.has_touch.unwrap_or(cfg.is_mobile.unwrap_or(false));
    if cfg.is_mobile.is_some() || cfg.has_touch.is_some() {
        let pts = if touch { 5 } else { 0 };
        parts.push(format!(
            "try {{ Object.defineProperty(Navigator.prototype, 'maxTouchPoints', {{ get: () => {pts}, configurable: true }}); }} catch(_) {{}}"
        ));
        if touch {
            parts.push("if (!('ontouchstart' in window)) window.ontouchstart = null;".to_string());
        }
    }
    if let Some(offline) = cfg.offline {
        let online = !offline;
        parts.push(format!(
            "try {{ Object.defineProperty(Navigator.prototype, 'onLine', {{ get: () => {online}, configurable: true }}); }} catch(_) {{}}"
        ));
    }
    let cs = cfg.color_scheme.as_deref().unwrap_or("");
    let rm = cfg.reduced_motion.unwrap_or(false);
    let contrast = cfg.prefers_contrast.as_deref().unwrap_or("");
    let fc = cfg.forced_colors.as_deref().unwrap_or("");
    let media = cfg.media.as_deref().unwrap_or("");
    if cfg.color_scheme.is_some()
        || cfg.reduced_motion.is_some()
        || cfg.prefers_contrast.is_some()
        || cfg.forced_colors.is_some()
        || cfg.media.is_some()
        || cfg.has_touch.is_some()
        || cfg.is_mobile.is_some()
    {
        let cs_json = serde_json::to_string(cs).unwrap_or_else(|_| "\"\"".into());
        let contrast_json = serde_json::to_string(contrast).unwrap_or_else(|_| "\"\"".into());
        let fc_json = serde_json::to_string(fc).unwrap_or_else(|_| "\"\"".into());
        let media_json = serde_json::to_string(media).unwrap_or_else(|_| "\"\"".into());
        let settings_json = format!(
            "{{\"colorScheme\":{cs_json},\"reducedMotion\":{rm},\"touch\":{touch},\"contrast\":{contrast_json},\"forcedColors\":{fc_json},\"media\":{media_json}}}"
        );
        let script = r#"(function() {
          const state = globalThis.__farsiteMediaQueryState || {
            nativeMatchMedia: window.matchMedia ? window.matchMedia.bind(window) : null,
            queries: new Set(),
          };
          globalThis.__farsiteMediaQueryState = state;
          state.settings = __FARSITE_MEDIA_SETTINGS__;
          state.matches = function(query) {
            const s = String(query || '').toLowerCase().trim();
            const settings = state.settings;
            let matched = state.nativeMatchMedia ? state.nativeMatchMedia(query).matches : false;
            if (settings.media && (s === 'print' || s === 'screen')) matched = s === settings.media.toLowerCase();
            else if (settings.colorScheme && s.includes('prefers-color-scheme')) matched = s.includes(settings.colorScheme.toLowerCase());
            else if (s.includes('prefers-reduced-motion')) matched = settings.reducedMotion ? s.includes('reduce') : s.includes('no-preference');
            else if (settings.contrast && s.includes('prefers-contrast')) matched = s.includes(settings.contrast.toLowerCase());
            else if (settings.forcedColors && s.includes('forced-colors')) matched = s.includes(settings.forcedColors.toLowerCase());
            else if (s.includes('pointer: coarse') || s.includes('hover: none')) matched = settings.touch;
            return matched;
          };
          state.refresh = function() {
            for (const ref of Array.from(state.queries)) {
              const query = ref.deref();
              if (!query) { state.queries.delete(ref); continue; }
              const matches = state.matches(query.media);
              if (matches === query.matches) continue;
              query.matches = matches;
              const event = { type: 'change', matches, media: query.media, target: query, currentTarget: query };
              for (const [listener, captures] of Array.from(query._listeners)) {
                for (const [capture, record] of Array.from(captures)) {
                  if (record.signal && record.signal.aborted) {
                    query.removeEventListener('change', listener, capture);
                    continue;
                  }
                  if (record.once) query.removeEventListener('change', listener, capture);
                  try {
                    if (typeof listener === 'function') listener.call(query, event);
                    else listener.handleEvent.call(listener, event);
                  } catch (_) {}
                }
              }
              try { if (typeof query.onchange === 'function') query.onchange.call(query, event); } catch (_) {}
            }
          };
          window.matchMedia = function(query) {
            const media = String(query || '');
            const mql = {
              media,
              matches: state.matches(media),
              onchange: null,
              _listeners: new Map(),
              addEventListener(type, listener, options) {
                if (String(type).toLowerCase() !== 'change' || !listener) return;
                const capture = typeof options === 'boolean' ? options : Boolean(options && options.capture);
                const once = Boolean(options && typeof options === 'object' && options.once);
                const signal = options && typeof options === 'object' ? options.signal : null;
                if (signal && signal.aborted) return;
                let captures = this._listeners.get(listener);
                if (!captures) { captures = new Map(); this._listeners.set(listener, captures); }
                if (captures.has(capture)) return;
                const record = { capture, once, signal, abort: null };
                captures.set(capture, record);
                if (signal) {
                  record.abort = () => this.removeEventListener('change', listener, capture);
                  signal.addEventListener('abort', record.abort, { once: true });
                }
              },
              removeEventListener(type, listener, options) {
                if (String(type).toLowerCase() !== 'change') return;
                const capture = typeof options === 'boolean' ? options : Boolean(options && options.capture);
                const captures = this._listeners.get(listener);
                const record = captures && captures.get(capture);
                if (!record) return;
                captures.delete(capture);
                if (!captures.size) this._listeners.delete(listener);
                if (record.signal && record.abort) record.signal.removeEventListener('abort', record.abort);
              },
              addListener(listener) { this.addEventListener('change', listener); },
              removeListener(listener) { this.removeEventListener('change', listener); },
            };
            state.queries.add(new WeakRef(mql));
            return mql;
          };
          state.refresh();
        })();"#;
        parts.push(script.replace("__FARSITE_MEDIA_SETTINGS__", &settings_json));
    }
    if cfg.clear_permissions || !cfg.grant_permissions.is_empty() {
        let perms = if cfg.clear_permissions {
            "[]".to_string()
        } else {
            serde_json::to_string(&cfg.grant_permissions).unwrap_or_else(|_| "[]".into())
        };
        parts.push(format!(
            "(function(){{ const g=new Set({perms}.map(p=>String(p).toLowerCase())); navigator.permissions={{ query(d){{ const n=String((d&&d.name)||'').toLowerCase(); return Promise.resolve({{ name:n, state:g.has(n)?'granted':'prompt' }}); }} }}; }})();"
        ));
    }
    if let Some(rate) = cfg.cpu_throttle {
        parts.push(format!("globalThis.__farsiteCpuThrottle = {};", rate.max(1.0)));
    }
    parts.join(" ")
}

/// Build the `__farsiteLocate(localId)` JSON expression for a frame-local element ID.
pub fn locate_node_js(local_id: u64) -> String {
    format!("JSON.stringify(globalThis.__farsiteLocate({local_id}))")
}

/// Prepare a live pointer target. The evaluating adapter must await the returned promise.
/// Offsets, when supplied, are relative to the element's bounding box in frame-local CSS pixels.
pub fn prepare_action_js(local_id: u64, force: bool, offset: Option<(f32, f32)>) -> String {
    let mut opts = serde_json::json!({ "force": force });
    if let Some((x, y)) = offset {
        opts["offsetX"] = serde_json::json!(x);
        opts["offsetY"] = serde_json::json!(y);
    }
    format!(
        "globalThis.__farsitePrepareAction({local_id}, {opts}).then(result => JSON.stringify(result))"
    )
}

/// Build the `__farsiteSetValue(localId, text, clear)` expression.
pub fn set_value_js(local_id: u64, text: &str, clear: bool) -> String {
    let enc = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!("globalThis.__farsiteSetValue({local_id}, {enc}, {clear})")
}

/// Build the `__farsiteSetChecked(localId, checked)` expression.
pub fn set_checked_js(local_id: u64, checked: bool) -> String {
    format!("globalThis.__farsiteSetChecked({local_id}, {checked})")
}

/// Build the `__farsiteSelectOption(localId, value)` expression.
pub fn select_option_js(local_id: u64, value: &str) -> String {
    let enc = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    format!("globalThis.__farsiteSelectOption({local_id}, {enc})")
}

/// Select by value or label, returning a JSON result with success or an error.
pub fn select_options_js(local_id: u64, values: &[String]) -> String {
    let enc = serde_json::json!(values);
    format!("JSON.stringify(globalThis.__farsiteSelectOptions({local_id}, {enc}))")
}

/// Check or uncheck a live control and return its verified state as JSON.
pub fn check_toggle_js(local_id: u64, checked: bool) -> String {
    format!("JSON.stringify(globalThis.__farsiteCheckToggle({local_id}, {checked}))")
}

/// Set a typed input and return its normalized value as JSON.
pub fn set_typed_value_js(local_id: u64, value: &str) -> String {
    let enc = serde_json::json!(value);
    format!("JSON.stringify(globalThis.__farsiteSetTypedValue({local_id}, {enc}))")
}

/// Dispatch HTML5 drag-and-drop events between two frame-local elements.
pub fn html5_drag_js(src_local_id: u64, dst_local_id: u64) -> String {
    format!("JSON.stringify(globalThis.__farsiteHtml5Drag({src_local_id}, {dst_local_id}))")
}

/// Arm the fallback chooser interceptor. The adapter uploads these paths to the captured input.
pub fn arm_file_chooser_js(paths: &[String]) -> String {
    let enc = serde_json::json!(paths);
    format!("globalThis.__farsiteFileChooserTarget = null; globalThis.__farsiteArmedFiles = {enc};")
}

/// Build the `__farsiteInspectNode(localId, styles, html)` JSON expression.
pub fn inspect_node_js(local_id: u64, styles: bool, html: bool) -> String {
    format!("JSON.stringify(globalThis.__farsiteInspectNode({local_id}, {styles}, {html}))")
}

/// Map a human key name (e.g. `"Enter"`, `"ArrowDown"`, `"Control"`) to its W3C WebDriver / BiDi
/// Unicode PUA key value string.
pub fn w3c_key_value(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "enter" => "\u{E007}".into(),
        "tab" => "\u{E004}".into(),
        "escape" | "esc" => "\u{E00C}".into(),
        "backspace" => "\u{E003}".into(),
        "delete" => "\u{E017}".into(),
        "space" | " " => " ".into(),
        "arrowleft" => "\u{E012}".into(),
        "arrowup" => "\u{E013}".into(),
        "arrowright" => "\u{E014}".into(),
        "arrowdown" => "\u{E015}".into(),
        "home" => "\u{E011}".into(),
        "end" => "\u{E010}".into(),
        "pageup" => "\u{E00E}".into(),
        "pagedown" => "\u{E00F}".into(),
        "shift" => "\u{E008}".into(),
        "control" | "ctrl" => "\u{E009}".into(),
        "alt" => "\u{E00A}".into(),
        "meta" | "command" => "\u{E03D}".into(),
        _ => key.to_string(),
    }
}

/// Parse a CSS length margin specification (`in`, `cm`, `mm`, `px`, `pt`, or bare unitless value)
/// into inches.
pub fn parse_margin_inches(spec: &str) -> f64 {
    let s = spec.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("in") {
        v.trim().parse::<f64>().unwrap_or(0.4)
    } else if let Some(v) = s.strip_suffix("cm") {
        v.trim().parse::<f64>().unwrap_or(1.0) / 2.54
    } else if let Some(v) = s.strip_suffix("mm") {
        v.trim().parse::<f64>().unwrap_or(10.0) / 25.4
    } else if let Some(v) = s.strip_suffix("px") {
        v.trim().parse::<f64>().unwrap_or(38.0) / 96.0
    } else if let Some(v) = s.strip_suffix("pt") {
        v.trim().parse::<f64>().unwrap_or(28.0) / 72.0
    } else {
        s.parse::<f64>().unwrap_or(0.4)
    }
}

/// Parse a CSS length margin specification into centimeters (for W3C WebDriver BiDi `browsingContext.print`).
pub fn parse_margin_cm(spec: &str) -> f64 {
    let s = spec.trim().to_ascii_lowercase();
    if s.ends_with("cm")
        || s.ends_with("mm")
        || s.ends_with("in")
        || s.ends_with("px")
        || s.ends_with("pt")
    {
        parse_margin_inches(&s) * 2.54
    } else {
        s.parse::<f64>().unwrap_or(1.0)
    }
}

/// Parse a CSS length margin specification into PDF points (`1in = 72pt`).
pub fn parse_margin_pt(spec: &str) -> f32 {
    let s = spec.trim().to_ascii_lowercase();
    if s.ends_with("cm")
        || s.ends_with("mm")
        || s.ends_with("in")
        || s.ends_with("px")
        || s.ends_with("pt")
    {
        (parse_margin_inches(&s) * 72.0) as f32
    } else {
        s.parse::<f32>().unwrap_or(0.0)
    }
}

/// Saturating atomic decrement used by browser network in-flight request counters.
pub fn sat_dec_atomic(counter: &AtomicUsize) {
    let mut cur = counter.load(Ordering::SeqCst);
    while cur > 0 {
        match counter.compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

/// Extract `scheme://host[:port]` origin from a URL string (lowercased) for same-origin checks.
pub fn url_origin(url: &str) -> String {
    let Some(idx) = url.find("://") else {
        return String::new();
    };
    let rest = &url[idx + 3..];
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    format!("{}://{}", url[..idx].to_ascii_lowercase(), rest[..host_end].to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_action_preserves_zero_offsets_and_force() {
        let js = prepare_action_js(7, true, Some((0., 12.)));
        assert!(js.starts_with("globalThis.__farsitePrepareAction(7, "));
        assert!(js.ends_with(".then(result => JSON.stringify(result))"));
        let opts = js
            .split_once(", ")
            .unwrap()
            .1
            .split_once(").then")
            .unwrap()
            .0;
        let opts: serde_json::Value = serde_json::from_str(opts).unwrap();
        assert_eq!(
            opts,
            serde_json::json!({"force": true, "offsetX": 0., "offsetY": 12.})
        );
        assert!(!prepare_action_js(7, false, None).contains("offsetX"));
    }

    #[test]
    fn rich_input_builders_encode_arguments_as_json() {
        assert_eq!(
            select_options_js(3, &["a\"b".into(), "c\nd".into()]),
            r#"JSON.stringify(globalThis.__farsiteSelectOptions(3, ["a\"b","c\nd"]))"#
        );
        assert_eq!(
            check_toggle_js(4, false),
            "JSON.stringify(globalThis.__farsiteCheckToggle(4, false))"
        );
        assert_eq!(
            set_typed_value_js(5, "2026-12-19"),
            r#"JSON.stringify(globalThis.__farsiteSetTypedValue(5, "2026-12-19"))"#
        );
        assert_eq!(
            html5_drag_js(5, 6),
            "JSON.stringify(globalThis.__farsiteHtml5Drag(5, 6))"
        );
        assert!(
            arm_file_chooser_js(&[r"C:\files\a.txt".into()]).ends_with(r#"["C:\\files\\a.txt"];"#)
        );
    }
}
