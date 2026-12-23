// farsite_game_sdk.odin — Engine-agnostic, zero-dependency Odin dev SDK binding for `farsite-game`.
//
// Uses only Odin core libraries (`core:net`, `core:fmt`, `core:strings`, `core:encoding/json`)
// over localhost TCP (`sdk://127.0.0.1:9911`). Compiles to no-ops unless `ODIN_DEBUG` is enabled.

package farsite_game_sdk

import "core:encoding/json"
import "core:fmt"
import "core:math"
import "core:net"
import "core:os"
import "core:strings"
import "core:time"

Rect :: struct {
	x, y, width, height: f32,
}

Entity :: struct {
	id:         u64,
	name:       string,
	kind:       string,
	x, y, z:    f32,
	props_json: string,
}

Ui_Node :: struct {
	id:      u64,
	role:    string,
	name:    string,
	value:   string,
	rect:    Rect,
	visible: bool,
	enabled: bool,
}

Log_Entry :: struct {
	level:   string,
	message: string,
}

Ui_Action_Proc     :: #type proc(ui_id: u64, op: string, value: string, user_data: rawptr)
Set_Prop_Proc      :: #type proc(entity_id: u64, key: string, value_json: string, user_data: rawptr)
Invoke_Proc        :: #type proc(target: string, method: string, args_json: string, user_data: rawptr) -> string
Raycast_Proc       :: #type proc(x, y: f32, user_data: rawptr) -> string
Capture_Frame_Proc   :: #type proc(user_data: rawptr) -> (string, bool)
Send_Input_Proc      :: #type proc(event_json: string, user_data: rawptr)
Audio_Capture_Proc   :: #type proc(duration_ms: u64, user_data: rawptr) -> (string, bool)
Audio_Mute_Proc      :: #type proc(muted: bool, user_data: rawptr)
Set_Debug_Draw_Proc  :: #type proc(mode: string, user_data: rawptr)
Capture_Buffers_Proc :: #type proc(kinds_json: string, user_data: rawptr) -> (string, bool)

Sdk :: struct {
	title:            string,
	scene:            string,
	tick:             u64,
	sim_time_secs:    f64,
	paused:           bool,
	time_scale:       f32,
	pending_steps:    u32,
	fps:              f32,
	frame_time_ms:    f32,
	camera_json:      string,
	audio_json:       string,
	language:         string,
	framework:        string,
	ui_middleware:    string,
	hints:            map[string]string,
	owned_audio_json: bool,
	listen_sock:      net.TCP_Socket,
	client_sock:      net.TCP_Socket,
	has_server:       bool,
	has_client:       bool,
	rx_buf:           [dynamic]u8,
	entities:         [dynamic]Entity,
	ui:               [dynamic]Ui_Node,
	owned_ui_values:  [dynamic]string,
	logs:             [dynamic]Log_Entry,
	on_ui_action:     Ui_Action_Proc,
	on_set_prop:      Set_Prop_Proc,
	on_invoke:        Invoke_Proc,
	on_raycast:       Raycast_Proc,
	on_capture_frame:   Capture_Frame_Proc,
	on_send_input:      Send_Input_Proc,
	on_audio_capture:   Audio_Capture_Proc,
	on_audio_mute:      Audio_Mute_Proc,
	on_set_debug_draw:  Set_Debug_Draw_Proc,
	on_capture_buffers: Capture_Buffers_Proc,
	user_data:        rawptr,
}

init :: proc(sdk: ^Sdk, title: string = "OdinGame", port: int = 9911) -> bool {
	sdk.title = title
	sdk.scene = "Main"
	sdk.language = "odin"
	sdk.tick = 1
	sdk.time_scale = 1.0
	sdk.fps = 60.0
	sdk.frame_time_ms = 16.6

	when ODIN_DEBUG {
		ep := net.Endpoint{
			address = net.IP4_Loopback,
			port    = port,
		}
		sock, err := net.listen_tcp(ep)
		if err != nil {
			return false
		}
		_ = net.set_blocking(sock, false)
		sdk.listen_sock = sock
		sdk.has_server = true
		return true
	} else {
		return true
	}
}

