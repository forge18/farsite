// FarsiteGameSdk.hx — Engine-agnostic, zero-dependency Haxe 4 dev SDK binding for `farsite-game`.
//
// Targets any Haxe `sys` runtime (HashLink, C++, JVM, Neko, Eval). Gate behind `#if debug`
// so release builds carry zero overhead.
// Attach from CLI: `farsite-game attach sdk://127.0.0.1:9911`

package;

import haxe.Json;
import haxe.io.Bytes;
import haxe.io.BytesBuffer;
import haxe.io.Error;
#if sys
import sys.net.Host;
import sys.net.Socket;
#end

typedef FgRect = {
    var x:Float;
    var y:Float;
    var width:Float;
    var height:Float;
}

class FarsiteGameSdk {
    public var title:String;
    public var scene:String = "Main";
    public var tick:Float = 1;
    public var simTimeSecs:Float = 0.0;
    public var paused:Bool = false;
    public var timeScale:Float = 1.0;
    public var fps:Float = 60.0;
    public var frameTimeMs:Float = 16.6;
    public var pid:Null<Int> = null;
    public var onUiAction:(Float, Dynamic) -> Void;
    public var onSetProp:(Float, String, Dynamic) -> Void;
    public var onInvoke:(String, String, Array<Dynamic>) -> Dynamic;
    public var onRaycast:(Float, Float) -> Array<Dynamic>;
    public var onCaptureFrame:() -> Dynamic;
    public var onSendInput:(Dynamic) -> Void;
    public var onAudioCapture:(Int) -> Dynamic;
    public var onAudioMute:(Bool) -> Void;
    public var onSetDebugDraw:(String) -> Void;
    public var onCaptureBuffers:(Array<String>) -> Dynamic;

    var language:String = "haxe";
    var framework:Null<String> = null;
    var uiMiddleware:Null<String> = null;
    var hints:Map<String, String> = new Map();
    var pendingSteps:Int = 0;
    var entities:Array<Dynamic> = [];
    var uiNodes:Array<Dynamic> = [];
    var logs:Array<Dynamic> = [];
    var camera:Dynamic = null;
    var audio:Dynamic = null;
    var rxBytes:Bytes = Bytes.alloc(0);

    #if sys
    var server:Socket;
    var client:Socket;
    #end

    public function new(title:String = "HaxeGame", port:Int = 9911) {
        this.title = title;
        #if (sys && debug)
        server = new Socket();
        server.bind(new Host("127.0.0.1"), port);
        server.listen(4);
        server.setBlocking(false);
        #end
    }

    public function setMetadata(?language:String, ?framework:String, ?ui:String):Void {
        if (language != null && language != "") this.language = language;
        if (framework != null && framework != "") this.framework = framework;
        if (ui != null && ui != "") this.uiMiddleware = ui;
    }

    public function setHint(capability:String, hint:String):Void {
        if (capability != null && capability != "" && hint != null && hint != "") {
            hints.set(capability, hint);
        }
    }

    public function effectiveDt(rawDt:Float):Float {
        if (paused) {
            if (pendingSteps > 0) { pendingSteps--; return rawDt; }
            return 0.0;
        }
        return rawDt * timeScale;
    }

    public function beginFrame(scene:String, tick:Float, simTimeSecs:Float):Void {
        #if (sys && debug)
        this.scene = scene;
        this.tick = Math.isFinite(tick) ? tick : this.tick;
        this.simTimeSecs = Math.isFinite(simTimeSecs) ? simTimeSecs : 0.0;
        this.entities = [];
        this.uiNodes = [];
        #end
    }

    public function registerEntity(id:Float, name:String, kind:String, x:Float, y:Float, z:Float = 0.0, ?props:Dynamic):Void {
        #if (sys && debug)
        entities.push({
            id: id,
            name: name,
            kind: kind,
            path: "/" + name,
            active: true,
            in_frustum: true,
            transform: { position: { x: x, y: y, z: z } },
            properties: props != null ? props : {}
        });
        #end
    }

