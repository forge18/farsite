#!/usr/bin/env python3
"""Reference out-of-process `ExternalPluginAdapter` stdio bridge for Bevy Remote Protocol (BRP).

Bridges Bevy's built-in `bevy_remote` HTTP JSON-RPC endpoint (default http://127.0.0.1:15702)
and delegates UI (`bevy_a11y` AccessKit), input, and compositor capture to `farsite-game` Core.

Usage:
  farsite-game --engine external attach "plugin://stdio://python3 sdks/plugins/bevy_brp_plugin.py http://127.0.0.1:15702"
"""
from __future__ import annotations

import json
import sys
import urllib.request
from typing import Any

BRP_URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:15702"


def brp_call(method: str, params: dict[str, Any] | None = None) -> Any:
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode("utf-8")
    req = urllib.request.Request(BRP_URL, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=3) as resp:
        return json.loads(resp.read().decode("utf-8")).get("result")


def handle(req: dict[str, Any]) -> dict[str, Any]:
    req_id = req.get("id", 0)
    method = req.get("method", "")
    params = req.get("params") or {}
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
                        "clock": "unsupported",
                        "telemetry": "core_default",
                        "deep_buffers": False,
                        "invoke": False,
                        "single_step": False,
                    },
                },
            }
        if method == "snapshot":
            rows = brp_call("bevy/query", {"data": {"option": ["bevy_core::name::Name", "bevy_transform::components::transform::Transform"]}}) or []
            entities = []
            for row in rows:
                eid = int(row.get("entity", 0))
                comps = row.get("components") or {}
                name = (comps.get("bevy_core::name::Name") or {}).get("name", f"Entity#{eid}")
                t = (comps.get("bevy_transform::components::transform::Transform") or {}).get("translation") or [0.0, 0.0, 0.0]
                entities.append({
                    "id": eid,
                    "name": name,
                    "kind": "BevyEntity",
                    "path": f"/{name}",
                    "active": True,
                    "in_frustum": True,
                    "transform": {"position": {"x": t[0], "y": t[1], "z": t[2]}},
                    "components": list(comps.keys()),
                })
            return {
                "id": req_id,
                "result": {
                    "scene": "BevyWorld",
                    "clock": {"tick": 1, "sim_time_secs": 0.0, "paused": False, "time_scale": 1.0},
                    "entities": entities,
                    "ui": [],
                },
            }
        if method == "get_props":
            eid = int(params.get("id", 0))
            comps = brp_call("bevy/list", {"entity": eid}) or []
            return {"id": req_id, "result": {"components": comps}}
        if method == "set_prop":
            eid = int(params.get("id", 0))
            brp_call("bevy/insert", {"entity": eid, "components": {params.get("key", ""): params.get("value")}})
            return {"id": req_id, "result": {"ok": True}}
        return {"id": req_id, "result": {"ok": True}}
    except Exception as exc:
        return {"id": req_id, "error": {"code": -32000, "message": str(exc)}}


def main() -> None:
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        resp = handle(json.loads(line))
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
