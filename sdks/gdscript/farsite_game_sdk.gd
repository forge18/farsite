extends RefCounted
## Opt-in, debug-only binding for the Farsite SDK's line-delimited JSON-RPC protocol.
## Call poll() on the game thread; all callbacks run on that thread.

const MAX_LINE_BYTES := 4 * 1024 * 1024
const IO_CHUNK_BYTES := 64 * 1024
const REQUESTS_PER_POLL := 16

var title := "Godot Game"
var scene := "Main"
var clock := {"tick": 1, "sim_time_secs": 0.0, "paused": false, "time_scale": 1.0}
var perf: Dictionary = {}
var audio: Dictionary = {}
var entities: Array[Dictionary] = []
var ui: Array[Dictionary] = []
var on_invoke := Callable() # (target, method, args) -> JSON-compatible Variant
var on_raycast := Callable() # (x, y) -> Array of raycast hits
var on_capture_frame := Callable() # () -> PluginFramePayload dictionary, or null
var on_set_prop := Callable() # (id, key, value) -> void
var on_ui_action := Callable() # (id, op dictionary) -> void
var on_audio_set_muted := Callable() # (muted) -> void

var _server := TCPServer.new()
var _client: StreamPeerTCP
var _rx := PackedByteArray()
var _tx := PackedByteArray()
var _logs: Array[Dictionary] = []
var _drain_logs := 0
var _pending_steps := 0
var _ui_actions: Array[Dictionary] = []

func start(port: int = 9911, game_title: String = "Godot Game") -> Error:
	if not OS.is_debug_build():
		return ERR_UNAVAILABLE
	if _server.is_listening():
		return ERR_ALREADY_IN_USE
	title = game_title
	return _server.listen(port, "127.0.0.1")

func close() -> void:
	_drop_client()
	_server.stop()

func begin_frame(scene_name: String, tick: int, sim_time_secs: float) -> void:
	scene = scene_name
	clock["tick"] = tick
	clock["sim_time_secs"] = sim_time_secs
	entities.clear()
	ui.clear()

func log(level: String, message: String) -> void:
	_logs.append({"level": level, "message": message})

func consume_step() -> bool:
	if _pending_steps == 0:
		return false
	_pending_steps -= 1
	return true

func take_ui_actions() -> Array[Dictionary]:
	var actions := _ui_actions
	_ui_actions = []
	return actions

func poll() -> void:
	if not _server.is_listening():
		return
	if _client == null and _server.is_connection_available():
		_client = _server.take_connection()
		if _client != null:
			_client.set_no_delay(true)
	if _client == null:
		return
	if _client.poll() != OK or _client.get_status() != StreamPeerTCP.STATUS_CONNECTED:
		_drop_client()
		return
	if not _flush_reply():
		return
	var available := _client.get_available_bytes()
	if available > 0:
		var read := _client.get_partial_data(mini(available, IO_CHUNK_BYTES))
		if read[0] != OK:
			_drop_client()
			return
		_rx.append_array(read[1])
	if _rx.size() > MAX_LINE_BYTES:
		_drop_client()
		return
	for _i in range(REQUESTS_PER_POLL):
		var end := _rx.find(10)
		if end < 0:
			break
		var line := _rx.slice(0, end).get_string_from_utf8().strip_edges()
		_rx = _rx.slice(end + 1)
		if line.is_empty():
			continue
		_tx = (JSON.stringify(_reply(line), "", true, true) + "\n").to_utf8_buffer()
		if not _flush_reply():
			break

func _drop_client() -> void:
	if _client != null:
		_client.disconnect_from_host()
	_client = null
	_rx.clear()
	_tx.clear()
	_drain_logs = 0

func _flush_reply() -> bool:
	if _tx.is_empty():
		return true
	var sent := _client.put_partial_data(_tx.slice(0, IO_CHUNK_BYTES))
	if sent[0] != OK and sent[0] != ERR_BUSY:
		_drop_client()
		return false
	_tx = _tx.slice(int(sent[1]))
	if _tx.is_empty() and _drain_logs > 0:
		_logs = _logs.slice(_drain_logs)
		_drain_logs = 0
	return _tx.is_empty()

