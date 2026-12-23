#!/usr/bin/env python3
"""Reference out-of-process `ExternalPluginAdapter` stdio bridge for Bevy Remote Protocol (BRP).

Bridges Bevy's built-in `bevy_remote` HTTP JSON-RPC endpoint (default http://127.0.0.1:15702)
for Bevy 0.15 and 0.16+ (`bevy_ecs::name::Name` and `bevy_core::name::Name`), delegating UI
(`bevy_a11y` AccessKit), input, and compositor capture to `farsite-game` Core.

Usage:
  farsite-game --engine external attach "plugin://stdio://python3 sdks/plugins/bevy_brp_plugin.py http://127.0.0.1:15702"
"""
from __future__ import annotations

import json
import sys
import time
import urllib.request
from typing import Any

BRP_URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:15702"
START_TIME = time.monotonic()
POLL_TICK = 0


def brp_call(method: str, params: dict[str, Any] | None = None) -> Any:
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode("utf-8")
    req = urllib.request.Request(BRP_URL, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=3) as resp:
        payload = json.loads(resp.read().decode("utf-8"))
    if isinstance(payload, dict) and payload.get("error"):
        err = payload["error"]
        msg = err.get("message", str(err)) if isinstance(err, dict) else str(err)
        raise RuntimeError(f"Bevy BRP error ({method}): {msg}")
    return payload.get("result") if isinstance(payload, dict) else payload


def handle(req: dict[str, Any]) -> dict[str, Any]:
    global POLL_TICK
    req_id = req.get("id", 0)
    method = str(req.get("method", ""))
    params = req.get("params") if isinstance(req.get("params"), dict) else {}
    try:
        if method == "handshake":
            return {
                "id": req_id,
                "result": {
                    "title": f"Bevy BRP ({BRP_URL})",
                    "capabilities": {
                        "lifecycle": "engine_native",
                        "scene": "engine_native",
                        "ui": "core_default",
                        "input": "core_default",
                        "renderer": "core_default",
                        "clock": "core_default",
                        "telemetry": "core_default",
                        "deep_buffers": False,
                        "invoke": False,
                        "single_step": False,
                    },
                },
            }
        if method == "snapshot":
            POLL_TICK += 1
            rows = brp_call(
                "bevy/query",
                {
                    "data": {
                        "option": [
                            "bevy_ecs::name::Name",
                            "bevy_core::name::Name",
                            "bevy_transform::components::transform::Transform",
                        ]
                    }
                },
            ) or []
            entities = []
            for row in rows:
                eid = int(row.get("entity", 0))
                comps = row.get("components") or {}
                name_comp = comps.get("bevy_ecs::name::Name") or comps.get("bevy_core::name::Name")
                if isinstance(name_comp, dict):
                    name = str(name_comp.get("name", f"Entity#{eid}"))
                elif isinstance(name_comp, str):
                    name = name_comp
                else:
                    name = f"Entity#{eid}"
                transform = comps.get("bevy_transform::components::transform::Transform") or {}
                t = transform.get("translation") if isinstance(transform, dict) else [0.0, 0.0, 0.0]
                if not isinstance(t, list) or len(t) < 3:
                    t = [0.0, 0.0, 0.0]
                entities.append({
                    "id": eid,
                    "name": name,
                    "kind": "BevyEntity",
                    "path": f"/{name}",
                    "active": True,
                    "in_frustum": True,
                    "transform": {"position": {"x": float(t[0]), "y": float(t[1]), "z": float(t[2])}},
                    "components": list(comps.keys()),
                    "properties": dict(comps),
                })
            return {
                "id": req_id,
                "result": {
                    "scene": "BevyWorld",
                    "clock": {
                        "tick": POLL_TICK,
                        "sim_time_secs": round(time.monotonic() - START_TIME, 3),
                        "paused": False,
                        "time_scale": 1.0,
                    },
                    "entities": entities,
                    "ui": [],
                },
            }
        if method == "get_props":
            eid = int(params.get("id", 0))
            comps = brp_call("bevy/list", {"entity": eid}) or []
            if comps:
                values = brp_call("bevy/get", {"entity": eid, "components": comps}) or {}
                if isinstance(values, dict) and isinstance(values.get("components"), dict):
                    return {"id": req_id, "result": values["components"]}
            return {"id": req_id, "result": {"components": comps}}
        if method == "set_prop":
            eid = int(params.get("id", 0))
            brp_call("bevy/insert", {"entity": eid, "components": {str(params.get("key", "")): params.get("value")}})
            return {"id": req_id, "result": {"ok": True}}
        return {"id": req_id, "error": {"code": -32601, "message": f"unsupported Bevy BRP method '{method}'"}}
    except Exception as exc:
        return {"id": req_id, "error": {"code": -32000, "message": str(exc)}}


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            parsed = json.loads(line)
            if not isinstance(parsed, dict):
                resp: dict[str, Any] = {"id": 0, "error": {"code": -32600, "message": "expected object"}}
            else:
                resp = handle(parsed)
        except Exception as exc:
            resp = {"id": 0, "error": {"code": -32700, "message": str(exc)}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
