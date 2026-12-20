#!/usr/bin/env python3
"""Targeted end-to-end verification for the 6 modern web-gap closures in farsite:
1. Live CDP `targets` + `attach-target` against an already-open Chromium window (Electron/WebView2/CEF/Android/MAUI attach path)
2. `farsite scene` across D3/SVG `__data__`, Phaser 3, Three.js (3D->2D projection + raycast `occluded_by`), custom `__farsiteScene()`, and `webglcontextlost` in `diag`
3. Deterministic `requestAnimationFrame` stepping via `farsite clock step`
4. Modern inputs: React-style native prototype value setter, `contenteditable` `beforeinput`/`input`, and inner scrollable container `scroll --ref`
5. `storage indexeddb` and `storage cache` (`list`, `delete`, `clear`)
6. Chrome `<a href>` link click navigation + `back`/`forward` on a real public site
"""
from __future__ import annotations

import http.server
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

FARSITE = os.environ.get("FARSITE_BIN") or shutil.which("farsite") or "farsite"

FIXTURES = {
    "/d3-svg": """<!doctype html><html><head><title>D3 SVG Fixture</title></head><body>
<h1>Sales Chart</h1>
<svg id="chart" width="320" height="160">
  <rect id="q1" x="10" y="20" width="50" height="100" aria-label="Q1 Revenue"></rect>
  <circle id="q2" cx="120" cy="70" r="30" aria-label="Q2 Revenue"></circle>
</svg>
<script>
  document.getElementById('q1').__data__ = { quarter: 'Q1', revenue: 42000 };
  document.getElementById('q2').__data__ = { quarter: 'Q2', revenue: 68500 };
</script>
</body></html>""",
    "/phaser": """<!doctype html><html><head><title>Phaser Fixture</title></head><body>
<canvas id="game" width="400" height="300" style="width:400px;height:300px;display:block"></canvas>
<script>
  const canvas = document.getElementById('game');
  window.Phaser = {
    GAMES: [{
      canvas,
      scale: { width: 400, height: 300 },
      scene: {
        scenes: [{
          sys: { isActive: () => true },
          children: {
            list: [
              { name: 'Hero', type: 'Sprite', visible: true, x: 40, y: 50, displayWidth: 32, displayHeight: 48, input: { enabled: true }, data: { list: { hp: 100 } } },
              { name: 'StartBtn', type: 'Text', text: 'Play Now', visible: true, getBounds: () => ({ x: 150, y: 120, width: 100, height: 36 }), input: { enabled: true } }
            ]
          }
        }]
      }
    }]
  };
</script>
</body></html>""",
    "/three": """<!doctype html><html><head><title>ThreeJS Fixture</title></head><body>
<canvas id="gl" width="400" height="300" style="width:400px;height:300px;display:block"></canvas>
<script>
  class Vec2 { constructor(x=0,y=0){ this.x=x; this.y=y; } }
  class Vec3 {
    constructor(x=0,y=0,z=0){ this.x=x; this.y=y; this.z=z; }
    clone(){ return new Vec3(this.x, this.y, this.z); }
    set(x,y,z){ this.x=x; this.y=y; this.z=z; return this; }
    toArray(){ return [this.x, this.y, this.z]; }
    setFromMatrixPosition(m){ const e=m.elements; this.x=e[12]; this.y=e[13]; this.z=e[14]; return this; }
    lerp(v, a){ this.x += (v.x - this.x)*a; this.y += (v.y - this.y)*a; this.z += (v.z - this.z)*a; return this; }
    applyMatrix4(m){
      const e = m.elements, x = this.x, y = this.y, z = this.z;
      const w = 1 / (e[3]*x + e[7]*y + e[11]*z + e[15]);
      this.x = (e[0]*x + e[4]*y + e[8]*z + e[12]) * w;
      this.y = (e[1]*x + e[5]*y + e[9]*z + e[13]) * w;
      this.z = (e[2]*x + e[6]*y + e[10]*z + e[14]) * w;
      return this;
    }
    distanceTo(o){ return Math.hypot(this.x-o.x, this.y-o.y, this.z-o.z); }
  }
  const transMat = (x, y, z) => ({ elements: [1,0,0,0, 0,1,0,0, 0,0,1,0, x,y,z,1] });
  const perspMat = (fovDeg, aspect, near, far) => {
    const f = 1 / Math.tan((fovDeg * Math.PI / 180) / 2), nf = 1 / (near - far);
    return { elements: [f/aspect,0,0,0, 0,f,0,0, 0,0,(far+near)*nf,-1, 0,0,2*far*near*nf,0] };
  };
  class Box3 {
    constructor(){ this.min = new Vec3(); this.max = new Vec3(); }
    setFromObject(obj){
      const p = obj.position;
      this.min = new Vec3(p.x - 0.5, p.y - 0.5, p.z - 0.5);
      this.max = new Vec3(p.x + 0.5, p.y + 0.5, p.z + 0.5);
      return this;
    }
    isEmpty(){ return false; }
  }
  class Raycaster {
    constructor(){ this.layers = { mask: 1 }; }
    setFromCamera(ndc, cam){ this.ndc = ndc; this.cam = cam; }
    intersectObjects(children){
      return children
        .filter(m => m.visible !== false && Math.abs((m.position.x / (this.cam.position.z - m.position.z)) - this.ndc.x) < 0.25)
        .sort((a, b) => (this.cam.position.z - a.position.z) - (this.cam.position.z - b.position.z))
        .map(object => ({ object }));
    }
  }
  window.THREE = { Vector2: Vec2, Vector3: Vec3, Box3, Raycaster };
  const mesh = (name, x, y, z, userData) => ({
    name, type: 'Mesh', isMesh: true, visible: true,
    position: new Vec3(x, y, z), matrixWorld: transMat(x, y, z),
    getWorldPosition(t){ return t.set(this.position.x, this.position.y, this.position.z); },
    userData, children: [],
  });
  const frontWall = mesh('FrontWall', 0, 0, 2, { role: 'blocker' });
  const hiddenChest = mesh('HiddenChest', 0, 0, -2, { loot: 'gold' });
  const sideLamp = mesh('SideLamp', 2, 0, 0, {});
  window.__THREE_CAMERA__ = {
    isCamera: true, isPerspectiveCamera: true, near: 0.1, far: 100, layers: { mask: 1 },
    position: new Vec3(0, 0, 6), matrixWorldInverse: transMat(0, 0, -6),
    projectionMatrix: perspMat(60, 400 / 300, 0.1, 100),
    getWorldPosition(t){ return t.set(0, 0, 6); }, updateMatrixWorld(){},
  };
  window.__THREE_SCENE__ = { isScene: true, children: [frontWall, hiddenChest, sideLamp], updateMatrixWorld(){} };
</script>
</body></html>""",
    "/custom-scene": """<!doctype html><html><head><title>Custom Scene & WebGL Loss</title></head><body>
<canvas id="c" width="200" height="150"></canvas>
<script>
  window.__farsiteScene = () => ({ nodes: [{ id: 'boss-1', name: 'Dragon', kind: 'enemy', rect: { x: 20, y: 30, width: 60, height: 60 }, interactive: true }] });
  document.getElementById('c').dispatchEvent(new Event('webglcontextlost', { bubbles: true }));
</script>
</body></html>""",
    "/raf-clock": """<!doctype html><html><head><title>RAF Clock Fixture</title></head><body>
<div id="out">frames=0</div>
<script>
  window.__frames = 0;
  function tick(ts) {
    window.__frames++;
    document.getElementById('out').textContent = 'frames=' + window.__frames;
    requestAnimationFrame(tick);
  }
  window.startLoop = function() { requestAnimationFrame(tick); return 'started'; };
</script>
</body></html>""",
    "/modern-inputs": """<!doctype html><html><head><title>Modern Inputs Fixture</title></head><body>
<main>
  <label for="react-in">React Name</label>
  <input id="react-in" type="text" value="" />
  <div id="rich" contenteditable="true" role="textbox" aria-label="Rich Editor" style="border:1px solid #888;min-height:40px">initial</div>
  <div id="scrollbox" role="region" aria-label="Scrollable List" style="overflow-y:auto;height:100px;width:240px;border:1px solid #444">
    <div style="height:600px;background:linear-gradient(#eee,#ccc)">Long virtualized list content</div>
  </div>
</main>
<script>
  window.__reactEvents = [];
  const inp = document.getElementById('react-in');
  // Simulate React 18/19 _valueTracker shadowing the instance value descriptor while delegating to native getter/setter:
  const desc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
  let tracked = '';
  Object.defineProperty(inp, 'value', {
    get() { return desc.get.call(this); },
    set(v) { tracked = String(v); desc.set.call(this, v); }
  });
  inp.addEventListener('input', (e) => {
    const cur = desc.get.call(e.target);
    if (cur !== tracked) {
      tracked = cur;
      window.__reactEvents.push(cur);
    }
  });

  window.__richEvents = [];
  const rich = document.getElementById('rich');
  rich.addEventListener('beforeinput', (e) => window.__richEvents.push('beforeinput:' + (e.data || '')));
  rich.addEventListener('input', () => window.__richEvents.push('input:' + rich.textContent));
</script>
</body></html>""",
    "/storage-modern": """<!doctype html><html><head><title>IndexedDB and Cache Fixture</title></head><body>
<div id="status">init</div>
<script>
  window.__seedStorage = async function() {
    await new Promise((resolve, reject) => {
      const req = indexedDB.open('farsite_test_db', 1);
      req.onupgradeneeded = () => req.result.createObjectStore('kv');
      req.onsuccess = () => { req.result.close(); resolve(); };
      req.onerror = () => reject(req.error);
    });
    if (window.caches) {
      const c = await caches.open('farsite_cache_v1');
      await c.put('/d3-svg', new Response('cached-svg'));
    }
    document.getElementById('status').textContent = 'seeded';
    return 'seeded';
  };
</script>
</body></html>""",
}


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = FIXTURES.get(self.path, "<!doctype html><html><body>404</body></html>")
        status = 200 if self.path in FIXTURES else 404
        raw = body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, fmt, *args):
        pass


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def find_chromium() -> str | None:
    candidates = [
        shutil.which("chromium"),
        shutil.which("chromium-browser"),
        shutil.which("google-chrome"),
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ]
    for c in candidates:
        if c and os.path.exists(c):
            return c
    return None