func _reply(line: String) -> Dictionary:
	var parser := JSON.new()
	if parser.parse(line) != OK:
		return _error(null, -32700, "Parse error")
	var request: Variant = parser.data
	if not request is Dictionary or not request.get("method") is String:
		return _error(null, -32600, "Invalid request")
	var id: Variant = request.get("id")
	if id is float and id == floor(id):
		id = int(id)
	var params: Variant = request.get("params", {})
	if not params is Dictionary:
		return _error(id, -32602, "Expected named parameters")
	var method: String = request["method"]
	var result: Variant
	match method:
		"handshake":
			result = {"title": title, "pid": OS.get_process_id(), "capabilities": {
				"lifecycle": "sdk", "scene": "sdk", "ui": "sdk", "input": "core_default",
				"renderer": "sdk" if on_capture_frame.is_valid() else "core_default",
				"clock": "sdk", "telemetry": "sdk", "invoke": on_invoke.is_valid(),
				"single_step": true,
			}}
		"snapshot":
			result = {"scene": scene, "clock": clock, "entities": entities, "ui": ui,
				"perf": perf, "logs": _logs}
			if not audio.is_empty():
				result["audio"] = audio
			_drain_logs = _logs.size()
		"get_props", "set_prop":
			var entity := _find_entity(int(params.get("id", 0)))
			if entity.is_empty():
				return _error(id, -32000, "Entity not registered")
			if method == "get_props":
				result = entity.get("properties", {})
			else:
				var key: Variant = params.get("key")
				if not key is String or key.is_empty() or not params.has("value"):
					return _error(id, -32602, "Expected a property key and value")
				var properties: Dictionary = entity.get("properties", {})
				properties[key] = params["value"]
				entity["properties"] = properties
				if on_set_prop.is_valid():
					on_set_prop.call(entity["id"], key, params["value"])
				result = {"ok": true}
		"ui_action":
			var op: Variant = params.get("op")
			var ui_id := int(params.get("id", 0))
			if not op is Dictionary or op.get("op") not in ["click", "focus", "set_value"]:
				return _error(id, -32602, "Unknown UI operation")
			if op["op"] == "set_value" and not op.get("value") is String:
				return _error(id, -32602, "Expected a string value")
			if on_ui_action.is_valid():
				on_ui_action.call(ui_id, op)
			else:
				if _ui_actions.size() >= 1024:
					return _error(id, -32000, "UI action queue is full")
				_ui_actions.append({"id": ui_id, "op": op})
			if op["op"] == "set_value":
				for node in ui:
					if node.get("id") == ui_id:
						node["value"] = op["value"]
						break
			result = {"ok": true}
		"clock_op":
			var op: Variant = params.get("op")
			if not op is Dictionary or not _clock_op(op):
				return _error(id, -32602, "Invalid clock operation")
			result = clock
		"audio_set_muted":
			var muted: Variant = params.get("muted")
			if not muted is bool:
				return _error(id, -32602, "Expected a muted boolean")
			if on_audio_set_muted.is_valid():
				on_audio_set_muted.call(muted)
			audio["muted"] = muted
			if muted:
				audio["silent"] = true
			result = {"muted": muted}
		"invoke":
			if not on_invoke.is_valid():
				return _error(id, -32000, "No invoke callback registered")
			result = on_invoke.call(params.get("target", ""), params.get("method", ""), params.get("args", []))
		"raycast":
			result = on_raycast.call(params.get("x", 0.0), params.get("y", 0.0)) if on_raycast.is_valid() else []
		"capture_frame":
			result = on_capture_frame.call() if on_capture_frame.is_valid() else null
			if result == null:
				return _error(id, -32000, "No frame payload available")
		_:
			return _error(id, -32601, "Unknown SDK method")
	return {"jsonrpc": "2.0", "id": id, "result": result}

func _find_entity(id: int) -> Dictionary:
	for entity in entities:
		if entity.get("id") == id:
			return entity
	return {}

func _clock_op(op: Dictionary) -> bool:
	match op.get("op"):
		"pause": clock["paused"] = true
		"resume": clock["paused"] = false
		"step":
			var frames: Variant = op.get("frames")
			if not (frames is float or frames is int) or frames != floor(frames) or frames < 0 or frames > 4294967295:
				return false
			_pending_steps += int(frames)
			clock["tick"] += int(frames)
			clock["sim_time_secs"] += float(frames) / 60.0
		"time_scale":
			var scale: Variant = op.get("scale")
			if not (scale is float or scale is int) or not is_finite(scale):
				return false
			clock["time_scale"] = scale
		"status": pass
		_: return false
	return true

func _error(id: Variant, code: int, message: String) -> Dictionary:
	return {"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}
