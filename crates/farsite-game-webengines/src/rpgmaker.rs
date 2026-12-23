//! RPG Maker MV/MZ engine adapter (`--engine rpgmaker`) via shared loopback CDP + OS fallback.

use crate::web_cdp::{WebCdpEngineAdapter, WebEngineProfile};
use farsite_game_frameworks::HostInspector;
use farsite_game_proto::{GameEngineKind, UiActionOp};
use std::sync::Arc;

const RPGMAKER_SNAPSHOT_JS: &str = r#"(() => {
  const sm = globalThis.SceneManager;
  const sc = sm && sm._scene;
  const sceneName = (sc && sc.constructor && sc.constructor.name) || document.title || 'RPGMaker';
  const entities = [];
  if (globalThis.$gamePlayer) {
    const p = globalThis.$gamePlayer;
    entities.push({
      id: 1, name: 'Player', kind: 'Game_Player', x: Number(p._realX ?? p.x ?? 0), y: Number(p._realY ?? p.y ?? 0),
      active: true, visible: true,
      props: { tile_x: p.x ?? 0, tile_y: p.y ?? 0, direction: p._direction ?? 2, map_id: globalThis.$gameMap?._mapId ?? 0 }
    });
  }
  const mapEvents = (globalThis.$gameMap && typeof globalThis.$gameMap.events === 'function') ? globalThis.$gameMap.events() : [];
  mapEvents.slice(0, 256).forEach((ev, idx) => {
    if (!ev) return;
    entities.push({
      id: 100 + (ev._eventId || idx + 1), name: (ev.event && ev.event()?.name) || `Event_${idx + 1}`,
      kind: 'Game_Event', x: Number(ev._realX ?? ev.x ?? 0), y: Number(ev._realY ?? ev.y ?? 0),
      active: !ev._erased, visible: !ev._transparent,
      props: { event_id: ev._eventId ?? idx + 1, direction: ev._direction ?? 2 }
    });
  });
  const extras = {};
  if (globalThis.$gameParty && typeof globalThis.$gameParty.gold === 'function') extras.gold = globalThis.$gameParty.gold();
  if (globalThis.$gameMap && globalThis.$gameMap._mapId) extras.map_id = globalThis.$gameMap._mapId;
  const dom_ui = [];
  document.querySelectorAll('button,a,input,select,textarea,[role="button"]').forEach((el, idx) => {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    dom_ui.push({ id: 10001 + idx, role: (el.getAttribute('role') || el.tagName).toLowerCase(), name: (el.textContent || '').trim().slice(0, 120), rect: [r.x, r.y, r.width, r.height] });
  });
  const winChildren = sc && sc._windowLayer && Array.isArray(sc._windowLayer.children) ? sc._windowLayer.children : [];
  winChildren.slice(0, 32).forEach((win, wi) => {
    if (!win || !win.visible || (typeof win.openness === 'number' && win.openness < 255)) return;
    const pad = Number(win.padding ?? 12);
    if (Array.isArray(win._list) && win._list.length > 0) {
      const selIdx = typeof win.index === 'function' ? win.index() : -1;
      win._list.slice(0, 64).forEach((item, ii) => {
        if (!item) return;
        const ir = (typeof win.itemLineRect === 'function' ? win.itemLineRect(ii) : (typeof win.itemRect === 'function' ? win.itemRect(ii) : null)) || { x: 0, y: ii * 36, width: Math.max(1, (win.width || 240) - pad * 2), height: 36 };
        dom_ui.push({
          id: 20001 + wi * 100 + ii,
          role: 'menuitem',
          name: String(item.name || item.symbol || '').slice(0, 120),
          value: item.symbol ? String(item.symbol) : null,
          rect: [Number(win.x || 0) + pad + Number(ir.x || 0), Number(win.y || 0) + pad + Number(ir.y || 0), Math.max(1, Number(ir.width || 120)), Math.max(1, Number(ir.height || 36))],
          disabled: item.enabled === false,
          focused: !!(win.active && selIdx === ii)
        });
      });
    } else if (typeof win._text === 'string' && win._text.trim().length > 0) {
      dom_ui.push({
        id: 20001 + wi * 100,
        role: 'label',
        name: win._text.trim().slice(0, 120),
        rect: [Number(win.x || 0), Number(win.y || 0), Math.max(1, Number(win.width || 120)), Math.max(1, Number(win.height || 48))],
        disabled: false,
        focused: !!win.active
      });
    }
  });
  const audio = (globalThis.AudioManager || globalThis.WebAudio) ? {
    muted: (globalThis.WebAudio && globalThis.WebAudio._masterVolume === 0) || (globalThis.AudioManager && globalThis.AudioManager.bgmVolume === 0 && globalThis.AudioManager.seVolume === 0),
    active_sources: [globalThis.AudioManager?._currentBgm?.name, globalThis.AudioManager?._currentBgs?.name].filter(Boolean)
  } : null;
  return {
    scene: sceneName,
    version: globalThis.Utils?.RPGMAKER_VERSION || null,
    renderer: globalThis.Graphics?.isWebGL?.() ? 'WebGL' : 'Canvas',
    viewport: [globalThis.Graphics?.width || window.innerWidth || 816, globalThis.Graphics?.height || window.innerHeight || 624],
    paused: !!(sm && sm._stopped),
    entities, dom_ui, audio, extras
  };
})()"#;

