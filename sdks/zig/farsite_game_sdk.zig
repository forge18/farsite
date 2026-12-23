//! farsite_game_sdk.zig — Engine-agnostic, zero-dependency Zig 0.16+ dev SDK binding for `farsite-game`.
//!
//! Uses only Zig stdlib (`std.Io.net`, `std.json`, `std.posix`) over localhost TCP (`sdk://127.0.0.1:9911`).
//! Non-blocking `poll()` never stalls the main game loop; compiles to zero-cost no-ops outside `.Debug`.

const std = @import("std");
const builtin = @import("builtin");

pub const Rect = struct {
    x: f32 = 0,
    y: f32 = 0,
    width: f32 = 0,
    height: f32 = 0,
};

pub const EntityEntry = struct {
    id: u64,
    name: []const u8,
    kind: []const u8,
    x: f32,
    y: f32,
    z: f32 = 0,
    props_json: []const u8 = "{}",
};

pub const UiEntry = struct {
    id: u64,
    role: []const u8,
    name: []const u8,
    value: ?[]const u8 = null,
    rect: Rect,
    visible: bool = true,
    enabled: bool = true,
};

pub const LogEntry = struct {
    level: []const u8,
    message: []const u8,
};

pub const UiActionCallback = *const fn (ui_id: u64, op: []const u8, value: ?[]const u8, ctx: ?*anyopaque) void;
pub const SetPropCallback = *const fn (entity_id: u64, key: []const u8, value_json: []const u8, ctx: ?*anyopaque) void;
pub const InvokeCallback = *const fn (target: []const u8, method: []const u8, args_json: []const u8, ctx: ?*anyopaque) []const u8;
pub const RaycastCallback = *const fn (x: f32, y: f32, ctx: ?*anyopaque) []const u8;
pub const CaptureFrameCallback = *const fn (ctx: ?*anyopaque) ?[]const u8;
pub const SendInputCallback = *const fn (event_json: []const u8, ctx: ?*anyopaque) void;
pub const AudioCaptureCallback = *const fn (duration_ms: u64, ctx: ?*anyopaque) ?[]const u8;
pub const AudioMuteCallback = *const fn (muted: bool, ctx: ?*anyopaque) void;
pub const SetDebugDrawCallback = *const fn (mode: []const u8, ctx: ?*anyopaque) void;
pub const CaptureBuffersCallback = *const fn (kinds_json: []const u8, ctx: ?*anyopaque) ?[]const u8;

