-- farsite_game_luajit.lua — Standalone LuaJIT 2.1 FFI binding for `farsite-game`.
--
-- Calls the C ABI from `sdks/c/farsite_game_sdk.h` directly via LuaJIT `ffi` with zero
-- LuaSocket dependency. Pass a shared library path or nil to bind symbols exported by
-- the host executable (`ffi.C`).

local ffi = require("ffi")

ffi.cdef[[
typedef struct FgRect { float x, y, width, height; } FgRect;
bool fg_init(uint16_t port, const char* title);
void fg_shutdown(void);
void fg_set_scene(const char* name);
void fg_begin_frame(uint64_t tick, double sim_time_secs);
void fg_register_entity(uint64_t id, const char* name, const char* kind, float x, float y, float z, const char* props_json);
void fg_register_ui(uint64_t id, const char* role, const char* name, const char* value, FgRect rect, bool visible, bool enabled);
void fg_log(const char* level, const char* message);
void fg_set_perf(float fps, float frame_time_ms);
void fg_poll(void);
bool fg_is_paused(void);
bool fg_consume_step(void);
]]

local M = {}

function M.bind(lib_path)
  local C = lib_path and ffi.load(lib_path) or ffi.C
  return {
    init = function(port, title) return C.fg_init(port or 9911, title or "LuaJITGame") end,
    shutdown = function() C.fg_shutdown() end,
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
    poll = function() C.fg_poll() end,
    is_paused = function() return C.fg_is_paused() end,
    consume_step = function() return C.fg_consume_step() end,
  }
end

return M
