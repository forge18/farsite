//! GDevelop 5 (`gdjs`) engine adapter (`--engine gdevelop`) via shared loopback CDP + OS fallback.

use crate::web_cdp::{WebCdpEngineAdapter, WebEngineProfile};
use farsite_game_frameworks::HostInspector;
use farsite_game_proto::GameEngineKind;
use std::sync::Arc;

const GDEVELOP_SNAPSHOT_JS: &str = r#"(() => {
  const game = globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame || null;
  const sc = game?._sceneStack?.getCurrentScene?.() || null;
  const sceneName = sc?.getName?.() || document.title || 'GDevelop';
  const entities = [];
  if (sc && sc._instances && sc._instances.items) {
    let idx = 1;
    for (const [objName, list] of Object.entries(sc._instances.items)) {
      if (!Array.isArray(list)) continue;
      for (const obj of list.slice(0, 128)) {
        entities.push({
          id: obj.id ?? idx++,
          name: objName,
          kind: obj.getType?.() || 'RuntimeObject',
          x: Number(obj.getX?.() ?? 0), y: Number(obj.getY?.() ?? 0),
          active: true, visible: !obj.isHidden?.(),
          props: { angle: Number(obj.getAngle?.() ?? 0), layer: String(obj.getLayer?.() || ''), z_order: Number(obj.getZOrder?.() ?? 0) }
        });
        if (entities.length >= 512) break;
      }
      if (entities.length >= 512) break;
    }
  }
  const dom_ui = [];
  document.querySelectorAll('button,a,input,select,textarea,[role="button"]').forEach((el, idx) => {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    dom_ui.push({ id: 10001 + idx, role: (el.getAttribute('role') || el.tagName).toLowerCase(), name: (el.textContent || '').trim().slice(0, 120), rect: [r.x, r.y, r.width, r.height] });
  });
  const sm = game?.getSoundManager?.() || null;
  const audio = sm ? {
    muted: Number(sm.getGlobalVolume?.() ?? sm._globalVolume ?? 100) <= 0,
    active_sources: Array.isArray(sm._musics) ? sm._musics.filter(m => m && m.playing?.()).map((_, i) => `music_${i}`) : []
  } : null;
  return {
    scene: sceneName,
    renderer: 'PixiJS',
    viewport: [game?.getGameResolutionWidth?.() || window.innerWidth || 1280, game?.getGameResolutionHeight?.() || window.innerHeight || 720],
    time_scale: Number(sc?.getTimeManager?.()?.getTimeScale?.() ?? 1.0),
    paused: sc?.getTimeManager?.()?.getTimeScale?.() === 0,
    entities, dom_ui, audio
  };
})()"#;

fn gdevelop_set_prop_js(entity_id: u64, key: &str, val_json: &str) -> String {
    let method = match key {
        "x" => "setX",
        "y" => "setY",
        "angle" => "setAngle",
        "hidden" => "hide",
        "zOrder" => "setZOrder",
        _ => "setX",
    };
    format!(
        "(() => {{ const sc = (globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame)?._sceneStack?.getCurrentScene?.(); if (!sc?._instances?.items) return false; for (const list of Object.values(sc._instances.items)) {{ if (!Array.isArray(list)) continue; const o = list.find(i => i.id === {entity_id}); if (o && typeof o.{method} === 'function') {{ o.{method}({val_json}); return true; }} }} return false; }})()"
    )
}

fn gdevelop_scale_js(scale: f32) -> String {
    format!(
        "(() => {{ const sc = (globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame)?._sceneStack?.getCurrentScene?.(); sc?.getTimeManager?.()?.setTimeScale?.({scale}); return true; }})()"
    )
}

fn gdevelop_scene_load_js(scene: &str) -> String {
    let scene_json = serde_json::to_string(scene).unwrap_or_default();
    format!(
        "(() => {{ const g = globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame; if (!g?._sceneStack?.replace) return false; if (typeof g.getSceneData === 'function' && !g.getSceneData({scene_json})) return false; g._sceneStack.replace({scene_json}, true); return true; }})()"
    )
}

fn gdevelop_audio_mute_js(muted: bool) -> String {
    let vol = if muted { 0 } else { 100 };
    format!(
        "(() => {{ const sm = (globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame)?.getSoundManager?.(); if (!sm || typeof sm.setGlobalVolume !== 'function') return false; sm.setGlobalVolume({vol}); return true; }})()"
    )
}

pub const GDEVELOP_PROFILE: WebEngineProfile = WebEngineProfile {
    engine: GameEngineKind::GDevelop,
    id_slug: "gdevelop",
    display_name: "GDevelop",
    snapshot_js: GDEVELOP_SNAPSHOT_JS,
    allowed_props: &["x", "y", "angle", "hidden", "zOrder"],
    set_prop_fn: gdevelop_set_prop_js,
    clock_pause_js: "(() => { const sc = (globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame)?._sceneStack?.getCurrentScene?.(); sc?.getTimeManager?.()?.setTimeScale?.(0); return true; })()",
    clock_resume_js: "(() => { const sc = (globalThis.gdjs?.runtimeGame || globalThis.__gdjsRuntimeGame)?._sceneStack?.getCurrentScene?.(); sc?.getTimeManager?.()?.setTimeScale?.(1); return true; })()",
    clock_scale_fn: Some(gdevelop_scale_js),
    clock_step_fn: None,
    ui_action_fn: None,
    scene_load_fn: Some(gdevelop_scene_load_js),
    audio_mute_fn: Some(gdevelop_audio_mute_js),
    headed_env_vars: &["FARSITE_HEADED"],
    sdk_hint: "`farsite-game sdk install --language typescript`",
};

/// Engine adapter for GDevelop 5 (CDP) with OS fallback.
pub struct GDevelopAdapter;

impl GDevelopAdapter {
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::new(GDEVELOP_PROFILE)
    }

    pub fn with_host(host: Arc<dyn HostInspector>) -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::with_host(GDEVELOP_PROFILE, host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_safe_gdevelop_set_prop_and_timescale_scripts() {
        assert!(gdevelop_set_prop_js(9, "x", "180").contains("o.setX(180)"));
        assert!(gdevelop_set_prop_js(9, "hidden", "true").contains("o.hide(true)"));
        assert!(gdevelop_scale_js(0.25).contains("setTimeScale?.(0.25)"));
        assert!(gdevelop_scene_load_js("Level2").contains("_sceneStack.replace(\"Level2\", true)"));
        assert!(gdevelop_audio_mute_js(true).contains("setGlobalVolume(0)"));
    }
}