@(private)
free_owned_ui_values :: proc(sdk: ^Sdk) {
	for s in sdk.owned_ui_values {
		delete(s)
	}
	clear(&sdk.owned_ui_values)
}

destroy :: proc(sdk: ^Sdk) {
	when ODIN_DEBUG {
		if sdk.has_client {
			net.close(sdk.client_sock)
			sdk.has_client = false
		}
		if sdk.has_server {
			net.close(sdk.listen_sock)
			sdk.has_server = false
		}
		free_owned_ui_values(sdk)
		if sdk.owned_audio_json {
			delete(sdk.audio_json)
			sdk.owned_audio_json = false
		}
		delete(sdk.owned_ui_values)
		delete(sdk.rx_buf)
		delete(sdk.entities)
		delete(sdk.ui)
		delete(sdk.logs)
	}
}

begin_frame :: proc(sdk: ^Sdk, scene: string, tick: u64, sim_time_secs: f64) {
	sdk.scene = scene
	sdk.tick = tick
	sdk.sim_time_secs = sim_time_secs
	clear(&sdk.entities)
	clear(&sdk.ui)
	free_owned_ui_values(sdk)
}

register_entity :: proc(sdk: ^Sdk, e: Entity) {
	when ODIN_DEBUG {
		ent := e
		if len(ent.props_json) == 0 {
			ent.props_json = "{}"
		}
		append(&sdk.entities, ent)
	}
}

register_ui :: proc(sdk: ^Sdk, u: Ui_Node) {
	when ODIN_DEBUG {
		append(&sdk.ui, u)
	}
}

log_msg :: proc(sdk: ^Sdk, level, message: string) {
	when ODIN_DEBUG {
		append(&sdk.logs, Log_Entry{level = level, message = message})
	}
}

set_perf :: proc(sdk: ^Sdk, fps, frame_time_ms: f32) {
	sdk.fps = fps
	sdk.frame_time_ms = frame_time_ms
}

set_camera :: proc(sdk: ^Sdk, camera_json: string) {
	sdk.camera_json = camera_json
}

set_audio :: proc(sdk: ^Sdk, audio_json: string) {
	if sdk.owned_audio_json {
		delete(sdk.audio_json)
		sdk.owned_audio_json = false
	}
	sdk.audio_json = audio_json
}

is_paused :: proc(sdk: ^Sdk) -> bool {
	return sdk.paused
}

consume_step :: proc(sdk: ^Sdk) -> bool {
	if sdk.pending_steps == 0 {
		return false
	}
	sdk.pending_steps -= 1
	return true
}

@(private)
send_all_tcp :: proc(sock: net.TCP_Socket, data: []u8) -> bool {
	sent := 0
	waits := 0
	for sent < len(data) {
		n, err := net.send_tcp(sock, data[sent:])
		if err != nil {
			if (err == net.TCP_Send_Error.Would_Block || err == net.TCP_Send_Error.Timeout) && waits < 50 {
				time.sleep(time.Millisecond)
				waits += 1
				continue
			}
			return false
		}
		if n <= 0 {
			return false
		}
		sent += n
		waits = 0
	}
	return true
}

