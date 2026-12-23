-- farsite_game_sdk.lua — Engine-agnostic dev-only Lua (5.1..5.5 / LuaJIT) SDK binding for `farsite-game`.
-- Uses LuaSocket over localhost TCP (`sdk://127.0.0.1:9911`). Load only in dev builds.

local socket = require("socket")

---@class FarsiteTcpClient
---@field close fun(self: FarsiteTcpClient)
---@field receive fun(self: FarsiteTcpClient, pattern: string): string?, string?, string?
---@field send fun(self: FarsiteTcpClient, data: string, first: integer, last: integer): integer?, string?, integer?
---@field settimeout fun(self: FarsiteTcpClient, seconds: number)

---@class FarsiteTcpServer
---@field accept fun(self: FarsiteTcpServer): FarsiteTcpClient?
---@field close fun(self: FarsiteTcpServer)
---@field settimeout fun(self: FarsiteTcpServer, seconds: number)

local M = {
  title = "LuaGame",
  scene = "Main",
  tick = 1,
  sim_time_secs = 0.0,
  paused = false,
  time_scale = 1.0,
  pending_steps = 0,
  fps = 60.0,
  frame_time_ms = 16.6,
  pid = nil,
  camera_json = nil,
  audio_json = nil,
  language = "lua",
  framework = nil,
  ui_middleware = nil,
  hints = {},
  entities = {},
  entity_props = {},
  ui = {},
  logs = {},
  ---@type FarsiteTcpServer?
  server = nil,
  ---@type FarsiteTcpClient?
  client = nil,
  rx_buf = "",
  on_ui_action = nil,
  on_set_prop = nil,
  on_invoke = nil,
  on_raycast = nil,
  on_capture_frame = nil,
  on_send_input = nil,
  on_audio_capture = nil,
  on_audio_mute = nil,
  on_set_debug_draw = nil,
  on_capture_buffers = nil,
}

local MAX_RX_BYTES = 1024 * 1024

local function is_finite(x)
  return type(x) == "number" and x == x and x ~= math.huge and x ~= -math.huge
end

local function finite_or(x, fallback)
  return is_finite(x) and x or fallback
end

local function fmt_id(v)
  if type(v) == "number" and is_finite(v) and v >= 0 then
    return string.format("%.0f", math.floor(v))
  end
  local s = tostring(v or "0"):match("^%d+$")
  return s or "0"
end

local function json_str(s)
  local escaped = tostring(s or "")
    :gsub('\\', '\\\\')
    :gsub('"', '\\"')
    :gsub('\n', '\\n')
    :gsub('\r', '\\r')
    :gsub('\t', '\\t')
    :gsub('[%z\1-\31]', '')
  return '"' .. escaped .. '"'
end

local function skip_json_str(s, pos)
  local i = pos + 1
  local n = #s
  while i <= n do
    local b = s:byte(i)
    if b == 92 then i = i + 2
    elseif b == 34 then return i + 1
    else i = i + 1 end
  end
  return n + 1
end

local function skip_json_val(s, pos)
  local n = #s
  if pos > n then return n + 1 end
  local b = s:byte(pos)
  if b == 34 then return skip_json_str(s, pos) end
  if b == 123 or b == 91 then
    local depth = 0
    local i = pos
    while i <= n do
      local c = s:byte(i)
      if c == 34 then i = skip_json_str(s, i)
      elseif c == 123 or c == 91 then depth = depth + 1; i = i + 1
      elseif c == 125 or c == 93 then
        depth = depth - 1
        if depth == 0 then return i + 1 end
        i = i + 1
      else i = i + 1 end
    end
    return n + 1
  end
  local i = pos
  while i <= n do
    local c = s:byte(i)
    if c == 44 or c == 125 or c == 93 then break end
    i = i + 1
  end
  return i
end