    public function registerUi(id:Float, role:String, name:String, rect:FgRect, ?value:String, visible:Bool = true, enabled:Bool = true):Void {
        #if (sys && debug)
        var states = [visible ? "visible" : "offscreen"];
        if (enabled) states.push("enabled");
        uiNodes.push({
            id: id,
            role: role,
            name: name,
            value: value,
            rect: rect,
            states: states,
            actions: ["click", "focus", "set_value"]
        });
        #end
    }

    public function log(level:String, message:String):Void {
        #if (sys && debug)
        logs.push({ level: level, message: message });
        #end
    }

    public function setPerf(fps:Float, frameTimeMs:Float):Void {
        #if (sys && debug)
        if (Math.isFinite(fps)) this.fps = fps;
        if (Math.isFinite(frameTimeMs)) this.frameTimeMs = frameTimeMs;
        #end
    }

    public function setCamera(camera:Dynamic):Void {
        #if (sys && debug)
        this.camera = camera;
        #end
    }

    public function setAudio(audio:Dynamic):Void {
        #if (sys && debug)
        this.audio = audio;
        #end
    }

    public function consumeStep():Bool {
        if (pendingSteps <= 0) return false;
        pendingSteps--;
        return true;
    }

    #if sys
    function dropClient():Void {
        if (client != null) {
            try { client.close(); } catch (_:Dynamic) {}
            client = null;
        }
        rxBytes = Bytes.alloc(0);
    }

    function sendAll(payload:String):Bool {
        var bytes = Bytes.ofString(payload);
        var pos = 0;
        var waits = 0;
        while (pos < bytes.length) {
            try {
                var n = client.output.writeBytes(bytes, pos, bytes.length - pos);
                if (n <= 0) return false;
                pos += n;
                waits = 0;
            } catch (e:Error) {
                if (e == Error.Blocked && waits < 5) {
                    var sel = Socket.select(null, [client], null, 0.01);
                    if (sel.write.length == 0) return false;
                    waits++;
                } else {
                    return false;
                }
            } catch (_:Dynamic) {
                return false;
            }
        }
        return true;
    }
    #end

    public function poll():Void {
        #if (sys && debug)
        if (server == null) return;
        if (client == null) {
            try {
                var ready = Socket.select([server], null, null, 0.0);
                if (ready.read.length > 0) {
                    client = server.accept();
                    if (client != null) {
                        client.setBlocking(false);
                        rxBytes = Bytes.alloc(0);
                    }
                }
            } catch (_:Dynamic) {}
        }
        if (client == null) return;

        var chunk = Bytes.alloc(4096);
        while (true) {
            var sel = try {
                Socket.select([client], null, null, 0.0);
            } catch (_:Dynamic) {
                dropClient();
                return;
            };
            if (sel.read.length == 0) break;
            try {
                var n = client.input.readBytes(chunk, 0, chunk.length);
                if (n <= 0) {
                    dropClient();
                    return;
                }
                if (rxBytes.length + n > 1024 * 1024) {
                    dropClient();
                    return;
                }
                var bb = new BytesBuffer();
                if (rxBytes.length > 0) bb.addBytes(rxBytes, 0, rxBytes.length);
                bb.addBytes(chunk, 0, n);
                rxBytes = bb.getBytes();
            } catch (e:Error) {
                if (e == Error.Blocked) break;
                dropClient();
                return;
            } catch (_:haxe.io.Eof) {
                dropClient();
                return;
            } catch (_:Dynamic) {
                dropClient();
                return;
            }
        }

        while (true) {
            var nl = -1;
            for (i in 0...rxBytes.length) {
                if (rxBytes.get(i) == 10) { nl = i; break; }
            }
            if (nl < 0) break;
            var line = StringTools.trim(rxBytes.getString(0, nl));
            var rem = rxBytes.length - (nl + 1);
            rxBytes = rem > 0 ? rxBytes.sub(nl + 1, rem) : Bytes.alloc(0);
            if (line.length == 0) continue;
            var drainLogs = 0;
            var resp:Dynamic = try {
                var req:Dynamic = Json.parse(line);
                var out = dispatch(req);
                drainLogs = out.drainLogs;
                out.resp;
            } catch (err:Dynamic) {
                { id: 0, error: { code: -32700, message: Std.string(err) } };
            };
            if (!sendAll(Json.stringify(resp) + "\n")) {
                dropClient();
                return;
            }
            if (drainLogs > 0) {
                var count = drainLogs < logs.length ? drainLogs : logs.length;
                logs.splice(0, count);
            }
        }
        #end
    }