poll :: proc(sdk: ^Sdk) {
	when ODIN_DEBUG {
		if !sdk.has_server {
			return
		}
		if !sdk.has_client {
			client, _, err := net.accept_tcp(sdk.listen_sock)
			if err == nil {
				_ = net.set_blocking(client, false)
				sdk.client_sock = client
				sdk.has_client = true
				clear(&sdk.rx_buf)
			}
		}
		if !sdk.has_client {
			return
		}
		buf: [4096]u8
		for {
			n, err := net.recv_tcp(sdk.client_sock, buf[:])
			if err != nil {
				if err != net.TCP_Recv_Error.Would_Block && err != net.TCP_Recv_Error.Timeout {
					net.close(sdk.client_sock)
					sdk.has_client = false
					clear(&sdk.rx_buf)
					return
				}
				break
			}
			if n == 0 {
				net.close(sdk.client_sock)
				sdk.has_client = false
				clear(&sdk.rx_buf)
				return
			}
			append(&sdk.rx_buf, ..buf[:n])
			if len(sdk.rx_buf) > 1024 * 1024 {
				net.close(sdk.client_sock)
				sdk.has_client = false
				clear(&sdk.rx_buf)
				return
			}
		}

		for {
			nl := -1
			for i := 0; i < len(sdk.rx_buf); i += 1 {
				if sdk.rx_buf[i] == '\n' { nl = i; break }
			}
			if nl < 0 { break }
			trimmed := strings.trim_space(string(sdk.rx_buf[:nl]))
			if len(trimmed) > 0 {
				reply, drain_logs := handle_rpc_line(sdk, trimmed)
				ok := send_all_tcp(sdk.client_sock, transmute([]u8)reply)
				delete(reply)
				if !ok {
					net.close(sdk.client_sock)
					sdk.has_client = false
					clear(&sdk.rx_buf)
					return
				}
				if drain_logs {
					clear(&sdk.logs)
				}
			}
			rem := len(sdk.rx_buf) - (nl + 1)
			if rem > 0 {
				copy(sdk.rx_buf[:rem], sdk.rx_buf[nl + 1:])
			}
			resize(&sdk.rx_buf, rem)
		}
	}
}

@(private)
write_json_quoted :: proc(b: ^strings.Builder, s: string) {
	strings.write_byte(b, '"')
	for i := 0; i < len(s); i += 1 {
		c := s[i]
		switch c {
		case '"':  strings.write_string(b, "\\\"")
		case '\\': strings.write_string(b, "\\\\")
		case '\n': strings.write_string(b, "\\n")
		case '\r': strings.write_string(b, "\\r")
		case '\t': strings.write_string(b, "\\t")
		case:
			if c >= 0x20 {
				strings.write_byte(b, c)
			}
		}
	}
	strings.write_byte(b, '"')
}

@(private)
finite_f32 :: proc(v, fallback: f32) -> f32 {
	if math.is_nan(v) || math.is_inf(v) { return fallback }
	return v
}

@(private)
finite_f64 :: proc(v, fallback: f64) -> f64 {
	if math.is_nan(v) || math.is_inf(v) { return fallback }
	return v
}

@(private)
json_as_u64 :: proc(v: json.Value) -> u64 {
	if i, ok := v.(json.Integer); ok && i >= 0 { return u64(i) }
	if f, ok := v.(json.Float); ok && !math.is_nan(f) && !math.is_inf(f) && f >= 0 && f < 18446744073709551616.0 {
		return u64(f)
	}
	return 0
}

@(private)
json_as_f32 :: proc(v: json.Value) -> (f32, bool) {
	if f, ok := v.(json.Float); ok && !math.is_nan(f) && !math.is_inf(f) { return f32(f), true }
	if i, ok := v.(json.Integer); ok { return f32(i), true }
	return 0, false
}

