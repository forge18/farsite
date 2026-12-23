//! Phaser framework adapter (`--framework phaser --ui dom|custom --language ts|js`)
//! backed by [`crate::WebCdpEngineAdapter`].

use crate::web_cdp::{WebCdpEngineAdapter, WebEngineProfile};
use farsite_game_frameworks::HostInspector;
use farsite_game_proto::{FrameworkSpec, GameEngineKind};
use std::sync::Arc;

const PHASER_SNAPSHOT_JS: &str = r#"(() => {
  const games = (globalThis.Phaser && Array.isArray(globalThis.Phaser.GAMES)) ? globalThis.Phaser.GAMES : [];
  const game = games.find(g => g && g.scene) || globalThis.__PHASER_GAME__ || null;
  const entities = [];
  let sceneName = document.title || 'Phaser';
  let camOut = null;
  let version = (globalThis.Phaser && globalThis.Phaser.VERSION) || null;
  let renderer = null;
  let fps = null;
  let paused = false;
  let vp = [window.innerWidth || 1280, window.innerHeight || 720];
  if (game) {
    renderer = game.renderer && game.renderer.type === 2 ? 'WebGL' : 'Canvas';
    fps = game.loop && typeof game.loop.actualFps === 'number' ? game.loop.actualFps : null;
    paused = !!(game.loop && game.loop.running === false);
    if (game.canvas) vp = [game.canvas.width || vp[0], game.canvas.height || vp[1]];
    const active = game.scene && game.scene.getScenes ? game.scene.getScenes(true) : [];
    const sc = active[0] || (game.scene && game.scene.scenes && game.scene.scenes[0]) || null;
    if (sc) {
      sceneName = (sc.scene && sc.scene.key) || sceneName;
      const cam = sc.cameras && sc.cameras.main;
      if (cam) {
        camOut = { name: cam.name || 'main', x: cam.scrollX || 0, y: cam.scrollY || 0, zoom: cam.zoom || 1, w: cam.width || vp[0], h: cam.height || vp[1] };
      }
      const list = (sc.children && sc.children.list) || [];
      list.slice(0, 512).forEach((obj, idx) => {
        if (!obj) return;
        const props = {};
        if (obj.body && obj.body.velocity) props.velocity = [obj.body.velocity.x || 0, obj.body.velocity.y || 0];
        if (obj.texture && obj.texture.key) props.texture = String(obj.texture.key);
        if (typeof obj.text === 'string') props.text = obj.text;
        if (typeof obj.alpha === 'number') props.alpha = obj.alpha;
        if (typeof obj.depth === 'number') props.depth = obj.depth;
        const b = typeof obj.getBounds === 'function' ? obj.getBounds() : null;
        entities.push({
          id: idx + 1,
          name: obj.name || (obj.texture && obj.texture.key) || `${obj.type || 'Object'}_${idx + 1}`,
          kind: String(obj.type || 'GameObject'),
          x: Number(obj.x || 0), y: Number(obj.y || 0),
          sx: Number(obj.scaleX ?? 1), sy: Number(obj.scaleY ?? 1),
          active: obj.active !== false, visible: obj.visible !== false,
          rect: b ? [b.x || 0, b.y || 0, b.width || 0, b.height || 0] : null,
          props,
        });
      });
    }
  }
  const dom_ui = [];
  document.querySelectorAll('button,a,input,select,textarea,[role="button"]').forEach((el, idx) => {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    dom_ui.push({
      id: 10000 + idx + 1,
      role: (el.getAttribute('role') || el.tagName || 'element').toLowerCase(),
      name: (el.getAttribute('aria-label') || el.textContent || el.name || '').trim().slice(0, 120),
      value: typeof el.value === 'string' && el.value.length > 0 ? el.value.slice(0, 200) : null,
      rect: [r.x, r.y, r.width, r.height],
      disabled: !!el.disabled,
    });
  });
  const audio = game && game.sound ? {
    muted: !!game.sound.mute,
    active_sources: Array.isArray(game.sound.sounds) ? game.sound.sounds.filter(s => s && s.isPlaying).map(s => String(s.key || 'sound')) : []
  } : null;
  return { scene: sceneName, version, renderer, fps, paused, viewport: vp, camera: camOut, entities, dom_ui, audio };
})()"#;