fn rpgmaker_set_prop_js(entity_id: u64, key: &str, val_json: &str) -> String {
    if let Some(var_id) = key.strip_prefix("var:").and_then(|s| s.parse::<u32>().ok()) {
        return format!("(() => {{ if (!globalThis.$gameVariables) return false; globalThis.$gameVariables.setValue({var_id}, {val_json}); return true; }})()");
    }
    if let Some(sw_id) = key.strip_prefix("switch:").and_then(|s| s.parse::<u32>().ok()) {
        return format!("(() => {{ if (!globalThis.$gameSwitches) return false; globalThis.$gameSwitches.setValue({sw_id}, Boolean({val_json})); return true; }})()");
    }
    let key_json = serde_json::to_string(key).unwrap_or_default();
    format!(
        "(() => {{ if ({entity_id} === 1 && globalThis.$gamePlayer) {{ const p = globalThis.$gamePlayer; if ({key_json} === 'x') {{ p.locate(Number({val_json}), p.y); return true; }} if ({key_json} === 'y') {{ p.locate(p.x, Number({val_json})); return true; }} }} return false; }})()"
    )
}

fn rpgmaker_ui_action_js(ui_id: u64, op: &UiActionOp) -> Option<String> {
    let offset = ui_id.checked_sub(20_001)?;
    let win_idx = offset / 100;
    let item_idx = offset % 100;
    let action = match op {
        UiActionOp::Click => "w.select(itemIdx); if (typeof w.processOk === 'function') w.processOk(); return true;",
        UiActionOp::Focus => "w.select(itemIdx); return true;",
        _ => return Some("false".into()),
    };
    Some(format!(
        "(() => {{ const w = globalThis.SceneManager?._scene?._windowLayer?.children?.[{win_idx}]; const itemIdx = {item_idx}; if (!w || !w.visible || (typeof w.openness === 'number' && w.openness < 255) || !Array.isArray(w._list) || !w._list[itemIdx] || w._list[itemIdx].enabled === false) return false; {action} }})()"
    ))
}

