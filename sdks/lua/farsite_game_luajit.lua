-- farsite_game_luajit.lua — Standalone LuaJIT 2.1 FFI binding for `farsite-game`.
--
-- Build the exported shared library from `sdks/c/farsite_game_sdk.h` via:
--   cc -shared -fPIC -DFARSITE_GAME_DEV -DFARSITE_GAME_SDK_EXPORT_ABI -x c sdks/c/farsite_game_sdk.h -o libfarsite_game_sdk.so

local ffi = require("ffi")

ffi.cdef[[
typedef struct FgRect { float x, y, width, height; } FgRect;
typedef void (*FgUiActionCb)(uint64_t ui_id, const char* op, const char* value, void* user_data);
typedef void (*FgSetPropCb)(uint64_t entity_id, const char* key, const char* value_json, void* user_data);
typedef void (*FgInvokeCb)(const char* target, const char* method, const char* args_json, char* out_json, size_t out_cap, void* user_data);
typedef void (*FgRaycastCb)(float x, float y, char* out_hits_json, size_t out_cap, void* user_data);
typedef bool (*FgCaptureFrameCb)(char* out_payload_json, size_t out_cap, void* user_data);
typedef void (*FgSendInputCb)(const char* event_json, void* user_data);
typedef bool (*FgAudioCaptureCb)(uint64_t duration_ms, char* out_json, size_t out_cap, void* user_data);
typedef void (*FgAudioMuteCb)(bool muted, void* user_data);
typedef void (*FgSetDebugDrawCb)(const char* mode, void* user_data);
typedef bool (*FgCaptureBuffersCb)(const char* kinds_json, char* out_json, size_t out_cap, void* user_data);
bool fg_init(uint16_t port, const char* title);
void fg_shutdown(void);
void fg_set_scene(const char* name);
void fg_begin_frame(uint64_t tick, double sim_time_secs);
void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json);
void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled);
void fg_log(const char* level, const char* message);
void fg_set_perf(float fps, float frame_time_ms);
void fg_set_camera(const char* camera_json);
void fg_set_audio(const char* audio_json);
void fg_set_metadata(const char* language, const char* framework, const char* ui);
void fg_set_hint(const char* capability, const char* hint);
void fg_on_audio_mute(FgAudioMuteCb cb, void* user_data);
void fg_set_callbacks(FgUiActionCb ui_cb, FgSetPropCb prop_cb, void* user_data);
void fg_set_ext_callbacks(FgInvokeCb invoke_cb, FgRaycastCb raycast_cb, FgCaptureFrameCb capture_cb, void* user_data);
void fg_set_input_callback(FgSendInputCb input_cb, void* user_data);
void fg_set_media_callbacks(FgAudioCaptureCb audio_cb, FgSetDebugDrawCb debug_draw_cb, FgCaptureBuffersCb buffers_cb, void* user_data);
void fg_poll(void);
bool fg_is_paused(void);
bool fg_consume_step(void);
float fg_time_scale(void);
double fg_effective_dt(double raw_dt);
]]

local M = {}

local function wrap_cb(ctype, fn)
  if fn == nil then return nil, false end
  if type(fn) == "function" then
    return ffi.cast(ctype, fn), true
  end
  return fn, false
end

local function free_cb_slot(slot)
  if slot and slot.owned and slot.cb ~= nil then
    slot.cb:free()
  end
end

