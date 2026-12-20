// FarsiteGameSdk.hx — Engine-agnostic, zero-dependency Haxe 4 dev SDK binding for `farsite-game`.
//
// Targets any Haxe `sys` runtime (HashLink, C++, JVM, Neko, Eval). Gate behind `#if debug`
// so release builds carry zero overhead.
// Attach from CLI: `farsite-game attach sdk://127.0.0.1:9911`

package;

import haxe.Json;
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
    public var tick:Int = 1;
    public var simTimeSecs:Float = 0.0;
    public var paused:Bool = false;
    public var timeScale:Float = 1.0;
    public var fps:Float = 60.0;
    public var frameTimeMs:Float = 16.6;
    public var onUiAction:(Int, Dynamic) -> Void;
    public var onSetProp:(Int, String, Dynamic) -> Void;

    var pendingSteps:Int = 0;
    var entities:Array<Dynamic> = [];
    var uiNodes:Array<Dynamic> = [];
    var logs:Array<Dynamic> = [];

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

    public function beginFrame(scene:String, tick:Int, simTimeSecs:Float):Void {
        this.scene = scene;
        this.tick = tick;
        this.simTimeSecs = simTimeSecs;
        this.entities = [];
        this.uiNodes = [];
    }

    public function registerEntity(id:Int, name:String, kind:String, x:Float, y:Float, z:Float = 0.0, ?props:Dynamic):Void {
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
    }

    public function registerUi(id:Int, role:String, name:String, rect:FgRect, ?value:String, visible:Bool = true, enabled:Bool = true):Void {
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
    }

    public function log(level:String, message:String):Void {
        logs.push({ level: level, message: message });
    }

    public function consumeStep():Bool {
        if (pendingSteps <= 0) return false;
        pendingSteps--;
        return true;
    }

    public function poll():Void {
        #if (sys && debug)
        if (server == null) return;
        if (client == null) {
            try {
                client = server.accept();
                if (client != null) client.setBlocking(false);
            } catch (_:Dynamic) {}
        }
        if (client == null) return;
        try {
            var line = client.input.readLine();
            if (line != null && StringTools.trim(line).length > 0) {
                var req:Dynamic = Json.parse(line);
                var resp = dispatch(req);
                client.output.writeString(Json.stringify(resp) + "\n");
                client.output.flush();
            }
        } catch (e:haxe.io.Eof) {
            client.close();
            client = null;
        } catch (_:Dynamic) {}
        #end
    }

    function dispatch(req:Dynamic):Dynamic {
        var id:Int = req.id != null ? req.id : 0;
        var method:String = req.method != null ? req.method : "";
        var params:Dynamic = req.params != null ? req.params : {};

        if (method == "handshake") {
            return {
                id: id,
                result: {
                    title: title,
                    capabilities: {
                        lifecycle: "sdk", scene: "sdk", ui: "sdk",
                        input: "core_default", renderer: "core_default",
                        clock: "sdk", telemetry: "sdk", single_step: true
                    }
                }
            };
        }
        if (method == "snapshot") {
            var drained = logs.copy();
            logs = [];
            return {
                id: id,
                result: {
                    scene: scene,
                    clock: { tick: tick, sim_time_secs: simTimeSecs, paused: paused, time_scale: timeScale },
                    perf: { fps: fps, frame_time_ms: frameTimeMs },
                    entities: entities,
                    ui: uiNodes,
                    logs: drained
                }
            };
        }
        if (method == "clock_op" && params.op != null) {
            var opName:String = params.op.op;
            if (opName == "pause") paused = true;
            else if (opName == "resume") paused = false;
            else if (opName == "step") {
                var frames:Int = params.op.frames != null ? params.op.frames : 1;
                pendingSteps += frames;
                tick += frames;
            } else if (opName == "time_scale" && params.op.scale != null) {
                timeScale = params.op.scale;
            }
            return {
                id: id,
                result: { tick: tick, sim_time_secs: simTimeSecs, paused: paused, time_scale: timeScale }
            };
        }
        if (method == "ui_action" && onUiAction != null) {
            onUiAction(params.id, params.op);
        } else if (method == "set_prop" && onSetProp != null) {
            onSetProp(params.id, params.key, params.value);
        }
        return { id: id, result: { ok: true } };
    }

    public function close():Void {
        #if sys
        if (client != null) { client.close(); client = null; }
        if (server != null) { server.close(); server = null; }
        #end
    }
}