pub const Sdk = struct {
    allocator: std.mem.Allocator,
    io: std.Io,
    title: []const u8,
    scene: []const u8 = "Main",
    tick: u64 = 1,
    sim_time_secs: f64 = 0,
    paused: bool = false,
    time_scale: f32 = 1.0,
    pending_steps: u32 = 0,
    fps: f32 = 60.0,
    frame_time_ms: f32 = 16.6,
    camera_json: ?[]const u8 = null,
    audio_json: ?[]const u8 = null,
    audio_muted: bool = false,
    language: []const u8 = "zig",
    framework: ?[]const u8 = null,
    ui_middleware: ?[]const u8 = null,
    server: ?std.Io.net.Server = null,
    client_fd: ?std.Io.net.Socket.Handle = null,
    rx_buf: std.ArrayListUnmanaged(u8) = .empty,
    entities: std.ArrayListUnmanaged(EntityEntry) = .empty,
    ui: std.ArrayListUnmanaged(UiEntry) = .empty,
    logs: std.ArrayListUnmanaged(LogEntry) = .empty,
    ui_cb: ?UiActionCallback = null,
    prop_cb: ?SetPropCallback = null,
    invoke_cb: ?InvokeCallback = null,
    raycast_cb: ?RaycastCallback = null,
    capture_cb: ?CaptureFrameCallback = null,
    input_cb: ?SendInputCallback = null,
    audio_capture_cb: ?AudioCaptureCallback = null,
    audio_mute_cb: ?AudioMuteCallback = null,
    debug_draw_cb: ?SetDebugDrawCallback = null,
    capture_buffers_cb: ?CaptureBuffersCallback = null,
    cb_ctx: ?*anyopaque = null,

    pub fn init(allocator: std.mem.Allocator, io: std.Io, title: []const u8, port: u16) !Sdk {
        var self = Sdk{ .allocator = allocator, .io = io, .title = title };
        if (builtin.mode == .Debug) {
            const addr = try std.Io.net.IpAddress.parseIp4("127.0.0.1", port);
            const srv = try addr.listen(io, .{ .reuse_address = true });
            setNonBlocking(srv.socket.handle);
            self.server = srv;
        }
        return self;
    }

    pub fn deinit(self: *Sdk) void {
        if (self.client_fd) |fd| closeHandle(fd);
        if (self.server) |*s| s.deinit(self.io);
        self.rx_buf.deinit(self.allocator);
        self.entities.deinit(self.allocator);
        self.ui.deinit(self.allocator);
        self.logs.deinit(self.allocator);
    }

    pub fn beginFrame(self: *Sdk, scene: []const u8, tick: u64, sim_time_secs: f64) void {
        self.scene = scene;
        self.tick = tick;
        self.sim_time_secs = sim_time_secs;
        self.entities.clearRetainingCapacity();
        self.ui.clearRetainingCapacity();
    }

    pub fn registerEntity(self: *Sdk, entry: EntityEntry) !void {
        if (builtin.mode != .Debug) return;
        var ent = entry;
        if (ent.props_json.len == 0) ent.props_json = "{}";
        try self.entities.append(self.allocator, ent);
    }

    pub fn registerUi(self: *Sdk, entry: UiEntry) !void {
        if (builtin.mode != .Debug) return;
        try self.ui.append(self.allocator, entry);
    }

    pub fn log(self: *Sdk, level: []const u8, message: []const u8) !void {
        if (builtin.mode != .Debug) return;
        try self.logs.append(self.allocator, .{ .level = level, .message = message });
    }

    pub fn setPerf(self: *Sdk, fps: f32, frame_time_ms: f32) void {
        self.fps = fps;
        self.frame_time_ms = frame_time_ms;
    }

    pub fn setCamera(self: *Sdk, camera_json: ?[]const u8) void {
        self.camera_json = camera_json;
    }

    pub fn setAudio(self: *Sdk, audio_json: ?[]const u8) void {
        self.audio_json = audio_json;
    }

    pub fn isPaused(self: *const Sdk) bool {
        return self.paused;
    }

    pub fn consumeStep(self: *Sdk) bool {
        if (self.pending_steps == 0) return false;
        self.pending_steps -= 1;
        return true;
    }

    /// Non-blocking accept + buffered line read + JSON-RPC dispatch for the main game loop.
    pub fn poll(self: *Sdk) void {
        if (builtin.mode != .Debug) return;
        const srv = self.server orelse return;
        if (self.client_fd == null) {
            if (nonBlockingAccept(srv.socket.handle)) |fd| {
                setNonBlocking(fd);
                self.client_fd = fd;
                self.rx_buf.clearRetainingCapacity();
            } else |_| return;
        }
        const fd = self.client_fd orelse return;
        var chunk: [4096]u8 = undefined;
        while (true) {
            const n = nonBlockingRead(fd, &chunk) catch |err| {
                if (err == error.WouldBlock) break;
                closeHandle(fd);
                self.client_fd = null;
                self.rx_buf.clearRetainingCapacity();
                return;
            };
            if (n == 0) {
                closeHandle(fd);
                self.client_fd = null;
                self.rx_buf.clearRetainingCapacity();
                return;
            }
            self.rx_buf.appendSlice(self.allocator, chunk[0..n]) catch {
                closeHandle(fd);
                self.client_fd = null;
                self.rx_buf.clearRetainingCapacity();
                return;
            };
            if (self.rx_buf.items.len > 1024 * 1024) {
                closeHandle(fd);
                self.client_fd = null;
                self.rx_buf.clearRetainingCapacity();
                return;
            }
        }

        while (std.mem.indexOfScalar(u8, self.rx_buf.items, '\n')) |nl| {
            const line = std.mem.trim(u8, self.rx_buf.items[0..nl], " \r\t");
            if (line.len > 0) {
                var reply_buf: std.Io.Writer.Allocating = .init(self.allocator);
                defer reply_buf.deinit();
                const drain_logs = self.handleRequestLineInternal(line, &reply_buf.writer) catch {
                    closeHandle(fd);
                    self.client_fd = null;
                    self.rx_buf.clearRetainingCapacity();
                    return;
                };
                if (!writeAllNonBlocking(fd, reply_buf.written())) {
                    closeHandle(fd);
                    self.client_fd = null;
                    self.rx_buf.clearRetainingCapacity();
                    return;
                }
                if (drain_logs) self.logs.clearRetainingCapacity();
            }
            const remaining = self.rx_buf.items.len - (nl + 1);
            if (remaining > 0) {
                std.mem.copyForwards(u8, self.rx_buf.items[0..remaining], self.rx_buf.items[nl + 1 ..]);
            }
            self.rx_buf.items.len = remaining;
        }
    }

    /// Process one incoming JSON-RPC request line into `writer`.
    pub fn handleRequestLine(self: *Sdk, line: []const u8, writer: *std.Io.Writer) !void {
        const drain_logs = try self.handleRequestLineInternal(line, writer);
        if (drain_logs) self.logs.clearRetainingCapacity();
    }

    fn handleRequestLineInternal(self: *Sdk, line: []const u8, writer: *std.Io.Writer) !bool {
        const parsed = std.json.parseFromSlice(std.json.Value, self.allocator, line, .{}) catch {
            try writer.writeAll("{\"id\":0,\"error\":{\"code\":-32700,\"message\":\"invalid json\"}}\n");
            return false;
        };
        defer parsed.deinit();

        const obj = switch (parsed.value) {
            .object => |o| o,
            else => {
                try writer.writeAll("{\"id\":0,\"error\":{\"code\":-32600,\"message\":\"expected json object\"}}\n");
                return false;
            },
        };
        const req_id: u64 = jsonU64(obj.get("id"), 0);
        const method = jsonStr(obj.get("method"), "");
        const params_opt = jsonObj(obj.get("params"));

        if (std.mem.eql(u8, method, "handshake")) {
            try writer.print("{{\"id\":{d},\"result\":{{\"title\":", .{req_id});
            try writeJsonString(writer, self.title);
            try writer.writeAll(",\"language\":");
            try writeJsonString(writer, self.language);
            if (self.framework) |fw| {
                try writer.writeAll(",\"framework\":");
                try writeJsonString(writer, fw);
            }
            if (self.ui_middleware) |ui_m| {
                try writer.writeAll(",\"ui\":");
                try writeJsonString(writer, ui_m);
            }
            const inp: []const u8 = if (self.input_cb != null) "sdk" else "core_default";
            const ren: []const u8 = if (self.capture_cb != null) "sdk" else "core_default";
            const deep: []const u8 = if (self.capture_buffers_cb != null) "true" else "false";
            try writer.print(
                ",\"pid\":{d},\"capabilities\":{{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"{s}\",\"renderer\":\"{s}\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"deep_buffers\":{s},\"invoke\":true,\"single_step\":true}}}}}}\n",
                .{ currentPid(), inp, ren, deep },
            );
            return false;
        }
        if (std.mem.eql(u8, method, "snapshot")) {
            try writer.print("{{\"id\":{d},\"result\":{{\"scene\":", .{req_id});
            try writeJsonString(writer, self.scene);
            try writer.print(
                ",\"clock\":{{\"tick\":{d},\"sim_time_secs\":{d:.3},\"paused\":{},\"time_scale\":{d:.3}}},\"perf\":{{\"fps\":{d:.2},\"frame_time_ms\":{d:.2}}},\"entities\":[",
                .{
                    self.tick,
                    finiteF64(self.sim_time_secs, 0),
                    self.paused,
                    finiteF32(self.time_scale, 1.0),
                    finiteF32(self.fps, 60.0),
                    finiteF32(self.frame_time_ms, 16.6),
                },
            );
            for (self.entities.items, 0..) |e, i| {
                if (i > 0) try writer.writeByte(',');
                const props = if (e.props_json.len > 0) e.props_json else "{}";
                try writer.print("{{\"id\":{d},\"name\":", .{e.id});
                try writeJsonString(writer, e.name);
                try writer.writeAll(",\"kind\":");
                try writeJsonString(writer, e.kind);
                try writer.writeAll(",\"path\":\"/");
                try writeJsonEscapedInner(writer, e.name);
                try writer.print(
                    "\",\"active\":true,\"in_frustum\":true,\"transform\":{{\"position\":{{\"x\":{d:.3},\"y\":{d:.3},\"z\":{d:.3}}}}},\"properties\":{s}}}",
                    .{ finiteF32(e.x, 0), finiteF32(e.y, 0), finiteF32(e.z, 0), props },
                );
            }
            try writer.writeAll("],\"ui\":[");
            for (self.ui.items, 0..) |u, i| {
                if (i > 0) try writer.writeByte(',');
                try writer.print("{{\"id\":{d},\"role\":", .{u.id});
                try writeJsonString(writer, u.role);
                try writer.writeAll(",\"name\":");
                try writeJsonString(writer, u.name);
                if (u.value) |val| {
                    try writer.writeAll(",\"value\":");
                    try writeJsonString(writer, val);
                }
                try writer.print(
                    ",\"rect\":{{\"x\":{d:.1},\"y\":{d:.1},\"width\":{d:.1},\"height\":{d:.1}}},\"states\":[\"{s}\"{s}],\"actions\":[\"click\",\"focus\",\"set_value\"]}}",
                    .{
                        finiteF32(u.rect.x, 0),
                        finiteF32(u.rect.y, 0),
                        finiteF32(u.rect.width, 0),
                        finiteF32(u.rect.height, 0),
                        if (u.visible) "visible" else "offscreen",
                        if (u.enabled) ",\"enabled\"" else "",
                    },
                );
            }
            try writer.writeAll("],\"logs\":[");
            for (self.logs.items, 0..) |l, i| {
                if (i > 0) try writer.writeByte(',');
                try writer.writeAll("{\"level\":");
                try writeJsonString(writer, l.level);
                try writer.writeAll(",\"message\":");
                try writeJsonString(writer, l.message);
                try writer.writeByte('}');
            }
            try writer.writeByte(']');
            if (self.camera_json) |cj| {
                if (cj.len > 0) {
                    try writer.writeAll(",\"camera\":");
                    try writer.writeAll(cj);
                }
            }
            if (self.audio_json) |aj| {
                if (aj.len > 0) {
                    try writer.writeAll(",\"audio\":");
                    try writer.writeAll(aj);
                }
            }
            try writer.writeAll("}}\n");
            return true;
        }
        if (std.mem.eql(u8, method, "audio_set_muted")) {
            var muted = false;
            if (params_opt) |p| {
                if (p.get("muted")) |mv| {
                    muted = switch (mv) {
                        .bool => |b| b,
                        else => false,
                    };
                }
            }
            self.audio_muted = muted;
            if (self.audio_mute_cb) |cb| cb(muted, self.cb_ctx);
            self.audio_json = if (muted)
                "{\"active_sources\":[],\"silent\":true,\"clipping\":false,\"muted\":true,\"source\":\"sdk\"}"
            else
                "{\"active_sources\":[],\"silent\":false,\"clipping\":false,\"muted\":false,\"source\":\"sdk\"}";
            try writer.print("{{\"id\":{d},\"result\":{{\"muted\":{}}}}}\n", .{ req_id, muted });
            return false;
        }
        if (std.mem.eql(u8, method, "send_input")) {
            const cb = self.input_cb orelse {
                try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", .{req_id});
                return false;
            };
            var ev_alloc: std.Io.Writer.Allocating = .init(self.allocator);
            defer ev_alloc.deinit();
            if (params_opt) |p| {
                if (p.get("event")) |ev| {
                    try ev_alloc.writer.print("{f}", .{std.json.fmt(ev, .{})});
                } else {
                    try ev_alloc.writer.writeAll("{}");
                }
            } else {
                try ev_alloc.writer.writeAll("{}");
            }
            cb(ev_alloc.written(), self.cb_ctx);
            try writer.print("{{\"id\":{d},\"result\":{{\"ok\":true}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "audio_capture")) {
            const dur: u64 = if (params_opt) |p| jsonU64(p.get("duration_ms"), 500) else 500;
            if (self.audio_capture_cb) |cb| {
                if (cb(dur, self.cb_ctx)) |payload| {
                    try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, payload });
                    return false;
                }
            }
            try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "set_debug_draw")) {
            const cb = self.debug_draw_cb orelse {
                try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", .{req_id});
                return false;
            };
            const mode = if (params_opt) |p| jsonStr(p.get("mode"), "normal") else "normal";
            cb(mode, self.cb_ctx);
            try writer.print("{{\"id\":{d},\"result\":{{\"ok\":true}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "capture_buffers")) {
            var kinds_alloc: std.Io.Writer.Allocating = .init(self.allocator);
            defer kinds_alloc.deinit();
            if (params_opt) |p| {
                if (p.get("kinds")) |kv| {
                    try kinds_alloc.writer.print("{f}", .{std.json.fmt(kv, .{})});
                } else {
                    try kinds_alloc.writer.writeAll("[]");
                }
            } else {
                try kinds_alloc.writer.writeAll("[]");
            }
            if (self.capture_buffers_cb) |cb| {
                if (cb(kinds_alloc.written(), self.cb_ctx)) |payload| {
                    try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, payload });
                    return false;
                }
            }
            try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "get_props")) {
            const target_id: u64 = if (params_opt) |p| jsonU64(p.get("id"), 0) else 0;
            for (self.entities.items) |e| {
                if (e.id == target_id) {
                    const props = if (e.props_json.len > 0) e.props_json else "{}";
                    try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, props });
                    return false;
                }
            }
            try writer.print("{{\"id\":{d},\"result\":{{}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "set_prop")) {
            if (params_opt) |p| {
                const eid: u64 = jsonU64(p.get("id"), 0);
                const key = jsonStr(p.get("key"), "");
                if (self.prop_cb) |cb| {
                    var val_alloc: std.Io.Writer.Allocating = .init(self.allocator);
                    defer val_alloc.deinit();
                    if (p.get("value")) |v| {
                        try val_alloc.writer.print("{f}", .{std.json.fmt(v, .{})});
                    } else {
                        try val_alloc.writer.writeAll("null");
                    }
                    cb(eid, key, val_alloc.written(), self.cb_ctx);
                }
            }
            try writer.print("{{\"id\":{d},\"result\":{{\"ok\":true}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "clock_op")) {
            if (params_opt) |p| {
                if (jsonObj(p.get("op"))) |op_obj| {
                    const op_name = jsonStr(op_obj.get("op"), "");
                    if (std.mem.eql(u8, op_name, "pause")) self.paused = true
                    else if (std.mem.eql(u8, op_name, "resume")) self.paused = false
                    else if (std.mem.eql(u8, op_name, "step")) {
                        const frames_u64 = @max(@as(u64, 1), jsonU64(op_obj.get("frames"), 1));
                        const frames: u32 = @intCast(@min(frames_u64, std.math.maxInt(u32)));
                        self.pending_steps +|= frames;
                        self.tick +|= frames;
                    } else if (std.mem.eql(u8, op_name, "time_scale")) {
                        const sc = jsonF32(op_obj.get("scale"), self.time_scale);
                        if (std.math.isFinite(sc)) self.time_scale = sc;
                    }
                }
            }
            try writer.print(
                "{{\"id\":{d},\"result\":{{\"tick\":{d},\"sim_time_secs\":{d:.3},\"paused\":{},\"time_scale\":{d:.3}}}}}\n",
                .{ req_id, self.tick, finiteF64(self.sim_time_secs, 0), self.paused, finiteF32(self.time_scale, 1.0) },
            );
            return false;
        }
        if (std.mem.eql(u8, method, "ui_action")) {
            if (params_opt) |p| {
                const ui_id: u64 = jsonU64(p.get("id"), 0);
                var op_name: []const u8 = "click";
                var op_val: ?[]const u8 = null;
                if (jsonObj(p.get("op"))) |op_obj| {
                    op_name = jsonStr(op_obj.get("op"), "click");
                    if (op_obj.get("value")) |v| {
                        op_val = switch (v) {
                            .string => |s| s,
                            else => null,
                        };
                    }
                }
                if (self.ui_cb) |cb| cb(ui_id, op_name, op_val, self.cb_ctx);
            }
            try writer.print("{{\"id\":{d},\"result\":{{\"ok\":true}}}}\n", .{req_id});
            return false;
        }
        if (std.mem.eql(u8, method, "invoke")) {
            const target = if (params_opt) |p| jsonStr(p.get("target"), "") else "";
            const imethod = if (params_opt) |p| jsonStr(p.get("method"), "") else "";
            var args_alloc: std.Io.Writer.Allocating = .init(self.allocator);
            defer args_alloc.deinit();
            if (params_opt) |p| {
                if (p.get("args")) |av| {
                    try args_alloc.writer.print("{f}", .{std.json.fmt(av, .{})});
                } else {
                    try args_alloc.writer.writeAll("[]");
                }
            } else {
                try args_alloc.writer.writeAll("[]");
            }
            if (self.invoke_cb) |cb| {
                const raw_out = cb(target, imethod, args_alloc.written(), self.cb_ctx);
                const out = if (raw_out.len > 0) raw_out else "null";
                try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, out });
            } else {
                try writer.print("{{\"id\":{d},\"result\":{{\"invoked\":", .{req_id});
                try writeJsonString(writer, imethod);
                try writer.writeAll(",\"target\":");
                try writeJsonString(writer, target);
                try writer.print(",\"args\":{s}}}}}\n", .{args_alloc.written()});
            }
            return false;
        }
        if (std.mem.eql(u8, method, "raycast")) {
            if (self.raycast_cb) |cb| {
                const rx = finiteF32(if (params_opt) |p| jsonF32(p.get("x"), 0) else 0, 0);
                const ry = finiteF32(if (params_opt) |p| jsonF32(p.get("y"), 0) else 0, 0);
                const raw_hits = cb(rx, ry, self.cb_ctx);
                const hits = if (raw_hits.len > 0) raw_hits else "[]";
                try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, hits });
            } else {
                try writer.print("{{\"id\":{d},\"result\":[]}}\n", .{req_id});
            }
            return false;
        }
        if (std.mem.eql(u8, method, "capture_frame")) {
            if (self.capture_cb) |cb| {
                if (cb(self.cb_ctx)) |payload| {
                    if (payload.len > 0) {
                        try writer.print("{{\"id\":{d},\"result\":{s}}}\n", .{ req_id, payload });
                        return false;
                    }
                }
            }
            try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32000,\"message\":\"capture_frame unsupported\"}}}}\n", .{req_id});
            return false;
        }
        try writer.print("{{\"id\":{d},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n", .{req_id});
        return false;
    }
};