fn phaser_set_prop_js(entity_id: u64, key: &str, val_json: &str) -> String {
    let Some(idx) = entity_id.checked_sub(1) else {
        return "false".into();
    };
    let key_json = serde_json::to_string(key).unwrap_or_default();
    format!(
        "(() => {{ const g = (globalThis.Phaser && globalThis.Phaser.GAMES && globalThis.Phaser.GAMES[0]) || globalThis.__PHASER_GAME__; const s = g && g.scene && g.scene.getScenes(true)[0]; const o = s && s.children && s.children.list[{idx}]; if (!o) return false; o[{key_json}] = {val_json}; return true; }})()"
    )
}

fn phaser_step_js(frames: u32) -> String {
    format!(
        "(() => {{ const g = globalThis.Phaser?.GAMES?.[0] || globalThis.__PHASER_GAME__; for (let i = 0; i < {frames}; i++) {{ g?.step?.(performance.now() + i * 16.6667, 16.6667); }} return true; }})()"
    )
}

fn phaser_scene_load_js(scene: &str) -> String {
    let key_json = serde_json::to_string(scene).unwrap_or_default();
    format!(
        "(() => {{ const g = (globalThis.Phaser?.GAMES || []).find(x => x && x.scene) || globalThis.__PHASER_GAME__; if (!g?.scene?.start) return false; if (typeof g.scene.getScene === 'function' && !g.scene.getScene({key_json})) return false; g.scene.start({key_json}); return true; }})()"
    )
}

fn phaser_audio_mute_js(muted: bool) -> String {
    format!(
        "(() => {{ const g = (globalThis.Phaser?.GAMES || []).find(x => x && x.sound) || globalThis.__PHASER_GAME__; if (!g?.sound) return false; g.sound.mute = {muted}; return true; }})()"
    )
}

pub const PHASER_PROFILE: WebEngineProfile = WebEngineProfile {
    engine: GameEngineKind::External,
    id_slug: "phaser",
    display_name: "Phaser",
    snapshot_js: PHASER_SNAPSHOT_JS,
    allowed_props: &[
        "x", "y", "alpha", "visible", "scaleX", "scaleY", "angle", "depth", "active", "text",
    ],
    set_prop_fn: phaser_set_prop_js,
    clock_pause_js: "(() => { const g = globalThis.Phaser?.GAMES?.[0] || globalThis.__PHASER_GAME__; g?.loop?.sleep?.(); return true; })()",
    clock_resume_js: "(() => { const g = globalThis.Phaser?.GAMES?.[0] || globalThis.__PHASER_GAME__; g?.loop?.wake?.(); return true; })()",
    clock_scale_fn: None,
    clock_step_fn: Some(phaser_step_js),
    ui_action_fn: None,
    scene_load_fn: Some(phaser_scene_load_js),
    audio_mute_fn: Some(phaser_audio_mute_js),
    headed_env_vars: &["FARSITE_PHASER_HEADED", "FARSITE_HEADED"],
    sdk_hint: "`farsite-game sdk install --language typescript`",
};

/// Framework adapter factory for Phaser (`--framework phaser --ui dom|custom --language ts|js`).
pub struct PhaserAdapter;