    function dispatch(req:Dynamic):{ resp:Dynamic, drainLogs:Int } {
        var id:Float = req.id != null ? req.id : 0;
        var method:String = req.method != null ? Std.string(req.method) : "";
        var params:Dynamic = req.params != null ? req.params : {};

        if (method == "handshake") {
            var res:Dynamic = {
                title: title,
                language: language,
                capabilities: {
                    lifecycle: "sdk", scene: "sdk", ui: "sdk",
                    input: onSendInput != null ? "sdk" : "core_default",
                    renderer: onCaptureFrame != null ? "sdk" : "core_default",
                    clock: "sdk", telemetry: "sdk", deep_buffers: onCaptureBuffers != null, invoke: true, single_step: true
                }
            };
            if (pid != null) Reflect.setField(res, "pid", pid);
            if (framework != null && framework != "") Reflect.setField(res, "framework", framework);
            if (uiMiddleware != null && uiMiddleware != "") Reflect.setField(res, "ui", uiMiddleware);
            var hintObj:Dynamic = {};
            var hasHints = false;
            for (k in hints.keys()) {
                Reflect.setField(hintObj, k, hints.get(k));
                hasHints = true;
            }
            if (hasHints) Reflect.setField(res, "hints", hintObj);
            return { drainLogs: 0, resp: { id: id, result: res } };
        }
        if (method == "snapshot") {
            var snapLogs = logs.copy();
            var res:Dynamic = {
                scene: scene,
                clock: { tick: tick, sim_time_secs: simTimeSecs, paused: paused, time_scale: timeScale },
                perf: { fps: fps, frame_time_ms: frameTimeMs },
                entities: entities,
                ui: uiNodes,
                logs: snapLogs
            };
            if (camera != null) Reflect.setField(res, "camera", camera);
            if (audio != null) Reflect.setField(res, "audio", audio);
            return { drainLogs: snapLogs.length, resp: { id: id, result: res } };
        }
        if (method == "audio_set_muted") {
            var muted:Bool = params.muted == true;
            if (onAudioMute != null) onAudioMute(muted);
            if (audio == null) {
                audio = { active_sources: [], silent: muted, clipping: false, muted: muted, source: "sdk" };
            } else {
                Reflect.setField(audio, "muted", muted);
                if (muted) Reflect.setField(audio, "silent", true);
            }
            return { drainLogs: 0, resp: { id: id, result: { muted: muted } } };
        }
        if (method == "clock_op" && params.op != null) {
            var opName:String = params.op.op;
            if (opName == "pause") paused = true;
            else if (opName == "resume") paused = false;
            else if (opName == "step") {
                var rawF:Float = params.op.frames != null ? params.op.frames : 1;
                var frames:Int = (Math.isFinite(rawF) && rawF >= 1) ? Std.int(rawF) : 1;
                pendingSteps += frames;
                tick += frames;
            } else if (opName == "time_scale" && params.op.scale != null) {
                var sc:Float = params.op.scale;
                if (Math.isFinite(sc)) timeScale = sc;
            }
            return {
                drainLogs: 0,
                resp: {
                    id: id,
                    result: { tick: tick, sim_time_secs: simTimeSecs, paused: paused, time_scale: timeScale }
                }
            };
        }
        if (method == "get_props") {
            var eid:Float = params.id != null ? params.id : 0;
            for (e in entities) {
                if (e.id == eid) return { drainLogs: 0, resp: { id: id, result: e.properties != null ? e.properties : {} } };
            }
            return { drainLogs: 0, resp: { id: id, result: {} } };
        }
        if (method == "ui_action") {
            var uid:Float = params.id != null ? params.id : 0;
            if (params.op != null && params.op.op == "set_value" && params.op.value != null) {
                for (u in uiNodes) {
                    if (u.id == uid) { u.value = params.op.value; break; }
                }
            }
            if (onUiAction != null) onUiAction(uid, params.op);
            return { drainLogs: 0, resp: { id: id, result: { ok: true } } };
        }
        if (method == "set_prop") {
            var eid:Float = params.id != null ? params.id : 0;
            var key:String = params.key != null ? Std.string(params.key) : "";
            for (e in entities) {
                if (e.id == eid && e.properties != null) {
                    Reflect.setField(e.properties, key, params.value);
                    break;
                }
            }
            if (onSetProp != null) onSetProp(eid, key, params.value);
            return { drainLogs: 0, resp: { id: id, result: { ok: true } } };
        }
        if (method == "invoke") {
            var tgt:String = params.target != null ? Std.string(params.target) : "";
            var mth:String = params.method != null ? Std.string(params.method) : "";
            var args:Array<Dynamic> = params.args != null ? params.args : [];
            var res:Dynamic = onInvoke != null ? onInvoke(tgt, mth, args) : { invoked: mth, target: tgt, args: args };
            return { drainLogs: 0, resp: { id: id, result: res } };
        }
        if (method == "raycast") {
            var rx:Float = (params.x != null && Math.isFinite(params.x)) ? params.x : 0.0;
            var ry:Float = (params.y != null && Math.isFinite(params.y)) ? params.y : 0.0;
            var hits:Array<Dynamic> = onRaycast != null ? onRaycast(rx, ry) : [];
            return { drainLogs: 0, resp: { id: id, result: hits } };
        }
        if (method == "capture_frame") {
            if (onCaptureFrame != null) {
                var payload = onCaptureFrame();
                if (payload != null) return { drainLogs: 0, resp: { id: id, result: payload } };
            }
            return { drainLogs: 0, resp: { id: id, error: { code: -32000, message: "capture_frame unsupported" } } };
        }
        if (method == "send_input") {
            if (onSendInput == null) {
                return { drainLogs: 0, resp: { id: id, error: { code: -32601, message: "method not found" } } };
            }
            onSendInput(params.event != null ? params.event : {});
            return { drainLogs: 0, resp: { id: id, result: { ok: true } } };
        }
        if (method == "audio_capture") {
            var dur:Int = params.duration_ms != null ? Std.int(params.duration_ms) : 500;
            var payload = onAudioCapture != null ? onAudioCapture(dur) : null;
            if (payload != null) return { drainLogs: 0, resp: { id: id, result: payload } };
            return { drainLogs: 0, resp: { id: id, error: { code: -32601, message: "method not found" } } };
        }
        if (method == "set_debug_draw") {
            if (onSetDebugDraw == null) {
                return { drainLogs: 0, resp: { id: id, error: { code: -32601, message: "method not found" } } };
            }
            onSetDebugDraw(params.mode != null ? Std.string(params.mode) : "normal");
            return { drainLogs: 0, resp: { id: id, result: { ok: true } } };
        }
        if (method == "capture_buffers") {
            var kinds:Array<String> = [];
            if (params.kinds != null && Std.isOfType(params.kinds, Array)) {
                var arr:Array<Dynamic> = cast params.kinds;
                for (k in arr) kinds.push(Std.string(k));
            }
            var payload = onCaptureBuffers != null ? onCaptureBuffers(kinds) : null;
            if (payload != null) return { drainLogs: 0, resp: { id: id, result: payload } };
            return { drainLogs: 0, resp: { id: id, error: { code: -32601, message: "method not found" } } };
        }
        return { drainLogs: 0, resp: { id: id, error: { code: -32601, message: "method not found" } } };
    }

    public function close():Void {
        #if sys
        dropClient();
        if (server != null) { server.close(); server = null; }
        #end
    }
}