fn currentPid() u32 {
    if (builtin.os.tag == .windows) {
        return std.os.windows.GetCurrentProcessId();
    }
    return @intCast(std.posix.system.getpid());
}

fn closeHandle(handle: std.Io.net.Socket.Handle) void {
    if (builtin.os.tag == .windows) {
        _ = std.os.windows.ws2_32.closesocket(handle);
    } else {
        _ = std.posix.system.close(handle);
    }
}

fn nonBlockingAccept(listen_handle: std.Io.net.Socket.Handle) !std.Io.net.Socket.Handle {
    if (builtin.os.tag == .windows) {
        const ws2 = std.os.windows.ws2_32;
        const fd = ws2.accept(listen_handle, null, null);
        if (fd == ws2.INVALID_SOCKET) {
            if (ws2.WSAGetLastError() == .WSAEWOULDBLOCK) return error.WouldBlock;
            return error.ConnectionResetByPeer;
        }
        return fd;
    }
    const rc = std.posix.system.accept(listen_handle, null, null);
    return switch (std.posix.errno(rc)) {
        .SUCCESS => @intCast(rc),
        .AGAIN => error.WouldBlock,
        else => error.ConnectionResetByPeer,
    };
}

fn setNonBlocking(handle: std.Io.net.Socket.Handle) void {
    if (builtin.os.tag == .windows) {
        const ws2 = std.os.windows.ws2_32;
        var mode: ws2.u_long = 1;
        _ = ws2.ioctlsocket(handle, ws2.FIONBIO, &mode);
        return;
    }
    const rc = std.posix.system.fcntl(handle, std.posix.F.GETFL, @as(usize, 0));
    if (std.posix.errno(rc) != .SUCCESS) return;
    const flags: usize = @intCast(rc);
    const nonblock: usize = @as(u32, @bitCast(std.posix.O{ .NONBLOCK = true }));
    _ = std.posix.system.fcntl(handle, std.posix.F.SETFL, flags | nonblock);
}

