"""farsite_game_sdk.py — Engine-agnostic, zero-dependency dev-only Python SDK binding.

Connect from CLI: `farsite-game --engine sdk attach sdk://127.0.0.1:9911`
"""
from __future__ import annotations

import json
import math
import os
import socket
import threading
from typing import Any, Callable

MAX_LINE_BYTES = 4 * 1024 * 1024


class FarsiteGameSdk:
    def __init__(self, title: str = "Python Game", scene: str = "Main", port: int = 9911) -> None:
        self.title = title
        self.scene = scene
        self.tick = 1
        self.sim_time_secs = 0.0
        self.paused = False
        self.time_scale = 1.0
        self.pending_steps = 0
        self.entities: list[dict[str, Any]] = []
        self.ui: list[dict[str, Any]] = []
        self.logs: list[dict[str, Any]] = []
        self.perf: dict[str, Any] = {"fps": 60.0, "frame_time_ms": 16.6}
        self.camera: dict[str, Any] | None = None
        self.audio: dict[str, Any] | None = None
        self.language: str = "python"
        self.framework: str | None = None
        self.ui_middleware: str | None = None
        self.hints: dict[str, str] = {}
        self.on_ui_action: Callable[[int, dict[str, Any]], None] | None = None
        self.on_set_prop: Callable[[int, str, Any], None] | None = None
        self.on_invoke: Callable[[str, str, list[Any]], Any] | None = None
        self.on_raycast: Callable[[float, float], list[dict[str, Any]]] | None = None
        self.on_capture_frame: Callable[[], dict[str, Any] | None] | None = None
        self.on_send_input: Callable[[dict[str, Any]], None] | None = None
        self.on_audio_capture: Callable[[int], dict[str, Any] | None] | None = None
        self.on_audio_mute: Callable[[bool], None] | None = None
        self.on_set_debug_draw: Callable[[str], None] | None = None
        self.on_capture_buffers: Callable[[list[str]], dict[str, Any] | None] | None = None
        self._lock = threading.Lock()
        self._clients: list[socket.socket] = []
        self._running = True
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", port))
        self._sock.listen(4)
        self.port = self._sock.getsockname()[1]
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def is_paused(self) -> bool:
        with self._lock:
            return self.paused

    def consume_step(self) -> bool:
        with self._lock:
            if self.pending_steps <= 0:
                return False
            self.pending_steps -= 1
            return True

    def effective_dt(self, raw_dt: float) -> float:
        with self._lock:
            if self.paused:
                if self.pending_steps > 0:
                    self.pending_steps -= 1
                    return raw_dt
                return 0.0
            return raw_dt * self.time_scale

    def set_metadata(self, language: str | None = None, framework: str | None = None, ui: str | None = None) -> None:
        with self._lock:
            if language:
                self.language = language
            if framework:
                self.framework = framework
            if ui:
                self.ui_middleware = ui

    def set_hint(self, capability: str, hint: str) -> None:
        if capability and hint:
            with self._lock:
                self.hints[capability] = hint

    def close(self) -> None:
        self._running = False
        try:
            self._sock.close()
        except OSError:
            pass
        with self._lock:
            clients = list(self._clients)
            self._clients.clear()
        for c in clients:
            try:
                c.close()
            except OSError:
                pass

    def begin_frame(self, scene: str, tick: int, sim_time_secs: float | None = None) -> None:
        with self._lock:
            self.scene = scene
            self.tick = tick
            self.sim_time_secs = float(sim_time_secs) if sim_time_secs is not None and math.isfinite(sim_time_secs) else (tick / 60.0)
            self.entities.clear()
            self.ui.clear()

    def register_entity(
        self, entity_id: int, name: str, kind: str, x: float, y: float, z: float = 0.0, props: dict[str, Any] | None = None
    ) -> None:
        with self._lock:
            self.entities.append({
                "id": entity_id,
                "name": name,
                "kind": kind,
                "path": f"/{name}",
                "active": True,
                "in_frustum": True,
                "transform": {"position": {"x": x, "y": y, "z": z}},
                "properties": dict(props) if props else {},
            })

    def register_ui(
        self,
        ui_id: int,
        role: str,
        name: str,
        rect: tuple[float, float, float, float],
        value: str | None = None,
        visible: bool = True,
        enabled: bool = True,
    ) -> None:
        x, y, w, h = rect
        states = ["visible" if visible else "offscreen"]
        if enabled:
            states.append("enabled")
        with self._lock:
            self.ui.append({
                "id": ui_id,
                "role": role,
                "name": name,
                "value": value,
                "rect": {"x": x, "y": y, "width": w, "height": h},
                "states": states,
                "actions": ["click", "focus", "set_value"],
            })

    def log(self, level: str, message: str) -> None:
        with self._lock:
            self.logs.append({"level": level, "message": message})

    def set_perf(self, fps: float, frame_time_ms: float) -> None:
        with self._lock:
            if math.isfinite(fps):
                self.perf["fps"] = float(fps)
            if math.isfinite(frame_time_ms):
                self.perf["frame_time_ms"] = float(frame_time_ms)

    def set_camera(self, camera: dict[str, Any] | None) -> None:
        with self._lock:
            self.camera = dict(camera) if camera is not None else None

    def set_audio(self, audio: dict[str, Any] | None) -> None:
        with self._lock:
            self.audio = dict(audio) if audio is not None else None

    def _accept_loop(self) -> None:
        while self._running:
            try:
                conn, _ = self._sock.accept()
            except OSError:
                return
            threading.Thread(target=self._serve_client, args=(conn,), daemon=True).start()

    def _serve_client(self, conn: socket.socket) -> None:
        with self._lock:
            self._clients.append(conn)
        try:
            with conn, conn.makefile("rwb") as f:
                while self._running:
                    raw = f.readline(MAX_LINE_BYTES + 1)
                    if not raw:
                        break
                    if len(raw) > MAX_LINE_BYTES and not raw.endswith(b"\n"):
                        break
                    line = raw.decode("utf-8", errors="replace").strip()
                    if not line:
                        continue
                    drain_logs = 0
                    try:
                        req = json.loads(line)
                        if not isinstance(req, dict):
                            resp: dict[str, Any] = {"id": 0, "error": {"code": -32600, "message": "expected object"}}
                        else:
                            resp, drain_logs = self._dispatch(req)
                    except Exception as exc:
                        resp = {"id": 0, "error": {"code": -32700, "message": str(exc)}}
                    try:
                        encoded = json.dumps(resp, allow_nan=False) + "\n"
                    except ValueError as exc:
                        encoded = json.dumps({
                            "id": resp.get("id", 0),
                            "error": {"code": -32000, "message": f"non-JSON-safe value: {exc}"},
                        }) + "\n"
                        drain_logs = 0
                    f.write(encoded.encode("utf-8"))
                    f.flush()
                    if drain_logs > 0:
                        with self._lock:
                            del self.logs[: min(drain_logs, len(self.logs))]
        except OSError:
            pass
        finally:
            with self._lock:
                if conn in self._clients:
                    self._clients.remove(conn)

    def _dispatch(self, req: dict[str, Any]) -> tuple[dict[str, Any], int]:
        req_id = req.get("id", 0)
        method = str(req.get("method", ""))
        params = req.get("params") if isinstance(req.get("params"), dict) else {}

        # Invoke callbacks outside self._lock to prevent re-entrant deadlocks.
        if method == "set_prop":
            eid = int(params.get("id", 0))
            key = str(params.get("key", ""))
            val = params.get("value")
            with self._lock:
                for ent in self.entities:
                    if ent.get("id") == eid:
                        ent.setdefault("properties", {})[key] = val
                        break
                cb = self.on_set_prop
            if cb:
                cb(eid, key, val)
            return {"id": req_id, "result": {"ok": True}}, 0
        if method == "ui_action":
            uid = int(params.get("id", 0))
            op = params.get("op") if isinstance(params.get("op"), dict) else {}
            with self._lock:
                if op.get("op") == "set_value" and "value" in op:
                    for node in self.ui:
                        if node.get("id") == uid:
                            node["value"] = str(op["value"])
                            break
                cb = self.on_ui_action
            if cb:
                cb(uid, op)
            return {"id": req_id, "result": {"ok": True}}, 0
        if method == "invoke":
            target = str(params.get("target", ""))
            imethod = str(params.get("method", ""))
            args = list(params.get("args") or []) if isinstance(params.get("args"), list) else []
            with self._lock:
                cb = self.on_invoke
            if cb:
                return {"id": req_id, "result": cb(target, imethod, args)}, 0
            return {"id": req_id, "result": {"invoked": imethod, "target": target, "args": args}}, 0
        if method == "raycast":
            x = float(params.get("x", 0.0))
            y = float(params.get("y", 0.0))
            with self._lock:
                cb = self.on_raycast
            hits = cb(x, y) if cb else []
            return {"id": req_id, "result": hits}, 0
        if method == "capture_frame":
            with self._lock:
                cb = self.on_capture_frame
            payload = cb() if cb else None
            if payload is not None:
                return {"id": req_id, "result": payload}, 0
            return {"id": req_id, "error": {"code": -32000, "message": "capture_frame unsupported"}}, 0
        if method == "send_input":
            ev = params.get("event") if isinstance(params.get("event"), dict) else {}
            with self._lock:
                cb = self.on_send_input
            if cb:
                cb(ev)
                return {"id": req_id, "result": {"ok": True}}, 0
            return {"id": req_id, "error": {"code": -32601, "message": "method not found"}}, 0
        if method == "audio_capture":
            dur = int(params.get("duration_ms", 500))
            with self._lock:
                cb = self.on_audio_capture
            payload = cb(dur) if cb else None
            if payload is not None:
                return {"id": req_id, "result": payload}, 0
            return {"id": req_id, "error": {"code": -32601, "message": "method not found"}}, 0
        if method == "set_debug_draw":
            mode = str(params.get("mode", "normal"))
            with self._lock:
                cb = self.on_set_debug_draw
            if cb:
                cb(mode)
                return {"id": req_id, "result": {"ok": True}}, 0
            return {"id": req_id, "error": {"code": -32601, "message": "method not found"}}, 0
        if method == "capture_buffers":
            kinds = [str(k) for k in (params.get("kinds") or [])]
            with self._lock:
                cb = self.on_capture_buffers
            payload = cb(kinds) if cb else None
            if payload is not None:
                return {"id": req_id, "result": payload}, 0
            return {"id": req_id, "error": {"code": -32601, "message": "method not found"}}, 0

        with self._lock:
            if method == "handshake":
                hs: dict[str, Any] = {
                    "title": self.title,
                    "pid": os.getpid(),
                    "language": self.language,
                    "capabilities": {
                        "lifecycle": "sdk",
                        "scene": "sdk",
                        "ui": "sdk",
                        "input": "sdk" if self.on_send_input else "core_default",
                        "renderer": "sdk" if self.on_capture_frame else "core_default",
                        "clock": "sdk",
                        "telemetry": "sdk",
                        "deep_buffers": self.on_capture_buffers is not None,
                        "invoke": True,
                        "single_step": True,
                    },
                }
                if self.framework:
                    hs["framework"] = self.framework
                if self.ui_middleware:
                    hs["ui"] = self.ui_middleware
                if self.hints:
                    hs["hints"] = dict(self.hints)
                return {"id": req_id, "result": hs}, 0
            if method == "snapshot":
                logs = list(self.logs)
                res: dict[str, Any] = {
                    "scene": self.scene,
                    "clock": {
                        "tick": self.tick,
                        "sim_time_secs": self.sim_time_secs,
                        "paused": self.paused,
                        "time_scale": self.time_scale,
                    },
                    "entities": list(self.entities),
                    "ui": list(self.ui),
                    "perf": dict(self.perf),
                    "logs": logs,
                }
                if self.camera is not None:
                    res["camera"] = dict(self.camera)
                if self.audio is not None:
                    res["audio"] = dict(self.audio)
                return {"id": req_id, "result": res}, len(logs)
            if method == "audio_set_muted":
                muted = bool(params.get("muted", False))
                mute_cb = self.on_audio_mute
                if self.audio is None:
                    self.audio = {"active_sources": [], "silent": muted, "clipping": False, "muted": muted, "source": "sdk"}
                else:
                    self.audio["muted"] = muted
                    if muted:
                        self.audio["silent"] = True
                if mute_cb:
                    mute_cb(muted)
                return {"id": req_id, "result": {"muted": muted}}, 0
            if method == "get_props":
                eid = int(params.get("id", 0))
                for ent in self.entities:
                    if ent.get("id") == eid:
                        return {"id": req_id, "result": dict(ent.get("properties") or {})}, 0
                return {"id": req_id, "result": {}}, 0
            if method == "clock_op":
                op_obj = params.get("op") if isinstance(params.get("op"), dict) else {}
                op = op_obj.get("op")
                if op == "pause":
                    self.paused = True
                elif op == "resume":
                    self.paused = False
                elif op == "step":
                    frames = max(1, int(op_obj.get("frames", 1)))
                    self.pending_steps += frames
                    self.tick += frames
                elif op == "time_scale" and "scale" in op_obj:
                    sc = float(op_obj["scale"])
                    if math.isfinite(sc):
                        self.time_scale = sc
                return {
                    "id": req_id,
                    "result": {
                        "tick": self.tick,
                        "sim_time_secs": self.sim_time_secs,
                        "paused": self.paused,
                        "time_scale": self.time_scale,
                    },
                }, 0
            return {"id": req_id, "error": {"code": -32601, "message": "method not found"}}, 0
