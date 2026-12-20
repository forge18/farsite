-- farsite_game_sdk.lua — Engine-agnostic dev-only Lua SDK binding for `farsite-game`.
-- Uses LuaSocket over localhost TCP. Load only in dev builds.

local socket = require("socket")

local M = {
  title = "Love2D Game",
  scene = "Main",
  tick = 1,
  paused = false,
  entities = {},
  ui = {},
  logs = {},
  server = nil,
  client = nil,
}

local function json_str(s)
  return '"' .. tostring(s):gsub('\\', '\\\\'):gsub('"', '\\"') .. '"'
end

function M.init(port, title)
  M.title = title or M.title
  M.server = assert(socket.bind("127.0.0.1", port or 9911))
  M.server:settimeout(0)
end

function M.begin_frame(scene, tick)
  M.scene = scene or M.scene
  M.tick = tick or (M.tick + 1)
  M.entities = {}
  M.ui = {}
end

function M.entity(id, name, kind, x, y)
  table.insert(M.entities, string.format(
    '{"id":%d,"name":%s,"kind":%s,"path":%s,"active":true,"in_frustum":true,"transform":{"position":{"x":%.2f,"y":%.2f,"z":0}}}',
    id, json_str(name), json_str(kind), json_str("/" .. name), x or 0, y or 0
  ))
end

function M.ui_node(id, role, name, x, y, w, h)
  table.insert(M.ui, string.format(
    '{"id":%d,"role":%s,"name":%s,"rect":{"x":%.1f,"y":%.1f,"width":%.1f,"height":%.1f},"states":["visible","enabled"],"actions":["click"]}',
    id, json_str(role), json_str(name), x or 0, y or 0, w or 0, h or 0
  ))
end

function M.poll()
  if not M.server then return end
  if not M.client then
    local c = M.server:accept()
    if c then c:settimeout(0); M.client = c end
  end
  if not M.client then return end
  local line, err = M.client:receive("*l")
  if err == "closed" then M.client = nil; return end
  if not line then return end
  local req_id = tonumber(line:match('"id"%s*:%s*(%d+)')) or 1
  if line:find('"handshake"') then
    M.client:send(string.format('{"id":%d,"result":{"title":%s}}\n', req_id, json_str(M.title)))
  elseif line:find('"snapshot"') then
    M.client:send(string.format(
      '{"id":%d,"result":{"scene":%s,"clock":{"tick":%d,"sim_time_secs":%.3f,"paused":%s,"time_scale":1.0},"entities":[%s],"ui":[%s],"logs":[]}}\n',
      req_id, json_str(M.scene), M.tick, M.tick / 60.0, M.paused and "true" or "false",
      table.concat(M.entities, ","), table.concat(M.ui, ",")
    ))
  elseif line:find('"clock_op"') then
    if line:find('"pause"') then M.paused = true elseif line:find('"resume"') then M.paused = false end
    M.client:send(string.format(
      '{"id":%d,"result":{"tick":%d,"sim_time_secs":%.3f,"paused":%s,"time_scale":1.0}}\n',
      req_id, M.tick, M.tick / 60.0, M.paused and "true" or "false"
    ))
  else
    M.client:send(string.format('{"id":%d,"result":{"ok":true}}\n', req_id))
  end
end

return M