def run_cli(args: list[str], timeout: int = 35) -> tuple[int, str, str]:
    proc = subprocess.run([FARSITE, *args], capture_output=True, text=True, timeout=timeout)
    return proc.returncode, proc.stdout.strip(), proc.stderr.strip()


def run_json(args: list[str], timeout: int = 35) -> dict:
    rc, out, err = run_cli(["--json", *args], timeout=timeout)
    if rc != 0:
        raise AssertionError(f"CLI rc={rc} args={args}\nstdout={out}\nstderr={err}")
    parsed = json.loads(out)
    if isinstance(parsed, dict) and parsed.get("status") == "json" and isinstance(parsed.get("value"), dict):
        return parsed["value"]
    return parsed


def main() -> int:
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    base = f"http://127.0.0.1:{server.server_address[1]}"
    threading.Thread(target=server.serve_forever, daemon=True).start()

    results: list[tuple[str, bool, str]] = []

    def check(name: str, fn):
        try:
            detail = fn()
            results.append((name, True, detail or "ok"))
            print(f"  PASS  {name}: {detail or 'ok'}")
        except Exception as exc:
            results.append((name, False, str(exc)))
            print(f"  FAIL  {name}: {exc}")

    # 1. Live CDP targets + attach-target against standalone Chrome (Electron/WebView2/CEF/MAUI attach path)
    def test_cdp_attach_target():
        chrome = find_chromium()
        if not chrome:
            raise RuntimeError("Chromium binary not found for CDP attach-target test")
        port = free_port()
        udir = tempfile.mkdtemp(prefix="farsite-cdp-attach-")
        sess = f"wg-cdp-{os.getpid()}"
        proc = None
        try:
            proc = subprocess.Popen(
                [
                    chrome,
                    "--headless=new",
                    "--no-sandbox",
                    "--disable-gpu",
                    f"--remote-debugging-port={port}",
                    f"--user-data-dir={udir}",
                    f"{base}/d3-svg",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            endpoint = f"http://127.0.0.1:{port}"
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                try:
                    with urllib.request.urlopen(f"{endpoint}/json/list", timeout=0.5) as r:
                        if r.status == 200:
                            break
                except OSError:
                    continue
            else:
                raise TimeoutError(f"Chrome CDP endpoint not ready: {endpoint}")
            t = run_json(["--session", sess, "--engine", "chrome", "--connect", endpoint, "targets"])
            assert t["count"] >= 1, f"expected >=1 target, got {t}"
            attached = run_json(["--session", sess, "--engine", "chrome", "--connect", endpoint, "attach-target", "--url-match", "d3-svg"])
            assert "d3-svg" in attached.get("url", ""), f"wrong attached url: {attached}"
            sc = run_json(["--session", sess, "--engine", "chrome", "scene"])
            assert sc["adapter"] == "d3-svg" and sc["count"] >= 2, f"unexpected scene on attached target: {sc}"
            assert sc["nodes"][0]["data"]["quarter"] == "Q1"
            run_cli(["--session", sess, "--engine", "chrome", "session", "detach"])
            assert proc.poll() is None, "detach killed external Chrome process!"
            return f"targets={t['count']} attached={attached['url']} d3_nodes={sc['count']} alive_after_detach=True"
        finally:
            try:
                if proc is not None:
                    try:
                        run_cli(["--session", sess, "session", "close"])
                    finally:
                        proc.terminate()
                        try:
                            proc.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait()
            finally:
                shutil.rmtree(udir, ignore_errors=True)

    check("cdp_targets_and_attach_existing_window", test_cdp_attach_target)

    # 2-5. Run modern web-gap tests on BOTH Chrome and Firefox
    for eng in ("chrome", "firefox"):
        sess = f"wg-{eng}-{os.getpid()}"
        try:
            def test_scenes(e=eng, s=sess):
                run_json(["--session", s, "--engine", e, "open", f"{base}/d3-svg"])
                d3 = run_json(["--session", s, "--engine", e, "scene"])
                assert d3["adapter"] == "d3-svg" and d3["nodes"][0]["data"]["revenue"] == 42000, d3

                run_json(["--session", s, "--engine", e, "open", f"{base}/phaser"])
                ph = run_json(["--session", s, "--engine", e, "scene"])
                assert ph["adapter"] == "phaser" and ph["count"] == 2, ph
                assert ph["nodes"][0]["name"] == "Hero" and ph["nodes"][0]["data"]["hp"] == 100

                run_json(["--session", s, "--engine", e, "open", f"{base}/three"])
                th = run_json(["--session", s, "--engine", e, "scene"])
                assert th["adapter"] == "threejs" and th["count"] == 3, th
                by_name = {n["name"]: n for n in th["nodes"]}
                assert by_name["FrontWall"]["occluded_by"] is None, by_name["FrontWall"]
                assert by_name["HiddenChest"]["occluded_by"] == "FrontWall", by_name["HiddenChest"]
                assert by_name["SideLamp"]["occluded_by"] is None, by_name["SideLamp"]

                run_json(["--session", s, "--engine", e, "open", f"{base}/custom-scene"])
                cu = run_json(["--session", s, "--engine", e, "scene"])
                assert cu["adapter"] == "custom" and cu["nodes"][0]["id"] == "boss-1", cu
                dg = run_json(["--session", s, "--engine", e, "diag"])
                assert any("webglcontextlost" in str(x).lower() for x in dg.get("js_errors", [])), dg
                return f"d3={d3['count']} phaser={ph['count']} three={th['count']}(occluded=FrontWall) custom+webgl_loss=ok"

            check(f"{eng}_scene_d3_phaser_three_custom_webgl_loss", test_scenes)

            def test_raf_clock_step(e=eng, s=sess):
                run_json(["--session", s, "--engine", e, "open", f"{base}/raf-clock"])
                run_json(["--session", s, "--engine", e, "clock", "freeze"])
                run_cli(["--session", s, "--engine", e, "eval", "window.startLoop()"])
                st = run_json(["--session", s, "--engine", e, "clock", "step", "4", "--fps", "60"])
                assert st["frames_stepped"] == 4 and st["raf_fired"] == 4, st
                frames = run_json(["--session", s, "--engine", e, "eval", "String(window.__frames)"])
                assert frames["content"] == "4", frames
                return f"frames_stepped={st['frames_stepped']} raf_fired={st['raf_fired']}"

            check(f"{eng}_clock_step_raf", test_raf_clock_step)

            def test_modern_inputs_and_scroll_ref(e=eng, s=sess):
                run_json(["--session", s, "--engine", e, "open", f"{base}/modern-inputs"])
                f_in = run_json(["--session", s, "--engine", e, "find", "React Name"])
                in_ref = f_in["hits"][0]["ref"]
                run_json(["--session", s, "--engine", e, "act", in_ref, "type", "Ada Lovelace"])
                revs = run_json(["--session", s, "--engine", e, "eval", "JSON.stringify(window.__reactEvents)"])
                assert "Ada Lovelace" in revs["content"], revs

                f_rich = run_json(["--session", s, "--engine", e, "find", "Rich Editor"])
                rich_ref = f_rich["hits"][0]["ref"]
                run_json(["--session", s, "--engine", e, "act", rich_ref, "type", "Hello Rich", "--clear"])
                rev = run_json(["--session", s, "--engine", e, "eval", "JSON.stringify(window.__richEvents)"])
                assert "beforeinput:" in rev["content"] and "Hello Rich" in rev["content"], rev

                f_scr = run_json(["--session", s, "--engine", e, "find", "--css", "#scrollbox"])
                scr_ref = f_scr["hits"][0]["ref"]
                sc = run_json(["--session", s, "--engine", e, "scroll", "down", "180", "--ref", scr_ref])
                top = sc.get("scrollTop", sc.get("scroll_top", 0))
                assert top >= 150, sc
                return f"react_input=ok contenteditable_beforeinput=ok inner_scroll_top={top}"

            check(f"{eng}_react_contenteditable_inner_scroll", test_modern_inputs_and_scroll_ref)

            def test_indexeddb_and_cache(e=eng, s=sess):
                run_json(["--session", s, "--engine", e, "open", f"{base}/storage-modern"])
                run_cli(["--session", s, "--engine", e, "eval", "window.__seedStorage()"])
                run_json(["--session", s, "--engine", e, "wait", "--text", "seeded", "--timeout", "4000"])
                idb = run_json(["--session", s, "--engine", e, "storage", "indexeddb", "list"])
                names = [d.get("name") for d in idb.get("databases", [])]
                assert "farsite_test_db" in names, idb
                run_json(["--session", s, "--engine", e, "storage", "indexeddb", "delete", "farsite_test_db"])
                idb2 = run_json(["--session", s, "--engine", e, "storage", "indexeddb", "list"])
                assert "farsite_test_db" not in [d.get("name") for d in idb2.get("databases", [])], idb2

                c1 = run_json(["--session", s, "--engine", e, "storage", "cache", "list"])
                cnames = [c.get("name") for c in c1.get("caches", [])]
                assert "farsite_cache_v1" in cnames, c1
                run_json(["--session", s, "--engine", e, "storage", "cache", "clear"])
                c2 = run_json(["--session", s, "--engine", e, "storage", "cache", "list"])
                assert c2.get("count", 0) == 0, c2
                return f"idb={names}->deleted cache={cnames}->cleared"

            check(f"{eng}_indexeddb_and_cache_storage", test_indexeddb_and_cache)
        finally:
            run_cli(["--session", sess, "session", "close"])

    # 6. Chrome `<a href>` real-website click navigation + back/forward
    def test_chrome_real_link_nav():
        sess = f"wg-chrome-nav-{os.getpid()}"
        try:
            m0 = run_json(["--session", sess, "open", "https://books.toscrape.com/"])
            assert "Books to Scrape" in m0.get("title", ""), m0
            f = run_json(["--session", sess, "find", "Travel", "--role", "link"])
            href_ref = f["hits"][0]["ref"]
            run_json(["--session", sess, "act", href_ref, "click"])
            m1 = run_json(["--session", sess, "map"])
            assert "travel" in m1.get("url", "").lower(), m1
            mb = run_json(["--session", sess, "back"])
            assert mb.get("url", "").rstrip("/") == "https://books.toscrape.com", mb
            mf = run_json(["--session", sess, "forward"])
            assert "travel" in mf.get("url", "").lower(), mf
            return f"navigated={m1['url']} back+forward=ok"
        finally:
            run_cli(["--session", sess, "session", "close"])

    check("chrome_real_website_link_click_and_history", test_chrome_real_link_nav)

    # 7. Headed Chrome smoke check for new `scene` + `scroll --ref` (when DISPLAY or macOS)
    if platform.system() == "Darwin" or os.environ.get("DISPLAY"):
        def test_chrome_headed_scene():
            sess = f"wg-headed-{os.getpid()}"
            try:
                run_json(["--session", sess, "--engine", "chrome", "open", "--headed", f"{base}/three"])
                th = run_json(["--session", sess, "--engine", "chrome", "scene"])
                assert th["adapter"] == "threejs" and th["count"] == 3, th
                return f"headed_three_nodes={th['count']}"
            finally:
                run_cli(["--session", sess, "session", "close"])

        check("chrome_headed_scene_smoke", test_chrome_headed_scene)

    server.shutdown()
    passed = sum(1 for _, ok, _ in results if ok)
    total = len(results)
    print(f"\nSUMMARY: {passed}/{total} passed")
    return 0 if passed == total else 1


if __name__ == "__main__":
    sys.exit(main())