local function utf8_encode(cp)
  if cp < 0x80 then
    return string.char(cp)
  elseif cp < 0x800 then
    return string.char(0xC0 + math.floor(cp / 64), 0x80 + (cp % 64))
  else
    return string.char(
      0xE0 + math.floor(cp / 4096),
      0x80 + (math.floor(cp / 64) % 64),
      0x80 + (cp % 64)
    )
  end
end

local function unescape_json(s)
  local out = {}
  local i = 1
  local n = #s
  while i <= n do
    local ch = s:sub(i, i)
    if ch == "\\" and i < n then
      local nxt = s:sub(i + 1, i + 1)
      if nxt == "n" then out[#out + 1] = "\n"; i = i + 2
      elseif nxt == "r" then out[#out + 1] = "\r"; i = i + 2
      elseif nxt == "t" then out[#out + 1] = "\t"; i = i + 2
      elseif nxt == "b" then out[#out + 1] = "\b"; i = i + 2
      elseif nxt == "f" then out[#out + 1] = "\f"; i = i + 2
      elseif nxt == "u" and i + 5 <= n then
        local cp = tonumber(s:sub(i + 2, i + 5), 16)
        if cp then
          out[#out + 1] = utf8_encode(cp)
          i = i + 6
        else
          out[#out + 1] = nxt; i = i + 2
        end
      else
        out[#out + 1] = nxt; i = i + 2
      end
    else
      out[#out + 1] = ch
      i = i + 1
    end
  end
  return table.concat(out)
end

local function extract_top_field(json, key)
  if not json then return nil end
  local i = json:find("{", 1, true)
  if not i then return nil end
  i = i + 1
  local n = #json
  while i <= n do
    local ws = json:match("^[%s,]*()", i)
    i = ws or i
    if i > n or json:byte(i) == 125 then return nil end
    if json:byte(i) ~= 34 then return nil end
    local k_end = skip_json_str(json, i) - 1
    local k = unescape_json(json:sub(i + 1, k_end - 1))
    i = k_end + 1
    local colon = json:match("^%s*:()", i)
    if not colon then return nil end
    i = json:match("^%s*()", colon)
    local v_end = skip_json_val(json, i)
    if k == key then
      return json:sub(i, v_end - 1):match("^%s*(.-)%s*$")
    end
    i = v_end
  end
  return nil
end

local function parse_json_str_val(raw, fallback)
  if not raw or #raw < 2 or raw:byte(1) ~= 34 or raw:byte(#raw) ~= 34 then return fallback end
  return unescape_json(raw:sub(2, #raw - 1))
end

local function send_all(client, data)
  local sent = 0
  local len = #data
  local waits = 0
  while sent < len do
    local ok, err, partial = client:send(data, sent + 1, len)
    if ok then
      sent = ok
      waits = 0
    elseif err == "timeout" and waits < 5 then
      sent = partial or sent
      local _, writable = socket.select(nil, { client }, 0.01)
      if not writable or #writable == 0 then return false end
      waits = waits + 1
    else
      return false
    end
  end
  return true
end

---@return FarsiteTcpServer?, string?
local function bind_loopback(port)
  if socket.bind then
    local server, err = socket.bind("127.0.0.1", port)
    ---@cast server FarsiteTcpServer?
    return server, err
  end
  -- Defold includes LuaSocket's TCP primitives but not its Lua bind helper.
  local server, err = socket.tcp()
  if not server then return nil, err end
  local ok
  ok, err = server:bind("127.0.0.1", port)
  if ok then ok, err = server:listen(32) end
  -- LuaSocket keeps the close method when the TCP socket becomes a listener.
  ---@cast server FarsiteTcpServer
  if not ok then server:close(); return nil, err end
  return server
end

function M.init(port, title)
  M.title = title or M.title
  M.server = assert(bind_loopback(port or 9911))
  M.server:settimeout(0)
end

function M.close()
  if M.client then M.client:close(); M.client = nil end
  if M.server then M.server:close(); M.server = nil end
  M.rx_buf = ""
end

function M.begin_frame(scene, tick, sim_time_secs)
  M.scene = scene or M.scene
  M.tick = tick or (M.tick + 1)
  M.sim_time_secs = sim_time_secs or (M.tick / 60.0)
  M.entities = {}
  M.entity_props = {}
  M.ui = {}
end

function M.entity(id, name, kind, x, y, z, props_json)
  local props = (props_json and props_json ~= "") and props_json or "{}"
  local id_str = fmt_id(id)
  M.entity_props[id_str] = props
  table.insert(M.entities, string.format(
    '{"id":%s,"name":%s,"kind":%s,"path":%s,"active":true,"in_frustum":true,"transform":{"position":{"x":%.3f,"y":%.3f,"z":%.3f}},"properties":%s}',
    id_str, json_str(name), json_str(kind), json_str("/" .. tostring(name)),
    finite_or(x, 0), finite_or(y, 0), finite_or(z, 0), props
  ))
end

function M.ui_node(id, role, name, x, y, w, h, value, visible, enabled)
  local val_field = value ~= nil and json_str(value) or "null"
  local vis = (visible ~= false) and '"visible"' or '"offscreen"'
  local en = (enabled ~= false) and ',"enabled"' or ''
  table.insert(M.ui, string.format(
    '{"id":%s,"role":%s,"name":%s,"value":%s,"rect":{"x":%.1f,"y":%.1f,"width":%.1f,"height":%.1f},"states":[%s%s],"actions":["click","focus","set_value"]}',
    fmt_id(id), json_str(role), json_str(name), val_field,
    finite_or(x, 0), finite_or(y, 0), finite_or(w, 0), finite_or(h, 0), vis, en
  ))
end

function M.log(level, message)
  table.insert(M.logs, string.format('{"level":%s,"message":%s}', json_str(level or "info"), json_str(message or "")))
end

function M.set_perf(fps, frame_time_ms)
  M.fps = fps or M.fps
  M.frame_time_ms = frame_time_ms or M.frame_time_ms
end

function M.set_camera(camera_json)
  M.camera_json = (camera_json and camera_json ~= "") and camera_json or nil
end

function M.set_pid(pid)
  M.pid = pid
end

function M.set_audio(audio_json)
  M.audio_json = (audio_json and audio_json ~= "") and audio_json or nil
end

function M.consume_step()
  if M.pending_steps <= 0 then return false end
  M.pending_steps = M.pending_steps - 1
  return true
end

local function dispatch_line(line)
  local req_id = fmt_id(extract_top_field(line, "id") or "1")
  local method = parse_json_str_val(extract_top_field(line, "method"), "")
  local params = extract_top_field(line, "params") or "{}"

  if method == "handshake" then
    local inp = M.on_send_input and "sdk" or "core_default"
    local ren = M.on_capture_frame and "sdk" or "core_default"
    local deep = M.on_capture_buffers and "true" or "false"
    local pid_field = M.pid and string.format(',"pid":%s', fmt_id(M.pid)) or ""
    local meta = string.format(',"language":%s', json_str(M.language or "lua"))
    if M.framework and M.framework ~= "" then meta = meta .. ',"framework":' .. json_str(M.framework) end
    if M.ui_middleware and M.ui_middleware ~= "" then meta = meta .. ',"ui":' .. json_str(M.ui_middleware) end
    local hint_parts = {}
    for k, v in pairs(M.hints or {}) do
      hint_parts[#hint_parts + 1] = json_str(k) .. ":" .. json_str(v)
    end
    if #hint_parts > 0 then
      meta = meta .. ',"hints":{' .. table.concat(hint_parts, ",") .. "}"
    end
    return string.format(
      '{"id":%s,"result":{"title":%s%s%s,"capabilities":{"lifecycle":"sdk","scene":"sdk","ui":"sdk","input":"%s","renderer":"%s","clock":"sdk","telemetry":"sdk","deep_buffers":%s,"invoke":true,"single_step":true}}}\n',
      req_id, json_str(M.title), pid_field, meta, inp, ren, deep
    ), false
  elseif method == "snapshot" then
    local log_arr = table.concat(M.logs, ",")
    local cam_field = M.camera_json and (',"camera":' .. M.camera_json) or ""
    local audio_field = M.audio_json and (',"audio":' .. M.audio_json) or ""
    return string.format(
      '{"id":%s,"result":{"scene":%s,"clock":{"tick":%s,"sim_time_secs":%.3f,"paused":%s,"time_scale":%.3f},"perf":{"fps":%.2f,"frame_time_ms":%.2f},"entities":[%s],"ui":[%s],"logs":[%s]%s%s}}\n',
      req_id, json_str(M.scene), fmt_id(M.tick), finite_or(M.sim_time_secs, 0),
      M.paused and "true" or "false", finite_or(M.time_scale, 1.0),
      finite_or(M.fps, 60.0), finite_or(M.frame_time_ms, 16.6),
      table.concat(M.entities, ","), table.concat(M.ui, ","), log_arr, cam_field, audio_field
    ), true
  elseif method == "audio_set_muted" then
    local muted = extract_top_field(params, "muted") == "true"
    if M.on_audio_mute then M.on_audio_mute(muted) end
    M.audio_json = string.format(
      '{"active_sources":[],"silent":%s,"clipping":false,"muted":%s,"source":"sdk"}',
      muted and "true" or "false", muted and "true" or "false"
    )
    return string.format('{"id":%s,"result":{"muted":%s}}\n', req_id, muted and "true" or "false"), false
  elseif method == "send_input" then
    if not M.on_send_input then
      return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
    end
    local ev = extract_top_field(params, "event") or "{}"
    M.on_send_input(ev)
    return string.format('{"id":%s,"result":{"ok":true}}\n', req_id), false
  elseif method == "audio_capture" then
    if not M.on_audio_capture then
      return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
    end
    local dur = tonumber(extract_top_field(params, "duration_ms")) or 500
    local payload = M.on_audio_capture(dur)
    if payload then
      return string.format('{"id":%s,"result":%s}\n', req_id, payload), false
    end
    return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
  elseif method == "set_debug_draw" then
    if not M.on_set_debug_draw then
      return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
    end
    local mode = parse_json_str_val(extract_top_field(params, "mode"), "normal")
    M.on_set_debug_draw(mode)
    return string.format('{"id":%s,"result":{"ok":true}}\n', req_id), false
  elseif method == "capture_buffers" then
    if not M.on_capture_buffers then
      return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
    end
    local kinds = extract_top_field(params, "kinds") or "[]"
    local payload = M.on_capture_buffers(kinds)
    if payload then
      return string.format('{"id":%s,"result":%s}\n', req_id, payload), false
    end
    return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
  elseif method == "get_props" then
    local eid_str = fmt_id(extract_top_field(params, "id") or "0")
    return string.format('{"id":%s,"result":%s}\n', req_id, M.entity_props[eid_str] or "{}"), false
  elseif method == "set_prop" then
    local eid = tonumber(extract_top_field(params, "id")) or 0
    local key = parse_json_str_val(extract_top_field(params, "key"), "")
    local val = extract_top_field(params, "value") or "null"
    if M.on_set_prop then M.on_set_prop(eid, key, val) end
    return string.format('{"id":%s,"result":{"ok":true}}\n', req_id), false
  elseif method == "ui_action" then
    local uid = tonumber(extract_top_field(params, "id")) or 0
    local op_obj = extract_top_field(params, "op") or "{}"
    local op_name = parse_json_str_val(extract_top_field(op_obj, "op"), "click")
    local val = parse_json_str_val(extract_top_field(op_obj, "value"), nil)
    if M.on_ui_action then M.on_ui_action(uid, op_name, val) end
    return string.format('{"id":%s,"result":{"ok":true}}\n', req_id), false
  elseif method == "clock_op" then
    local op_obj = extract_top_field(params, "op") or "{}"
    local op_name = parse_json_str_val(extract_top_field(op_obj, "op"), "")
    if op_name == "pause" then
      M.paused = true
    elseif op_name == "resume" then
      M.paused = false
    elseif op_name == "step" then
      local raw_f = tonumber(extract_top_field(op_obj, "frames"))
      local frames = (raw_f and is_finite(raw_f) and raw_f >= 1) and math.floor(raw_f) or 1
      M.pending_steps = M.pending_steps + frames
      M.tick = M.tick + frames
    elseif op_name == "time_scale" then
      local scale = tonumber(extract_top_field(op_obj, "scale"))
      if is_finite(scale) then M.time_scale = scale end
    end
    return string.format(
      '{"id":%s,"result":{"tick":%s,"sim_time_secs":%.3f,"paused":%s,"time_scale":%.3f}}\n',
      req_id, fmt_id(M.tick), finite_or(M.sim_time_secs, 0),
      M.paused and "true" or "false", finite_or(M.time_scale, 1.0)
    ), false
  elseif method == "invoke" then
    local target = parse_json_str_val(extract_top_field(params, "target"), "")
    local imethod = parse_json_str_val(extract_top_field(params, "method"), "")
    local args = extract_top_field(params, "args") or "[]"
    local res = M.on_invoke and M.on_invoke(target, imethod, args)
      or string.format('{"invoked":%s,"target":%s,"args":%s}', json_str(imethod), json_str(target), args)
    return string.format('{"id":%s,"result":%s}\n', req_id, res), false
  elseif method == "raycast" then
    local rx = finite_or(tonumber(extract_top_field(params, "x")), 0)
    local ry = finite_or(tonumber(extract_top_field(params, "y")), 0)
    local hits = M.on_raycast and M.on_raycast(rx, ry) or "[]"
    return string.format('{"id":%s,"result":%s}\n', req_id, hits), false
  elseif method == "capture_frame" then
    local payload = M.on_capture_frame and M.on_capture_frame() or nil
    if payload then
      return string.format('{"id":%s,"result":%s}\n', req_id, payload), false
    end
    return string.format('{"id":%s,"error":{"code":-32000,"message":"capture_frame unsupported"}}\n', req_id), false
  end
  return string.format('{"id":%s,"error":{"code":-32601,"message":"method not found"}}\n', req_id), false
end

function M.poll()
  if not M.server then return end
  if not M.client then
    local c = M.server:accept()
    if c then c:settimeout(0); M.client = c; M.rx_buf = "" end
  end
  if not M.client then return end

  while true do
    local line, err, partial = M.client:receive("*l")
    if line then
      if #M.rx_buf + #line > MAX_RX_BYTES then
        M.client:close(); M.client = nil; M.rx_buf = ""
        return
      end
      local full = M.rx_buf .. line
      M.rx_buf = ""
      if full:match("%S") then
        local reply, drain_logs = dispatch_line(full)
        if not send_all(M.client, reply) then
          M.client:close(); M.client = nil; M.rx_buf = ""
          return
        end
        if drain_logs then M.logs = {} end
      end
    elseif err == "timeout" then
      if partial and #partial > 0 then
        if #M.rx_buf + #partial > MAX_RX_BYTES then
          M.client:close(); M.client = nil; M.rx_buf = ""
          return
        end
        M.rx_buf = M.rx_buf .. partial
      end
      return
    else
      M.client:close(); M.client = nil; M.rx_buf = ""
      return
    end
  end
end

function M.set_metadata(language, framework, ui)
  if language and language ~= "" then M.language = language end
  if framework and framework ~= "" then M.framework = framework end
  if ui and ui ~= "" then M.ui_middleware = ui end
end

function M.set_hint(capability, hint)
  if capability and capability ~= "" and hint and hint ~= "" then
    M.hints[capability] = hint
  end
end

function M.effective_dt(raw_dt)
  if M.paused then
    if M.pending_steps > 0 then
      M.pending_steps = M.pending_steps - 1
      return raw_dt
    end
    return 0.0
  end
  return raw_dt * (M.time_scale or 1.0)
end

return M