fn nonBlockingRead(handle: std.Io.net.Socket.Handle, buf: []u8) !usize {
    if (builtin.os.tag == .windows) {
        const ws2 = std.os.windows.ws2_32;
        const rc = ws2.recv(handle, buf.ptr, @intCast(buf.len), 0);
        if (rc == ws2.SOCKET_ERROR) {
            if (ws2.WSAGetLastError() == .WSAEWOULDBLOCK) return error.WouldBlock;
            return error.ConnectionResetByPeer;
        }
        return @intCast(rc);
    }
    const rc = std.posix.system.read(handle, buf.ptr, buf.len);
    return switch (std.posix.errno(rc)) {
        .SUCCESS => @intCast(rc),
        .AGAIN => error.WouldBlock,
        else => error.ConnectionResetByPeer,
    };
}

fn writeAllNonBlocking(handle: std.Io.net.Socket.Handle, data: []const u8) bool {
    var sent: usize = 0;
    var waits: usize = 0;
    while (sent < data.len) {
        if (builtin.os.tag == .windows) {
            const ws2 = std.os.windows.ws2_32;
            const rc = ws2.send(handle, data[sent..].ptr, @intCast(data.len - sent), 0);
            if (rc > 0) {
                sent += @intCast(rc);
                waits = 0;
            } else if (rc == ws2.SOCKET_ERROR and ws2.WSAGetLastError() == .WSAEWOULDBLOCK and waits < 5) {
                var pfd = [_]ws2.pollfd{.{ .fd = handle, .events = ws2.POLL.OUT, .revents = 0 }};
                if (ws2.WSAPoll(&pfd, 1, 10) <= 0) return false;
                waits += 1;
            } else {
                return false;
            }
        } else {
            const rc = std.posix.system.write(handle, data[sent..].ptr, data.len - sent);
            switch (std.posix.errno(rc)) {
                .SUCCESS => {
                    const n: usize = @intCast(rc);
                    if (n == 0) return false;
                    sent += n;
                    waits = 0;
                },
                .AGAIN => {
                    if (waits >= 5) return false;
                    var pfd = [_]std.posix.pollfd{.{ .fd = handle, .events = std.posix.POLL.OUT, .revents = 0 }};
                    if (std.posix.system.poll(&pfd, 1, 10) <= 0) return false;
                    waits += 1;
                },
                else => return false,
            }
        }
    }
    return true;
}