@(private)
handle_rpc_line :: proc(sdk: ^Sdk, line: string) -> (string, bool) {
	val, err := json.parse_string(line)
	if err != nil {
		return strings.clone("{\"id\":0,\"error\":{\"code\":-32700,\"message\":\"invalid json\"}}\n"), false
	}
	defer json.destroy_value(val)

	obj, ok := val.(json.Object)
	if !ok {
		return strings.clone("{\"id\":0,\"error\":{\"code\":-32600,\"message\":\"expected json object\"}}\n"), false
	}
	req_id := u64(0)
	if id_v, has_id := obj["id"]; has_id { req_id = json_as_u64(id_v) }
	method := ""
	if m_v, has_m := obj["method"]; has_m {
		if s, is_s := m_v.(json.String); is_s { method = s }
	}
	params_obj: json.Object
	has_params := false
	if pv, okp := obj["params"]; okp {
		if po, is_po := pv.(json.Object); is_po {
			params_obj = po
			has_params = true
		}
	}

	b := strings.builder_make()
	drain_logs := false
	switch method {
	case "handshake":
		inp := sdk.on_send_input != nil ? "sdk" : "core_default"
		ren := sdk.on_capture_frame != nil ? "sdk" : "core_default"
		deep := sdk.on_capture_buffers != nil ? "true" : "false"
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"title\":", req_id)
		write_json_quoted(&b, sdk.title)
		lang := len(sdk.language) > 0 ? sdk.language : "odin"
		strings.write_string(&b, ",\"language\":")
		write_json_quoted(&b, lang)
		if len(sdk.framework) > 0 {
			strings.write_string(&b, ",\"framework\":")
			write_json_quoted(&b, sdk.framework)
		}
		if len(sdk.ui_middleware) > 0 {
			strings.write_string(&b, ",\"ui\":")
			write_json_quoted(&b, sdk.ui_middleware)
		}
		if len(sdk.hints) > 0 {
			strings.write_string(&b, ",\"hints\":{")
			hi := 0
			for k, v in sdk.hints {
				if hi > 0 { strings.write_byte(&b, ',') }
				write_json_quoted(&b, k)
				strings.write_byte(&b, ':')
				write_json_quoted(&b, v)
				hi += 1
			}
			strings.write_byte(&b, '}')
		}
		fmt.sbprintf(
			&b,
			",\"pid\":%d,\"capabilities\":{{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"%s\",\"renderer\":\"%s\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"deep_buffers\":%s,\"invoke\":true,\"single_step\":true}}}}}}\n",
			os.get_pid(), inp, ren, deep,
		)
	case "snapshot":
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"scene\":", req_id)
		write_json_quoted(&b, sdk.scene)
		fmt.sbprintf(
			&b,
			",\"clock\":{{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%v,\"time_scale\":%.3f}},\"perf\":{{\"fps\":%.2f,\"frame_time_ms\":%.2f}},\"entities\":[",
			sdk.tick, finite_f64(sdk.sim_time_secs, 0), sdk.paused, finite_f32(sdk.time_scale, 1.0),
			finite_f32(sdk.fps, 60.0), finite_f32(sdk.frame_time_ms, 16.6),
		)
		for e, i in sdk.entities {
			if i > 0 { strings.write_byte(&b, ',') }
			fmt.sbprintf(&b, "{{\"id\":%d,\"name\":", e.id)
			write_json_quoted(&b, e.name)
			strings.write_string(&b, ",\"kind\":")
			write_json_quoted(&b, e.kind)
			strings.write_string(&b, ",\"path\":")
			path_str := fmt.tprintf("/%s", e.name)
			write_json_quoted(&b, path_str)
			props := len(e.props_json) > 0 ? e.props_json : "{}"
			fmt.sbprintf(
				&b,
				",\"active\":true,\"in_frustum\":true,\"transform\":{{\"position\":{{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}}}},\"properties\":%s}}",
				finite_f32(e.x, 0), finite_f32(e.y, 0), finite_f32(e.z, 0), props,
			)
		}
		strings.write_string(&b, "],\"ui\":[")
		for u, i in sdk.ui {
			if i > 0 { strings.write_byte(&b, ',') }
			fmt.sbprintf(&b, "{{\"id\":%d,\"role\":", u.id)
			write_json_quoted(&b, u.role)
			strings.write_string(&b, ",\"name\":")
			write_json_quoted(&b, u.name)
			strings.write_string(&b, ",\"value\":")
			write_json_quoted(&b, u.value)
			fmt.sbprintf(
				&b,
				",\"rect\":{{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f}},\"states\":[\"%s\"%s],\"actions\":[\"click\",\"focus\",\"set_value\"]}}",
				finite_f32(u.rect.x, 0), finite_f32(u.rect.y, 0), finite_f32(u.rect.width, 0), finite_f32(u.rect.height, 0),
				u.visible ? "visible" : "offscreen",
				u.enabled ? ",\"enabled\"" : "",
			)
		}
		strings.write_string(&b, "],\"logs\":[")
		for l, i in sdk.logs {
			if i > 0 { strings.write_byte(&b, ',') }
			strings.write_string(&b, "{\"level\":")
			write_json_quoted(&b, l.level)
			strings.write_string(&b, ",\"message\":")
			write_json_quoted(&b, l.message)
			strings.write_byte(&b, '}')
		}
		drain_logs = true
		strings.write_byte(&b, ']')
		if len(sdk.camera_json) > 0 {
			strings.write_string(&b, ",\"camera\":")
			strings.write_string(&b, sdk.camera_json)
		}
		if len(sdk.audio_json) > 0 {
			strings.write_string(&b, ",\"audio\":")
			strings.write_string(&b, sdk.audio_json)
		}
		strings.write_string(&b, "}}\n")
	case "audio_set_muted":
		muted := false
		if has_params {
			if mv, okm := params_obj["muted"]; okm {
				if mb, okb := mv.(json.Boolean); okb { muted = bool(mb) }
			}
		}
		if sdk.on_audio_mute != nil { sdk.on_audio_mute(muted, sdk.user_data) }
		if sdk.owned_audio_json {
			delete(sdk.audio_json)
		}
		sdk.audio_json = fmt.aprintf(
			"{{\"active_sources\":[],\"silent\":%v,\"clipping\":false,\"muted\":%v,\"source\":\"sdk\"}}",
			muted, muted,
		)
		sdk.owned_audio_json = true
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"muted\":%v}}}}\n", req_id, muted)
	case "send_input":
		if sdk.on_send_input == nil {
			fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", req_id)
		} else {
			ev_str := "{}"
			ev_owned := false
			if has_params {
				if ev, oke := params_obj["event"]; oke {
					if eb, merr := json.marshal(ev); merr == nil {
						ev_str = string(eb)
						ev_owned = true
					}
				}
			}
			defer if ev_owned { delete(ev_str) }
			sdk.on_send_input(ev_str, sdk.user_data)
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"ok\":true}}}}\n", req_id)
		}
	case "audio_capture":
		dur := u64(500)
		if has_params {
			if v, okv := params_obj["duration_ms"]; okv { dur = json_as_u64(v) }
		}
		if sdk.on_audio_capture != nil {
			if payload, okc := sdk.on_audio_capture(dur, sdk.user_data); okc && len(payload) > 0 {
				fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, payload)
				break
			}
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", req_id)
	case "set_debug_draw":
		if sdk.on_set_debug_draw == nil {
			fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", req_id)
		} else {
			mode := "normal"
			if has_params {
				if v, okv := params_obj["mode"]; okv {
					if ms, oks := v.(json.String); oks { mode = string(ms) }
				}
			}
			sdk.on_set_debug_draw(mode, sdk.user_data)
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"ok\":true}}}}\n", req_id)
		}
	case "capture_buffers":
		kinds_str := "[]"
		kinds_owned := false
		if has_params {
			if kv, okk := params_obj["kinds"]; okk {
				if kb, merr := json.marshal(kv); merr == nil {
					kinds_str = string(kb)
					kinds_owned = true
				}
			}
		}
		defer if kinds_owned { delete(kinds_str) }
		if sdk.on_capture_buffers != nil {
			if payload, okc := sdk.on_capture_buffers(kinds_str, sdk.user_data); okc && len(payload) > 0 {
				fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, payload)
				break
			}
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", req_id)
	case "get_props":
		eid := u64(0)
		if has_params {
			if v, okv := params_obj["id"]; okv { eid = json_as_u64(v) }
		}
		props := "{}"
		for e in sdk.entities {
			if e.id == eid {
				if len(e.props_json) > 0 { props = e.props_json }
				break
			}
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, props)
	case "set_prop":
		if has_params && sdk.on_set_prop != nil {
			eid := u64(0)
			key := ""
			if v, okv := params_obj["id"]; okv { eid = json_as_u64(v) }
			if v, okv := params_obj["key"]; okv {
				if ks, okk := v.(json.String); okk { key = ks }
			}
			val_bytes, _ := json.marshal(params_obj["value"])
			defer delete(val_bytes)
			sdk.on_set_prop(eid, key, string(val_bytes), sdk.user_data)
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"ok\":true}}}}\n", req_id)
	case "ui_action":
		if has_params {
			uid := u64(0)
			op_name := "click"
			val_str := ""
			if v, okv := params_obj["id"]; okv { uid = json_as_u64(v) }
			if opv, oko := params_obj["op"]; oko {
				if opo, is_o := opv.(json.Object); is_o {
					if ov, has_o := opo["op"]; has_o {
						if os, is_s := ov.(json.String); is_s { op_name = os }
					}
					if vv, has_v := opo["value"]; has_v {
						if vs, is_s := vv.(json.String); is_s { val_str = vs }
					}
				}
			}
			if op_name == "set_value" {
				for &u in sdk.ui {
					if u.id == uid {
						cloned := strings.clone(val_str)
						append(&sdk.owned_ui_values, cloned)
						u.value = cloned
						break
					}
				}
			}
			if sdk.on_ui_action != nil {
				sdk.on_ui_action(uid, op_name, val_str, sdk.user_data)
			}
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"ok\":true}}}}\n", req_id)
	case "clock_op":
		if has_params {
			if opv, oko := params_obj["op"]; oko {
				if opo, is_o := opv.(json.Object); is_o {
					op_name := ""
					if ov, has_o := opo["op"]; has_o {
						if os, is_s := ov.(json.String); is_s { op_name = os }
					}
					switch op_name {
					case "pause": sdk.paused = true
					case "resume": sdk.paused = false
					case "step":
						raw_frames := u64(1)
						if fv, has_f := opo["frames"]; has_f {
							f := json_as_u64(fv)
							if f > 0 { raw_frames = f }
						}
						frames := raw_frames > u64(max(u32)) ? max(u32) : u32(raw_frames)
						if max(u32) - sdk.pending_steps < frames {
							sdk.pending_steps = max(u32)
						} else {
							sdk.pending_steps += frames
						}
						sdk.tick += u64(frames)
					case "time_scale":
						if sv, has_s := opo["scale"]; has_s {
							if sc, okf := json_as_f32(sv); okf {
								sdk.time_scale = sc
							}
						}
					}
				}
			}
		}
		fmt.sbprintf(
			&b,
			"{{\"id\":%d,\"result\":{{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%v,\"time_scale\":%.3f}}}}\n",
			req_id, sdk.tick, finite_f64(sdk.sim_time_secs, 0), sdk.paused, finite_f32(sdk.time_scale, 1.0),
		)
	case "invoke":
		tgt := ""
		mth := ""
		args_str := "[]"
		var_args_owned := false
		if has_params {
			if v, okv := params_obj["target"]; okv { if s, ok2 := v.(json.String); ok2 { tgt = s } }
			if v, okv := params_obj["method"]; okv { if s, ok2 := v.(json.String); ok2 { mth = s } }
			if av, oka := params_obj["args"]; oka {
				if ab, merr := json.marshal(av); merr == nil {
					args_str = string(ab)
					var_args_owned = true
				}
			}
		}
		defer if var_args_owned { delete(args_str) }
		if sdk.on_invoke != nil {
			res := sdk.on_invoke(tgt, mth, args_str, sdk.user_data)
			if len(res) == 0 { res = "null" }
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, res)
		} else {
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"invoked\":", req_id)
			write_json_quoted(&b, mth)
			strings.write_string(&b, ",\"target\":")
			write_json_quoted(&b, tgt)
			fmt.sbprintf(&b, ",\"args\":%s}}}}\n", args_str)
		}
	case "raycast":
		if sdk.on_raycast != nil {
			x := f32(0)
			y := f32(0)
			if has_params {
				if v, okv := params_obj["x"]; okv { if xf, okf := json_as_f32(v); okf { x = xf } }
				if v, okv := params_obj["y"]; okv { if yf, okf := json_as_f32(v); okf { y = yf } }
			}
			res := sdk.on_raycast(x, y, sdk.user_data)
			if len(res) == 0 { res = "[]" }
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, res)
		} else {
			fmt.sbprintf(&b, "{{\"id\":%d,\"result\":[]}}\n", req_id)
		}
	case "capture_frame":
		if sdk.on_capture_frame != nil {
			if payload, okc := sdk.on_capture_frame(sdk.user_data); okc && len(payload) > 0 {
				fmt.sbprintf(&b, "{{\"id\":%d,\"result\":%s}}\n", req_id, payload)
				return strings.to_string(b), false
			}
		}
		fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32000,\"message\":\"capture_frame unsupported\"}}}}\n", req_id)
	case:
		fmt.sbprintf(&b, "{{\"id\":%d,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", req_id)
	}
	return strings.to_string(b), drain_logs
}
