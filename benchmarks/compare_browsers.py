#!/usr/bin/env python3
"""Reproducible 5-tool local benchmark matching the 'How Farsite compares' matrix:
  1. farsite-web (CLI & persistent stdio)
  2. playwright-cli (Playwright)
  3. Stagehand (@browserbasehq/stagehand local Chrome + page.snapshot())
  4. Puppeteer (puppeteer + page.accessibility.snapshot())
  5. WebdriverIO (webdriverio + getPageSource())

Serves two deterministic fixtures on 127.0.0.1:
  - /form      (~25-element workspace settings form)
  - /dashboard (500-row orders table + interactive Save button)

Writes raw results to benchmarks/browser_comparison.json.
"""
from __future__ import annotations

import http.server
import json
import os
import platform
import re
import shutil
import socketserver
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT_JSON = ROOT / "benchmarks" / "browser_comparison.json"
JS_HELPER = ROOT / "benchmarks" / "run_js_competitors.mjs"
WARM_RUNS = 5


def build_form_html() -> bytes:
    html = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Workspace Settings</title></head>
<body>
  <header><nav><a href="/home">Home</a> <a href="/team">Team</a> <a href="/billing">Billing</a> <a href="/security">Security</a></nav></header>
  <main>
    <h1>Workspace Settings</h1>
    <form id="settings" onsubmit="event.preventDefault(); document.getElementById('status').textContent='Saved '+(++window.__c)">
      <label for="name">Workspace Name</label><input id="name" name="name" value="Acme Corp" />
      <label for="slug">Slug</label><input id="slug" name="slug" value="acme" />
      <label for="email">Billing Email</label><input id="email" name="email" value="ops@acme.test" />
      <label for="region">Region</label>
      <select id="region" name="region"><option value="us">US East</option><option value="eu">EU West</option><option value="ap">AP South</option></select>
      <label for="tz">Timezone</label>
      <select id="tz" name="tz"><option>UTC</option><option>America/Chicago</option><option>Europe/London</option></select>
      <label><input type="checkbox" id="alerts" checked /> Email alerts</label>
      <label><input type="checkbox" id="audit" checked /> Audit logs</label>
      <label><input type="checkbox" id="sso" /> Require SSO</label>
      <label for="notes">Notes</label><textarea id="notes">Production workspace</textarea>
      <button id="save-btn" type="submit">Save Changes</button>
      <button type="button">Cancel</button>
    </form>
    <p id="status">Idle</p>
  </main>
  <script>window.__c = 0;</script>
</body></html>"""
    return html.encode("utf-8")


def build_dashboard_html(rows: int = 500) -> bytes:
    trs = []
    for i in range(1, rows + 1):
        status = "Shipped" if i % 3 == 0 else ("Pending" if i % 3 == 1 else "Processing")
        trs.append(
            f'<tr><td>ORD-{1000 + i}</td><td>Customer {i}</td>'
            f'<td>${(i * 17) % 900 + 10}.00</td><td>{status}</td>'
            f'<td><button class="row-btn" data-id="{i}">Inspect</button></td></tr>'
        )
    html = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Orders Dashboard</title></head>
<body>
  <header><nav><a href="/a">Overview</a> <a href="/b">Orders</a> <a href="/c">Settings</a></nav></header>
  <main>
    <h1>Orders ({rows})</h1>
    <button id="save-btn" onclick="document.getElementById('status').textContent='Saved '+(++window.__c)">Save Changes</button>
    <p id="status">Idle</p>
    <table><thead><tr><th>ID</th><th>Customer</th><th>Total</th><th>Status</th><th>Action</th></tr></thead>
    <tbody>{''.join(trs)}</tbody></table>
  </main>
  <script>window.__c = 0;</script>
</body></html>"""
    return html.encode("utf-8")


def start_fixture_server(routes: dict[str, bytes]) -> tuple[socketserver.TCPServer, str]:
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            path = self.path.split("?", 1)[0]
            body = routes.get(path, routes["/dashboard"])
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args: object) -> None:
            pass

    server = socketserver.TCPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"


def timed(cmd: list[str], cwd: Path) -> tuple[float, subprocess.CompletedProcess[str]]:
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=60)
    ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode != 0:
        raise RuntimeError(f"{cmd} failed ({proc.returncode}): {proc.stdout}\n{proc.stderr}")
    return ms, proc


def est_tokens(text: str) -> int:
    return (len(text) + 3) // 4


def first_ref(find_stdout: str) -> str:
    data = json.loads(find_stdout)
    val = data.get("value", data)
    items = val.get("hits") or val.get("matches") or []
    if not items:
        raise RuntimeError(f"No find hits in: {find_stdout[:200]}")
    return items[0]["ref"]