fn rpgmaker_scene_load_js(scene: &str) -> String {
    if let Some(rest) = scene.strip_prefix("map:") {
        let mut parts = rest.split(':');
        let Some(map_id) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
            return "false".into();
        };
        let x = parts.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        let y = parts.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        return format!(
            "(() => {{ if (!globalThis.$gamePlayer?.reserveTransfer) return false; globalThis.$gamePlayer.reserveTransfer({map_id}, {x}, {y}, 2, 0); return true; }})()"
        );
    }
    if scene.starts_with("Scene_") && scene.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        let name_json = serde_json::to_string(scene).unwrap_or_default();
        return format!(
            "(() => {{ const ctor = globalThis[{name_json}]; if (typeof ctor !== 'function' || !globalThis.SceneManager?.goto) return false; globalThis.SceneManager.goto(ctor); return true; }})()"
        );
    }
    "false".into()
}

fn rpgmaker_audio_mute_js(muted: bool) -> String {
    let vol = if muted { 0 } else { 100 };
    let master = if muted { 0 } else { 1 };
    format!(
        "(() => {{ let ok = false; if (globalThis.WebAudio) {{ if (typeof globalThis.WebAudio.setMasterVolume === 'function') globalThis.WebAudio.setMasterVolume({master}); else globalThis.WebAudio._masterVolume = {master}; ok = true; }} if (globalThis.AudioManager) {{ globalThis.AudioManager.bgmVolume = {vol}; globalThis.AudioManager.bgsVolume = {vol}; globalThis.AudioManager.meVolume = {vol}; globalThis.AudioManager.seVolume = {vol}; ok = true; }} return ok; }})()"
    )
}

pub const RPGMAKER_PROFILE: WebEngineProfile = WebEngineProfile {
    engine: GameEngineKind::RpgMaker,
    id_slug: "rpgmaker",
    display_name: "RPG Maker",
    snapshot_js: RPGMAKER_SNAPSHOT_JS,
    allowed_props: &["x", "y"],
    set_prop_fn: rpgmaker_set_prop_js,
    clock_pause_js: "(() => { globalThis.SceneManager?.stop?.(); return true; })()",
    clock_resume_js: "(() => { globalThis.SceneManager?.resume?.(); return true; })()",
    clock_scale_fn: None,
    clock_step_fn: None,
    ui_action_fn: Some(rpgmaker_ui_action_js),
    scene_load_fn: Some(rpgmaker_scene_load_js),
    audio_mute_fn: Some(rpgmaker_audio_mute_js),
    headed_env_vars: &["FARSITE_HEADED"],
    sdk_hint: "`farsite-game sdk install --language typescript`",
};

/// Engine adapter for RPG Maker MV/MZ (CDP) and native VX Ace/XP (OS fallback).
pub struct RpgMakerAdapter;

impl RpgMakerAdapter {
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::new(RPGMAKER_PROFILE)
    }

    pub fn with_host(host: Arc<dyn HostInspector>) -> WebCdpEngineAdapter {
        WebCdpEngineAdapter::with_host(RPGMAKER_PROFILE, host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_safe_rpgmaker_variable_switch_and_player_prop_scripts() {
        assert!(rpgmaker_set_prop_js(1, "var:5", "42").contains("$gameVariables.setValue(5, 42)"));
        assert!(rpgmaker_set_prop_js(1, "switch:3", "true").contains("$gameSwitches.setValue(3, Boolean(true))"));
        assert!(rpgmaker_set_prop_js(1, "x", "12").contains("p.locate(Number(12), p.y)"));
        assert!(rpgmaker_ui_action_js(10_001, &UiActionOp::Click).is_none());
        let click = rpgmaker_ui_action_js(20_103, &UiActionOp::Click).unwrap();
        assert!(click.contains("children?.[1]") && click.contains("itemIdx = 2") && click.contains("w.processOk()"));
        assert!(rpgmaker_scene_load_js("Scene_Map").contains("SceneManager.goto(ctor)"));
        assert!(rpgmaker_scene_load_js("map:3:5:7").contains("reserveTransfer(3, 5, 7, 2, 0)"));
        assert_eq!(rpgmaker_scene_load_js("eval"), "false");
        assert!(rpgmaker_audio_mute_js(true).contains("bgmVolume = 0"));
    }
}
