// farsite_game_sdk.odin — Engine-agnostic, zero-dependency Odin dev SDK binding for `farsite-game`.
//
// Uses only Odin core libraries (`core:net`, `core:fmt`, `core:strings`, `core:encoding/json`)
// over localhost TCP (`sdk://127.0.0.1:9911`). Compiles to no-ops unless `ODIN_DEBUG` is enabled.

package farsite_game_sdk

import "core:encoding/json"
import "core:fmt"
import "core:net"
import "core:strings"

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

Ui_Action_Proc :: #type proc(ui_id: u64, op: string, user_data: rawptr)

Sdk :: struct {
	title:         string,
	scene:         string,
	tick:          u64,
	sim_time_secs: f64,
	paused:        bool,
	time_scale:    f32,
	pending_steps: u32,
	fps:           f32,
	frame_time_ms: f32,
	listen_sock:   net.TCP_Socket,
	client_sock:   net.TCP_Socket,
	has_server:    bool,
	has_client:    bool,
	entities:      [dynamic]Entity,
	ui:            [dynamic]Ui_Node,
	logs:          [dynamic]Log_Entry,
	on_ui_action:  Ui_Action_Proc,
	user_data:     rawptr,
}

init :: proc(sdk: ^Sdk, title: string = "OdinGame", port: int = 9911) -> bool {
	sdk.title = title
	sdk.scene = "Main"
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
			}
		}
		if !sdk.has_client {
			return
		}
		buf: [4096]u8
		n, err := net.recv_tcp(sdk.client_sock, buf[:])
		if err != nil {
			if err != net.TCP_Recv_Error.Would_Block && err != net.TCP_Recv_Error.Timeout {
				net.close(sdk.client_sock)
				sdk.has_client = false
			}
			return
		}
		if n == 0 {
			net.close(sdk.client_sock)
			sdk.has_client = false
			return
		}
		text := string(buf[:n])
		for line in strings.split_lines_iterator(&text) {
			trimmed := strings.trim_space(line)
			if len(trimmed) == 0 {
				continue
			}
			reply := handle_rpc_line(sdk, trimmed)
			defer delete(reply)
			_, _ = net.send_tcp(sdk.client_sock, transmute([]u8)reply)
		}
	}
}

@(private)
handle_rpc_line :: proc(sdk: ^Sdk, line: string) -> string {
	val, err := json.parse_string(line)
	if err != nil {
		return strings.clone("{\"id\":0,\"error\":{\"code\":-32700,\"message\":\"invalid json\"}}\n")
	}
	defer json.destroy_value(val)

	obj, ok := val.(json.Object)
	if !ok {
		return strings.clone("{\"id\":0,\"result\":{\"ok\":false}}\n")
	}
	req_id := u64(0)
	if id_v, has_id := obj["id"]; has_id {
		if f, is_f := id_v.(json.Float); is_f {
			req_id = u64(f)
		} else if i, is_i := id_v.(json.Integer); is_i {
			req_id = u64(i)
		}
	}
	method := ""
	if m_v, has_m := obj["method"]; has_m {
		if s, is_s := m_v.(json.String); is_s {
			method = s
		}
	}

	b := strings.builder_make()
	switch method {
	case "handshake":
		fmt.sbprintf(
			&b,
			"{{\"id\":%d,\"result\":{{\"title\":\"%s\",\"capabilities\":{{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"core_default\",\"renderer\":\"core_default\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"single_step\":true}}}}}}\n",
			req_id, sdk.title,
		)
	case "snapshot":
		fmt.sbprintf(
			&b,
			"{{\"id\":%d,\"result\":{{\"scene\":\"%s\",\"clock\":{{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%v,\"time_scale\":%.3f}},\"perf\":{{\"fps\":%.2f,\"frame_time_ms\":%.2f}},\"entities\":[",
			req_id, sdk.scene, sdk.tick, sdk.sim_time_secs, sdk.paused, sdk.time_scale, sdk.fps, sdk.frame_time_ms,
		)
		for e, i in sdk.entities {
			if i > 0 { strings.write_byte(&b, ',') }
			fmt.sbprintf(
				&b,
				"{{\"id\":%d,\"name\":\"%s\",\"kind\":\"%s\",\"path\":\"/%s\",\"active\":true,\"in_frustum\":true,\"transform\":{{\"position\":{{\"x\":%.3f,\"y\":%.3f,\"z\":%.3f}}}},\"properties\":%s}}",
				e.id, e.name, e.kind, e.name, e.x, e.y, e.z, e.props_json,
			)
		}
		strings.write_string(&b, "],\"ui\":[")
		for u, i in sdk.ui {
			if i > 0 { strings.write_byte(&b, ',') }
			fmt.sbprintf(
				&b,
				"{{\"id\":%d,\"role\":\"%s\",\"name\":\"%s\",\"rect\":{{\"x\":%.1f,\"y\":%.1f,\"width\":%.1f,\"height\":%.1f}},\"states\":[\"%s\"%s],\"actions\":[\"click\",\"focus\"]}}",
				u.id, u.role, u.name, u.rect.x, u.rect.y, u.rect.width, u.rect.height,
				u.visible ? "visible" : "offscreen",
				u.enabled ? ",\"enabled\"" : "",
			)
		}
		strings.write_string(&b, "],\"logs\":[")
		for l, i in sdk.logs {
			if i > 0 { strings.write_byte(&b, ',') }
			fmt.sbprintf(&b, "{{\"level\":\"%s\",\"message\":\"%s\"}}", l.level, l.message)
		}
		clear(&sdk.logs)
		strings.write_string(&b, "]}}\n")
	case "clock_op":
		if strings.contains(line, "\"pause\"") { sdk.paused = true }
		else if strings.contains(line, "\"resume\"") { sdk.paused = false }
		else if strings.contains(line, "\"step\"") { sdk.pending_steps += 1; sdk.tick += 1 }
		fmt.sbprintf(
			&b,
			"{{\"id\":%d,\"result\":{{\"tick\":%d,\"sim_time_secs\":%.3f,\"paused\":%v,\"time_scale\":%.3f}}}}\n",
			req_id, sdk.tick, sdk.sim_time_secs, sdk.paused, sdk.time_scale,
		)
	case:
		fmt.sbprintf(&b, "{{\"id\":%d,\"result\":{{\"ok\":true}}}}\n", req_id)
	}
	return strings.to_string(b)
}