fn finiteF32(v: f32, fallback: f32) f32 {
    return if (std.math.isFinite(v)) v else fallback;
}

fn finiteF64(v: f64, fallback: f64) f64 {
    return if (std.math.isFinite(v)) v else fallback;
}

fn jsonObj(v: ?std.json.Value) ?std.json.ObjectMap {
    const val = v orelse return null;
    return switch (val) {
        .object => |o| o,
        else => null,
    };
}

fn jsonStr(v: ?std.json.Value, fallback: []const u8) []const u8 {
    const val = v orelse return fallback;
    return switch (val) {
        .string => |s| s,
        else => fallback,
    };
}

fn jsonU64(v: ?std.json.Value, fallback: u64) u64 {
    const val = v orelse return fallback;
    return switch (val) {
        .integer => |i| if (i >= 0) @intCast(i) else fallback,
        .float => |f| if (std.math.isFinite(f) and f >= 0 and f < 18446744073709551616.0) @intFromFloat(f) else fallback,
        .number_string => |s| std.fmt.parseInt(u64, s, 10) catch fallback,
        else => fallback,
    };
}

fn jsonF32(v: ?std.json.Value, fallback: f32) f32 {
    const val = v orelse return fallback;
    return switch (val) {
        .float => |f| if (std.math.isFinite(f)) @floatCast(f) else fallback,
        .integer => |i| @floatFromInt(i),
        else => fallback,
    };
}

fn writeJsonString(writer: *std.Io.Writer, s: []const u8) !void {
    try writer.writeByte('"');
    try writeJsonEscapedInner(writer, s);
    try writer.writeByte('"');
}

fn writeJsonEscapedInner(writer: *std.Io.Writer, s: []const u8) !void {
    for (s) |c| {
        switch (c) {
            '"' => try writer.writeAll("\\\""),
            '\\' => try writer.writeAll("\\\\"),
            '\n' => try writer.writeAll("\\n"),
            '\r' => try writer.writeAll("\\r"),
            '\t' => try writer.writeAll("\\t"),
            else => if (c >= 0x20) try writer.writeByte(c),
        }
    }
}