def measure_farsite_fixture(farsite_bin: str, url: str, work: Path, measure_warm: bool) -> dict[str, object]:
    sock = work / f"farsite-{url.rsplit('/', 1)[-1]}.sock"
    base = [farsite_bin, "--socket", str(sock), "--session", "bench"]
    try:
        cold_ms, open_res = timed([*base, "open", url], work)
        _, map_res = timed([*base, "map"], work)
        _, find_out = timed([*base, "--json", "find", "Save Changes", "--role", "button"], work)
        btn_ref = first_ref(find_out.stdout)
        _, find_text = timed([*base, "find", "Save Changes", "--role", "button"], work)
        _, click_verify = timed([*base, "act", btn_ref, "click", "--expect", "text~Saved"], work)
        task_text = open_res.stdout + find_text.stdout + click_verify.stdout

        result: dict[str, object] = {
            "cold_start_ms": round(cold_ms, 1),
            "snapshot_bytes": len(map_res.stdout.encode("utf-8")),
            "snapshot_est_tokens": est_tokens(map_res.stdout),
            "task_3step_bytes": len(task_text.encode("utf-8")),
            "task_3step_est_tokens": est_tokens(task_text),
        }
        if not measure_warm:
            return result

        _, fout0 = timed([*base, "--json", "find", "Save Changes", "--role", "button"], work)
        btn_ref = first_ref(fout0.stdout)
        map_ms, goto_ms, eval_ms, click_ms, shot_ms = [], [], [], [], []
        for i in range(WARM_RUNS):
            ms, _ = timed([*base, "map"], work)
            map_ms.append(ms)
            ms, _ = timed([*base, "eval", "1 + 1"], work)
            eval_ms.append(ms)
            ms, _ = timed([*base, "act", btn_ref, "click"], work)
            click_ms.append(ms)
            _, fout = timed([*base, "--json", "find", "Save Changes", "--role", "button"], work)
            btn_ref = first_ref(fout.stdout)
            ms, _ = timed([*base, "shot", "--out", str(work / f"farsite-{i}.png")], work)
            shot_ms.append(ms)
            ms, _ = timed([*base, "goto", f"{url}?r={i}"], work)
            goto_ms.append(ms)
            _, fout = timed([*base, "--json", "find", "Save Changes", "--role", "button"], work)
            btn_ref = first_ref(fout.stdout)

        stdio_map_ms, stdio_eval_ms = [], []
        proc = subprocess.Popen(
            [*base, "--json", "stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=work,
        )
        assert proc.stdin and proc.stdout
        try:
            proc.stdin.write("eval 1\n")
            proc.stdin.flush()
            proc.stdout.readline()
            for _ in range(WARM_RUNS):
                t0 = time.perf_counter()
                proc.stdin.write("map\n")
                proc.stdin.flush()
                proc.stdout.readline()
                stdio_map_ms.append((time.perf_counter() - t0) * 1000.0)
                t0 = time.perf_counter()
                proc.stdin.write("eval 1+1\n")
                proc.stdin.flush()
                proc.stdout.readline()
                stdio_eval_ms.append((time.perf_counter() - t0) * 1000.0)
        finally:
            proc.stdin.close()
            proc.wait(timeout=10)

        result["warm_median_ms"] = {
            "perceive": round(statistics.median(map_ms), 1),
            "perceive_stdio": round(statistics.median(stdio_map_ms), 1),
            "navigate": round(statistics.median(goto_ms), 1),
            "click": round(statistics.median(click_ms), 1),
            "eval": round(statistics.median(eval_ms), 1),
            "eval_stdio": round(statistics.median(stdio_eval_ms), 1),
            "screenshot": round(statistics.median(shot_ms), 1),
        }
        return result
    finally:
        subprocess.run([farsite_bin, "--socket", str(sock), "daemon", "stop"], capture_output=True, timeout=15)


def read_snapshot_text(stdout: str, work: Path) -> str:
    for token in stdout.replace("(", " ").replace(")", " ").split():
        if token.endswith(".yml") or token.endswith(".yaml"):
            p = (work / token) if not Path(token).is_absolute() else Path(token)
            if p.is_file():
                return p.read_text(encoding="utf-8", errors="replace")
    return stdout


def extract_ref_from_text(text: str) -> str:
    for line in text.splitlines():
        if "Save Changes" in line:
            m = re.search(r"\[ref=([^\]]+)\]", line)
            if m:
                return m.group(1)
    raise RuntimeError(f"Could not locate Save Changes ref in snapshot: {text[:400]}")


def measure_pw_cli_fixture(pw_cli: str, url: str, work: Path, tag: str, measure_warm: bool) -> dict[str, object]:
    session = f"bench-{tag}-{os.getpid()}"
    base = [pw_cli, f"-s={session}"]
    pw_dir = work / f"pw-{tag}"
    pw_dir.mkdir()
    try:
        cold_ms, open_res = timed([*base, "open", url], pw_dir)
        _, snap_res = timed([*base, "snapshot"], pw_dir)
        snap_text = read_snapshot_text(snap_res.stdout, pw_dir)
        btn_ref = extract_ref_from_text(snap_text)
        _, click_res = timed([*base, "click", btn_ref], pw_dir)
        _, verify_res = timed([*base, "snapshot"], pw_dir)
        verify_text = read_snapshot_text(verify_res.stdout, pw_dir)
        task_text = open_res.stdout + snap_text + click_res.stdout + verify_text

        result: dict[str, object] = {
            "cold_start_ms": round(cold_ms, 1),
            "snapshot_bytes": len(snap_text.encode("utf-8")),
            "snapshot_est_tokens": est_tokens(snap_text),
            "task_3step_bytes": len(task_text.encode("utf-8")),
            "task_3step_est_tokens": est_tokens(task_text),
        }
        if not measure_warm:
            return result

        snap_ms, goto_ms, eval_ms, click_ms, shot_ms = [], [], [], [], []
        for i in range(WARM_RUNS):
            ms, sres = timed([*base, "snapshot"], pw_dir)
            snap_ms.append(ms)
            btn_ref = extract_ref_from_text(read_snapshot_text(sres.stdout, pw_dir))
            ms, _ = timed([*base, "eval", "1 + 1"], pw_dir)
            eval_ms.append(ms)
            ms, _ = timed([*base, "click", btn_ref], pw_dir)
            click_ms.append(ms)
            ms, _ = timed([*base, "screenshot", f"--filename={pw_dir / f'pw-{i}.png'}"], pw_dir)
            shot_ms.append(ms)
            ms, _ = timed([*base, "goto", f"{url}?r={i}"], pw_dir)
            goto_ms.append(ms)

        result["warm_median_ms"] = {
            "perceive": round(statistics.median(snap_ms), 1),
            "navigate": round(statistics.median(goto_ms), 1),
            "click": round(statistics.median(click_ms), 1),
            "eval": round(statistics.median(eval_ms), 1),
            "screenshot": round(statistics.median(shot_ms), 1),
        }
        return result
    finally:
        subprocess.run([*base, "close"], cwd=pw_dir, capture_output=True, timeout=15)


def detect_chrome_path(farsite_bin: str) -> str:
    raw = subprocess.check_output([farsite_bin, "--json", "install", "--list"], text=True)
    for b in json.loads(raw)["value"]["browsers"]:
        if b["engine"] == "chrome" and b.get("installed") and b.get("path"):
            return b["path"]
    raise SystemExit("Chrome binary not found via farsite-web install --list")


def main() -> None:
    farsite_bin = os.environ.get("FARSITE_BIN") or shutil.which("farsite-web")
    pw_cli = shutil.which("playwright-cli")
    node = shutil.which("node")
    if not farsite_bin or not pw_cli or not node:
        raise SystemExit("farsite-web, playwright-cli, and node must be in PATH")

    chrome_path = detect_chrome_path(farsite_bin)
    farsite_ver = subprocess.check_output([farsite_bin, "--version"], text=True).strip()
    pw_cli_ver = subprocess.check_output([pw_cli, "--version"], text=True).strip()
    cpu = (
        subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True).strip()
        if platform.system() == "Darwin"
        else platform.processor()
    )

    server, base_url = start_fixture_server({
        "/form": build_form_html(),
        "/dashboard": build_dashboard_html(500),
    })
    try:
        with tempfile.TemporaryDirectory(prefix="farsite-bench5-") as tmp:
            work = Path(tmp)
            fs_form = measure_farsite_fixture(farsite_bin, f"{base_url}/form", work, False)
            fs_dash = measure_farsite_fixture(farsite_bin, f"{base_url}/dashboard", work, True)
            pw_form = measure_pw_cli_fixture(pw_cli, f"{base_url}/form", work, "form", False)
            pw_dash = measure_pw_cli_fixture(pw_cli, f"{base_url}/dashboard", work, "dash", True)

            js_proc = subprocess.run(
                [node, str(JS_HELPER), base_url, chrome_path, str(work), str(WARM_RUNS)],
                capture_output=True, text=True, timeout=180,
            )
            if js_proc.returncode != 0:
                raise RuntimeError(f"JS competitors failed:\n{js_proc.stdout}\n{js_proc.stderr}")
            js = json.loads(js_proc.stdout)
    finally:
        server.shutdown()

    results = {
        "date": time.strftime("%Y-%m-%d"),
        "environment": {
            "os": f"{platform.system()} {platform.release()}",
            "arch": platform.machine(),
            "cpu": cpu,
            "tools": {
                "farsite_web": farsite_ver,
                "playwright_cli": pw_cli_ver,
                "stagehand": js["stagehand"]["version"],
                "puppeteer": js["puppeteer"]["version"],
                "webdriverio": js["webdriverio"]["version"],
            },
            "token_method": "ceil(chars / 4) from exact captured output per tool",
            "warm_runs": WARM_RUNS,
        },
        "fixtures": {
            "form_25": {
                "description": "25-element workspace settings form on 127.0.0.1",
                "farsite_web": fs_form,
                "playwright_cli": pw_form,
                "stagehand": js["stagehand"]["form_25"],
                "puppeteer": js["puppeteer"]["form_25"],
                "webdriverio": js["webdriverio"]["form_25"],
            },
            "dashboard_500": {
                "description": "500-row orders table + interactive button on 127.0.0.1",
                "farsite_web": fs_dash,
                "playwright_cli": pw_dash,
                "stagehand": js["stagehand"]["dashboard_500"],
                "puppeteer": js["puppeteer"]["dashboard_500"],
                "webdriverio": js["webdriverio"]["dashboard_500"],
            },
        },
    }
    OUT_JSON.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