impl PhaserAdapter {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(spec: FrameworkSpec) -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::for_framework(PHASER_PROFILE, spec)
    }

    pub fn with_host(spec: FrameworkSpec, host: Arc<dyn HostInspector>) -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::for_framework_with_host(PHASER_PROFILE, spec, host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::parse_web_snapshot;
    use farsite_game_adapter::{AdapterDispatch, EngineAdapter};
    use farsite_game_frameworks::{RuntimeProcessInfo, WindowInfo};
    use farsite_game_proto::{
        CapabilitySource, GameFrameworkKind, GameLanguageKind, GameUiKind, UiActionOp,
    };
    use farsite_game_runtime::{build_dom_action_js, parse_devtools_ws_line};
    use serde_json::json;

    #[test]
    fn parses_phaser_snapshot_entities_camera_and_dom_ui() {
        let raw = json!({
            "scene": "PlayScene", "version": "3.87.0", "renderer": "WebGL",
            "fps": 60.0, "paused": false, "viewport": [800, 600],
            "camera": { "name": "main", "x": 10.0, "y": 20.0, "zoom": 1.0, "w": 800, "h": 600 },
            "entities": [{
                "id": 1, "name": "hero", "kind": "Sprite", "x": 120.0, "y": 240.0,
                "sx": 1.0, "sy": 1.0, "active": true, "visible": true,
                "rect": [104.0, 224.0, 32.0, 32.0],
                "props": { "velocity": [50.0, 0.0], "texture": "knight" }
            }],
            "dom_ui": [{
                "id": 10001, "role": "button", "name": "Start", "value": null,
                "rect": [20.0, 20.0, 100.0, 36.0], "disabled": false
            }]
        });
        let snap = parse_web_snapshot("Phaser", &raw, 1, 1.0);
        assert_eq!((snap.scene.as_str(), snap.version.as_deref(), snap.renderer.as_deref()), ("PlayScene", Some("3.87.0"), Some("WebGL")));
        assert_eq!(snap.viewport, Some((800, 600)));
        assert_eq!((snap.entities.len(), snap.entities[0].name.as_str(), snap.entities[0].transform.position.x), (1, "hero", 120.0));
        assert_eq!(snap.entities[0].properties["velocity"], json!([50.0, 0.0]));
        assert_eq!((snap.ui.len(), snap.ui[0].name.as_deref()), (1, Some("Start")));
    }

    #[test]
    fn parses_devtools_ws_stderr_line_and_escapes_dom_set_value_js() {
        assert_eq!(
            parse_devtools_ws_line("DevTools listening on ws://127.0.0.1:9222/devtools/browser/abc\r\n").as_deref(),
            Some("ws://127.0.0.1:9222/devtools/browser/abc")
        );
        assert!(parse_devtools_ws_line("unrelated chromium stderr").is_none());
        assert!(build_dom_action_js(0, &UiActionOp::Click).contains("el.click()"));
        assert!(build_dom_action_js(1, &UiActionOp::Focus).contains("el.focus()"));
        let js = build_dom_action_js(2, &UiActionOp::SetValue { value: "a\";alert(1)//".into() });
        assert!(js.contains(r#"el.value = "a\";alert(1)//";"#));
    }

    #[tokio::test]
    async fn non_cdp_pid_attach_falls_back_to_os_framework_adapter() {
        struct FakeHost;
        impl HostInspector for FakeHost {
            fn list_windows(&self) -> Vec<WindowInfo> { Vec::new() }
            fn find_descendant_window(&self, _r: u32) -> Option<WindowInfo> { None }
            fn is_descendant_pid(&self, _r: u32, _c: u32) -> bool { false }
            fn is_process_alive(&self, pid: u32) -> bool { pid == 7777 }
            fn launch_env(&self, _l: GameLanguageKind) -> &'static [(&'static str, &'static str)] { &[] }
            fn inspect_runtime(&self, _p: u32, _l: GameLanguageKind) -> Option<RuntimeProcessInfo> { None }
            fn discover_runtimes(&self, _l: GameLanguageKind) -> Vec<RuntimeProcessInfo> { Vec::new() }
        }

        let spec = FrameworkSpec { framework: GameFrameworkKind::Phaser, ui: GameUiKind::Custom, language: GameLanguageKind::Ts };
        let mut adapter = PhaserAdapter::with_host(spec, Arc::new(FakeHost));
        let info = adapter.attach("pid:7777").await.unwrap();
        assert_eq!((info.pid, adapter.capabilities().renderer), (Some(7777), CapabilitySource::CoreDefault));
        assert!(matches!(adapter.ui_tree().await.unwrap(), AdapterDispatch::UseCoreDefault));
    }
}
