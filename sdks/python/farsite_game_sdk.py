"""farsite_game_sdk.py — Engine-agnostic, zero-dependency dev-only Python SDK binding.

Connect from CLI: `farsite-game --engine sdk attach sdk://127.0.0.1:9911`
"""
from __future__ import annotations

import json
import os
import socket
import threading
from typing import Any, Callable


class FarsiteGameSdk:
    def __init__(self, title: str = "Python Game", scene: str = "Main", port: int = 9911) -> None:
        self.title = title
        self.scene = scene
        self.tick = 1
        self.paused = False
        self.time_scale = 1.0
        self.entities: list[dict[str, Any]] = []
        self.ui: list[dict[str, Any]] = []
        self.logs: list[dict[str, Any]] = []
        self.perf: dict[str, Any] = {}
        self.on_ui_action: Callable[[int, dict[str, Any]], None] | None = None
        self._lock = threading.Lock()
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", port))
        self._sock.listen(4)
        self.port = self._sock.getsockname()[1]
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def begin_frame(self, scene: str, tick: int) -> None:
        with self._lock:
            self.scene = scene
            self.tick = tick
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
                "properties": props or {},
            })

    def register_ui(self, ui_id: int, role: str, name: str, rect: tuple[float, float, float, float]) -> None:
        x, y, w, h = rect
        with self._lock:
            self.ui.append({
                "id": ui_id,
                "role": role,
                "name": name,
                "rect": {"x": x, "y": y, "width": w, "height": h},
                "states": ["visible", "enabled"],
                "actions": ["click", "focus"],
            })

    def _accept_loop(self) -> None:
        while True:
            try:
                conn, _ = self._sock.accept()
            except OSError:
                return
            threading.Thread(target=self._serve_client, args=(conn,), daemon=True).start()

    def _serve_client(self, conn: socket.socket) -> None:
        with conn, conn.makefile("rwb") as f:
            for raw in f:
                line = raw.decode("utf-8", errors="replace").strip()
                if not line:
                    continue
                req = json.loads(line)
                resp = self._dispatch(req)
                f.write((json.dumps(resp) + "\n").encode("utf-8"))
                f.flush()

    def _dispatch(self, req: dict[str, Any]) -> dict[str, Any]:
        req_id = req.get("id", 0)
        method = req.get("method", "")
        params = req.get("params") or {}
        with self._lock:
            if method == "handshake":
                return {"id": req_id, "result": {"title": self.title, "pid": os.getpid()}}
            if method == "snapshot":
                logs = list(self.logs)
                self.logs.clear()
                return {
                    "id": req_id,
                    "result": {
                        "scene": self.scene,
                        "clock": {
                            "tick": self.tick,
                            "sim_time_secs": self.tick / 60.0,
                            "paused": self.paused,
                            "time_scale": self.time_scale,
                        },
                        "entities": list(self.entities),
                        "ui": list(self.ui),
                        "perf": dict(self.perf),
                        "logs": logs,
                    },
                }
            if method == "ui_action" and self.on_ui_action:
                self.on_ui_action(int(params.get("id", 0)), params.get("op") or {})
                return {"id": req_id, "result": {"ok": True}}
            if method == "clock_op":
                op = (params.get("op") or {}).get("op")
                if op == "pause":
                    self.paused = True
                elif op == "resume":
                    self.paused = False
                elif op == "step":
                    self.tick += int((params.get("op") or {}).get("frames", 1))
                return {
                    "id": req_id,
                    "result": {
                        "tick": self.tick,
                        "sim_time_secs": self.tick / 60.0,
                        "paused": self.paused,
                        "time_scale": self.time_scale,
                    },
                }
            return {"id": req_id, "result": {"ok": True}}