function M.bind(lib_path)
  local C = lib_path and ffi.load(lib_path) or ffi.C
  -- Anchor FFI callback cdata so LuaJIT's GC cannot collect active trampolines.
  local anchored = {
    ui = nil,
    prop = nil,
    invoke = nil,
    raycast = nil,
    capture = nil,
    input = nil,
    audio_capture = nil,
    debug_draw = nil,
    capture_buffers = nil,
  }

  local function clear_all_callbacks()
    C.fg_set_callbacks(nil, nil, nil)
    C.fg_set_ext_callbacks(nil, nil, nil, nil)
    C.fg_set_input_callback(nil, nil)
    C.fg_set_media_callbacks(nil, nil, nil, nil)
    free_cb_slot(anchored.ui); anchored.ui = nil
    free_cb_slot(anchored.prop); anchored.prop = nil
    free_cb_slot(anchored.invoke); anchored.invoke = nil
    free_cb_slot(anchored.raycast); anchored.raycast = nil
    free_cb_slot(anchored.capture); anchored.capture = nil
    free_cb_slot(anchored.input); anchored.input = nil
  end

  local handle = {
    _anchored = anchored,
    init = function(port, title) return C.fg_init(port or 9911, title or "LuaJITGame") end,
    shutdown = function()
      clear_all_callbacks()
      C.fg_shutdown()
    end,
    set_scene = function(name) C.fg_set_scene(name or "Main") end,
    begin_frame = function(tick, sim_time) C.fg_begin_frame(tick or 1, sim_time or 0.0) end,
    entity = function(id, name, kind, x, y, z, props_json)
      C.fg_register_entity(id, name or "Entity", kind or "Entity", x or 0, y or 0, z or 0, props_json or "{}")
    end,
    ui = function(id, role, name, value, x, y, w, h, visible, enabled)
      local rect = ffi.new("FgRect", x or 0, y or 0, w or 0, h or 0)
      C.fg_register_ui(id, role or "button", name or "", value or "", rect, visible ~= false, enabled ~= false)
    end,
    log = function(level, msg) C.fg_log(level or "info", msg or "") end,
    set_perf = function(fps, frame_ms) C.fg_set_perf(fps or 60.0, frame_ms or 16.6) end,
    set_camera = function(camera_json) C.fg_set_camera(camera_json or "") end,
    set_audio = function(audio_json) C.fg_set_audio(audio_json or "") end,
    set_callbacks = function(ui_cb, prop_cb, ud)
      local new_ui, own_ui = wrap_cb("FgUiActionCb", ui_cb)
      local new_prop, own_prop = wrap_cb("FgSetPropCb", prop_cb)
      local old_ui, old_prop = anchored.ui, anchored.prop
      anchored.ui = new_ui and { cb = new_ui, owned = own_ui } or nil
      anchored.prop = new_prop and { cb = new_prop, owned = own_prop } or nil
      C.fg_set_callbacks(new_ui, new_prop, ud)
      free_cb_slot(old_ui)
      free_cb_slot(old_prop)
    end,
    set_ext_callbacks = function(inv_cb, rc_cb, cap_cb, ud)
      local new_inv, own_inv = wrap_cb("FgInvokeCb", inv_cb)
      local new_rc, own_rc = wrap_cb("FgRaycastCb", rc_cb)
      local new_cap, own_cap = wrap_cb("FgCaptureFrameCb", cap_cb)
      local old_inv, old_rc, old_cap = anchored.invoke, anchored.raycast, anchored.capture
      anchored.invoke = new_inv and { cb = new_inv, owned = own_inv } or nil
      anchored.raycast = new_rc and { cb = new_rc, owned = own_rc } or nil
      anchored.capture = new_cap and { cb = new_cap, owned = own_cap } or nil
      C.fg_set_ext_callbacks(new_inv, new_rc, new_cap, ud)
      free_cb_slot(old_inv)
      free_cb_slot(old_rc)
      free_cb_slot(old_cap)
    end,
    set_input_callback = function(in_cb, ud)
      local new_in, own_in = wrap_cb("FgSendInputCb", in_cb)
      local old_in = anchored.input
      anchored.input = new_in and { cb = new_in, owned = own_in } or nil
      C.fg_set_input_callback(new_in, ud)
      free_cb_slot(old_in)
    end,
    set_media_callbacks = function(ac_cb, dd_cb, buf_cb, ud)
      local new_ac, own_ac = wrap_cb("FgAudioCaptureCb", ac_cb)
      local new_dd, own_dd = wrap_cb("FgSetDebugDrawCb", dd_cb)
      local new_buf, own_buf = wrap_cb("FgCaptureBuffersCb", buf_cb)
      local old_ac, old_dd, old_buf = anchored.audio_capture, anchored.debug_draw, anchored.capture_buffers
      anchored.audio_capture = new_ac and { cb = new_ac, owned = own_ac } or nil
      anchored.debug_draw = new_dd and { cb = new_dd, owned = own_dd } or nil
      anchored.capture_buffers = new_buf and { cb = new_buf, owned = own_buf } or nil
      C.fg_set_media_callbacks(new_ac, new_dd, new_buf, ud)
      free_cb_slot(old_ac)
      free_cb_slot(old_dd)
      free_cb_slot(old_buf)
    end,
    poll = function() C.fg_poll() end,
    is_paused = function() return C.fg_is_paused() end,
    consume_step = function() return C.fg_consume_step() end,
    time_scale = function() return C.fg_time_scale() end,
  }
  return handle
end

return M
