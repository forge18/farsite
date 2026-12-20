//! farsite_game_sdk.zig — Engine-agnostic, zero-dependency Zig dev SDK binding for `farsite-game`.
//!
//! Uses only `std.net` and `std.json` over localhost TCP (`sdk://127.0.0.1:9911`).
//! Compiles to zero-cost no-ops outside debug builds (`builtin.mode == .Debug`) unless
//! `force_enable` is set.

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

pub const UiActionCallback = *const fn (ui_id: u64, op: []const u8, ctx: ?*anyopaque) void;

pub const Sdk = struct {
    allocator: std.mem.Allocator,
    title: []const u8,
    scene: []const u8 = "Main",
    tick: u64 = 1,
    sim_time_secs: f64 = 0,
    paused: bool = false,
    time_scale: f32 = 1.0,
    pending_steps: u32 = 0,
    fps: f32 = 60.0,
    frame_time_ms: f32 = 16.6,
    server: ?std.net.Server = null,
    client: ?std.net.Stream = null,
    entities: std.ArrayListUnmanaged(EntityEntry) = .{},
    ui: std.ArrayListUnmanaged(UiEntry) = .{},
    logs: std.ArrayListUnmanaged(LogEntry) = .{},
    ui_cb: ?UiActionCallback = null,
    ui_ctx: ?*anyopaque = null,

    pub fn init(allocator: std.mem.Allocator, title: []const u8, port: u16) !Sdk {
        var self = Sdk{ .allocator = allocator, .title = title };
        if (builtin.mode == .Debug) {
            const addr = try std.net.Address.parseIp4("127.0.0.1", port);
            self.server = try addr.listen(.{ .reuse_address = true });
        }
        return self;
    }

    pub fn deinit(self: *Sdk) void {
        if (self.client) |c| c.close();
        if (self.server) |*s| s.deinit();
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
        try self.entities.append(self.allocator, entry);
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

    pub fn isPaused(self: *const Sdk) bool {
        return self.paused;
    }

    pub fn consumeStep(self: *Sdk) bool {
        if (self.pending_steps == 0) return false;
        self.pending_steps -= 1;
        return true;
    }

    /// Process one incoming JSON-RPC request line on an accepted dev client.
    pub fn handleRequestLine(self: *Sdk, line: []const u8, writer: anytype) !void {
        const parsed = std.json.parseFromSlice(std.json.Value, self.allocator, line, .{}) catch {
            try writer.writeAll("{\"id\":0,\"error\":{\"code\":-32700,\"message\":\"invalid json\"}}\n");
            return;
        };
        defer parsed.deinit();

        const obj = parsed.value.object;
        const req_id: i64 = if (obj.get("id")) |v| v.integer else 0;
        const method = if (obj.get("method")) |v| v.string else "";

        if (std.mem.eql(u8, method, "handshake")) {
            try writer.print(
                "{{\"id\":{d},\"result\":{{\"title\":\"{s}\",\"capabilities\":{{\"lifecycle\":\"sdk\",\"scene\":\"sdk\",\"ui\":\"sdk\",\"input\":\"core_default\",\"renderer\":\"core_default\",\"clock\":\"sdk\",\"telemetry\":\"sdk\",\"single_step\":true}}}}}}\n",
                .{ req_id, self.title },
            );
            return;
        }
        if (std.mem.eql(u8, method, "snapshot")) {
            try writer.print(
                "{{\"id\":{d},\"result\":{{\"scene\":\"{s}\",\"clock\":{{\"tick\":{d},\"sim_time_secs\":{d:.3},\"paused\":{},\"time_scale\":{d:.3}}},\"perf\":{{\"fps\":{d:.2},\"frame_time_ms\":{d:.2}}},\"entities\":[",
                .{ req_id, self.scene, self.tick, self.sim_time_secs, self.paused, self.time_scale, self.fps, self.frame_time_ms },
            );
            for (self.entities.items, 0..) |e, i| {
                if (i > 0) try writer.writeByte(',');
                try writer.print(
                    "{{\"id\":{d},\"name\":\"{s}\",\"kind\":\"{s}\",\"path\":\"/{s}\",\"active\":true,\"in_frustum\":true,\"transform\":{{\"position\":{{\"x\":{d:.3},\"y\":{d:.3},\"z\":{d:.3}}}}},\"properties\":{s}}}",
                    .{ e.id, e.name, e.kind, e.name, e.x, e.y, e.z, e.props_json },
                );
            }
            try writer.writeAll("],\"ui\":[");
            for (self.ui.items, 0..) |u, i| {
                if (i > 0) try writer.writeByte(',');
                try writer.print(
                    "{{\"id\":{d},\"role\":\"{s}\",\"name\":\"{s}\",\"rect\":{{\"x\":{d:.1},\"y\":{d:.1},\"width\":{d:.1},\"height\":{d:.1}}},\"states\":[\"{s}\"{s}],\"actions\":[\"click\",\"focus\"]}}",
                    .{ u.id, u.role, u.name, u.rect.x, u.rect.y, u.rect.width, u.rect.height, if (u.visible) "visible" else "offscreen", if (u.enabled) ",\"enabled\"" else "" },
                );
            }
            try writer.writeAll("],\"logs\":[");
            for (self.logs.items, 0..) |l, i| {
                if (i > 0) try writer.writeByte(',');
                try writer.print("{{\"level\":\"{s}\",\"message\":\"{s}\"}}", .{ l.level, l.message });
            }
            self.logs.clearRetainingCapacity();
            try writer.writeAll("]}}\n");
            return;
        }
        if (std.mem.eql(u8, method, "clock_op")) {
            if (obj.get("params")) |p| {
                if (p.object.get("op")) |op_obj| {
                    const op_name = if (op_obj.object.get("op")) |o| o.string else "";
                    if (std.mem.eql(u8, op_name, "pause")) self.paused = true
                    else if (std.mem.eql(u8, op_name, "resume")) self.paused = false
                    else if (std.mem.eql(u8, op_name, "step")) {
                        const frames: u32 = if (op_obj.object.get("frames")) |f| @intCast(f.integer) else 1;
                        self.pending_steps += frames;
                        self.tick += frames;
                    }
                }
            }
            try writer.print(
                "{{\"id\":{d},\"result\":{{\"tick\":{d},\"sim_time_secs\":{d:.3},\"paused\":{},\"time_scale\":{d:.3}}}}}\n",
                .{ req_id, self.tick, self.sim_time_secs, self.paused, self.time_scale },
            );
            return;
        }
        if (std.mem.eql(u8, method, "ui_action")) {
            if (self.ui_cb) |cb| {
                const ui_id: u64 = if (obj.get("params")) |p|
                    if (p.object.get("id")) |idv| @intCast(idv.integer) else 0
                else
                    0;
                cb(ui_id, "click", self.ui_ctx);
            }
        }
        try writer.print("{{\"id\":{d},\"result\":{{\"ok\":true}}}}\n", .{req_id});
    }
};
