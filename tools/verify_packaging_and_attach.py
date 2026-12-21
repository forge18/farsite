#!/usr/bin/env python3
"""Offline checks for release packaging, security configuration, and Electron attach."""
from __future__ import annotations

import hashlib
import http.server
import os
import re
import shutil
import socket
import ssl
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
try:
    import tomllib
except ModuleNotFoundError:
    try:
        import tomli as tomllib
    except ModuleNotFoundError:
        tomllib = None
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def installer_check(work: Path) -> None:
    if os.name == "nt":
        print("SKIP installer local install and checksum rejection (Unix scripts/install.sh on Windows)")
        return
    target = subprocess.check_output(["uname", "-m"], text=True).strip()
    arch = "aarch64" if target in ("arm64", "aarch64") else "x86_64"
    os_name = subprocess.check_output(["uname", "-s"], text=True).strip()
    platform = "apple-darwin" if os_name == "Darwin" else "unknown-linux-gnu"
    archive_name = f"farsite-web-{arch}-{platform}.tar.gz"
    served = work / "served"
    served.mkdir()
    binary = served / "farsite-web"
    binary.write_text("#!/bin/sh\nprintf 'farsite-web 1.0.0\\n'\n", encoding="utf-8")
    binary.chmod(0o755)
    archive = served / archive_name
    with tarfile.open(archive, "w:gz") as bundle:
        bundle.add(binary, arcname="farsite-web")
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    (served / "SHA256SUMS.txt").write_text(f"{checksum}  {archive_name}\n", encoding="utf-8")

    class QuietHandler(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *_args: object) -> None:
            pass

    handler = lambda *args, **kwargs: QuietHandler(*args, directory=str(served), **kwargs)
    with socketserver.TCPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        base = f"http://127.0.0.1:{server.server_address[1]}"
        shimdir = work / "shim"
        shimdir.mkdir()
        curl = shimdir / "curl"
        curl.write_text(
            "#!/usr/bin/env python3\nimport pathlib, sys, urllib.request\na=sys.argv; out=pathlib.Path(a[a.index('-o')+1]); url=a[-1]; base="
            + repr(base)
            + "\nwith urllib.request.urlopen(base+'/'+url.rsplit('/',1)[-1]) as r: out.write_bytes(r.read())\n",
            encoding="utf-8",
        )
        curl.chmod(0o755)
        path = f"{shimdir}{os.pathsep}{os.environ.get('PATH', '')}"
        install_script = ROOT / "scripts" / "install.sh"
        for bad in (False, True):
            if bad:
                (served / "SHA256SUMS.txt").write_text(f"{'0' * 64}  {archive_name}\n", encoding="utf-8")
            prefix = work / ("bad-prefix" if bad else "prefix")
            env = os.environ.copy()
            env.update(FARSITE_REPO="local/test", FARSITE_VERSION="v1.0.0", FARSITE_INSTALL_DIR=str(prefix), PATH=path)
            result = subprocess.run(["sh", str(install_script)], env=env, capture_output=True, text=True)
            if bad:
                require(result.returncode != 0, "installer accepted a bad checksum")
            else:
                require(result.returncode == 0, f"installer failed: {result.stderr}")
                installed = prefix / "farsite-web"
                require(installed.is_file() and os.access(installed, os.X_OK), "installer did not install executable")
                require(subprocess.check_output([str(installed)], text=True).strip() == "farsite-web 1.0.0", "installed binary failed")
        server.shutdown()
        thread.join()
    print("PASS installer local install and checksum rejection")


def config_checks() -> None:
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    formula = (ROOT / "packaging/homebrew/farsite-web.rb").read_text(encoding="utf-8")
    version = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', cargo)
    require(version and version.group(1) == "1.0.0", "workspace version is not 1.0.0")
    require(re.search(r'(?m)^\s*version\s+"1\.0\.0"', formula) is not None, "Homebrew version mismatch")
    for field in ('desc "', 'homepage "', 'version "', 'bin.install "farsite-web"'):
        require(field in formula, f"Homebrew formula missing {field}")
    if shutil.which("ruby"):
        check = subprocess.run(["ruby", "-c", str(ROOT / "packaging/homebrew/farsite-web.rb")], capture_output=True, text=True)
        require(check.returncode == 0, f"Ruby syntax invalid: {check.stderr}")
    winget_dir = ROOT / "packaging/winget/manifests/f/forge18/farsite-web/1.0.0"
    for name in ("forge18.farsite-web.yaml", "forge18.farsite-web.locale.en-US.yaml", "forge18.farsite-web.installer.yaml"):
        require((winget_dir / name).is_file(), f"Winget manifest missing {name}")
    require((ROOT / "scripts/install.ps1").is_file(), "Windows install.ps1 missing")
    release_wf = (ROOT / ".github/workflows/release-web.yml").read_text(encoding="utf-8")
    require("farsite-web-v*" in release_wf and "SHA256SUMS.txt" in release_wf, "release-web.yml missing tag trigger or checksums")
    require(not re.search(r"uses:\s+[^\s@]+@(main|master|latest)\b", release_wf), "release-web.yml has unpinned action reference")
    for doc in ("LICENSE-MIT", "LICENSE-APACHE", "CONTRIBUTING.md"):
        require((ROOT / doc).is_file(), f"required release file missing: {doc}")
    factory = (ROOT / "factory.yml").read_text(encoding="utf-8")
    for field in ("pipeline:", "stages:", "security:", "hygiene-and-lint:", "unit-and-protocol:", "live-browsers:", "release-build:"):
        require(field in factory, f"factory config missing {field}")
    workflow = (ROOT / ".github/workflows/security.yml").read_text(encoding="utf-8")
    require("jobs:" in workflow and "dependency-security:" in workflow and "cargo-deny-action@v2" in workflow, "security workflow missing required job/action")
    require(not re.search(r"uses:\s+[^\s@]+@(main|master|latest)\b", workflow), "security workflow has unpinned action reference")
    require(tomllib is not None, "TOML validation requires Python 3.11+ or tomli")
    deny = tomllib.loads((ROOT / "deny.toml").read_text(encoding="utf-8"))
    require(all(key in deny for key in ("advisories", "licenses", "bans", "sources")), "deny.toml missing required sections")
    if shutil.which("cargo-deny"):
        result = subprocess.run(["cargo", "deny", "check", "advisories", "bans", "licenses", "sources"], cwd=ROOT)
        require(result.returncode == 0, "cargo deny reported a failure")
    print("PASS formula, factory, workflow, and deny configuration")


def tls_material(work: Path) -> tuple[Path, Path, Path]:
    openssl = shutil.which("openssl") or next(
        (
            cand
            for cand in (
                "/usr/bin/openssl",
                r"C:\Program Files\Git\usr\bin\openssl.exe",
                r"C:\Program Files\Git\mingw64\bin\openssl.exe",
            )
            if Path(cand).is_file()
        ),
        "/usr/bin/openssl",
    )
    require(Path(openssl).is_file(), "openssl is required for live TLS checks")
    ca_key, ca_cert = work / "ca.key", work / "ca.pem"
    server_key, server_csr, server_cert = work / "server.key", work / "server.csr", work / "server.pem"
    client_key, client_csr, client_cert = work / "client.key", work / "client.csr", work / "client.pem"
    def run(*args: str) -> None:
        subprocess.run([openssl, *args], check=True, capture_output=True, text=True)
    run("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", str(ca_key), "-out", str(ca_cert), "-subj", "/CN=farsite-test-ca", "-days", "1")
    run("req", "-newkey", "rsa:2048", "-nodes", "-keyout", str(server_key), "-out", str(server_csr), "-subj", "/CN=localhost")
    run("req", "-newkey", "rsa:2048", "-nodes", "-keyout", str(client_key), "-out", str(client_csr), "-subj", "/CN=farsite-test-client")
    server_ext = work / "server.ext"
    server_ext.write_text("basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1,DNS:localhost\nextendedKeyUsage=serverAuth\n", encoding="utf-8")
    client_ext = work / "client.ext"
    client_ext.write_text("basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n", encoding="utf-8")
    run("x509", "-req", "-in", str(server_csr), "-CA", str(ca_cert), "-CAkey", str(ca_key), "-CAcreateserial", "-out", str(server_cert), "-days", "1", "-extfile", str(server_ext))
    run("x509", "-req", "-in", str(client_csr), "-CA", str(ca_cert), "-CAkey", str(ca_key), "-CAcreateserial", "-out", str(client_cert), "-days", "1", "-extfile", str(client_ext))
    return server_cert, server_key, client_cert


class PageHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        body = b"<!doctype html><title>farsite-live-transport-ok</title><main>farsite-live-transport-ok</main>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args: object) -> None:
        pass


class SocksHandler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        client = self.request
        if client.recv(2) != b"\x05\x01" or client.recv(1) != b"\x00":
            return
        client.sendall(b"\x05\x00")
        header = client.recv(4)
        if len(header) != 4 or header[1] != 1:
            return
        if header[3] == 3:
            size = client.recv(1)[0]
            host = client.recv(size).decode("ascii")
        elif header[3] == 1:
            host = socket.inet_ntoa(client.recv(4))
        else:
            return
        port = int.from_bytes(client.recv(2), "big")
        upstream = socket.create_connection(("127.0.0.1", port), timeout=5)
        client.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x00")
        relay(client, upstream)


def relay(left: socket.socket, right: socket.socket) -> None:
    import select
    sockets = [left, right]
    while True:
        ready, _, _ = select.select(sockets, [], [], 10)
        if not ready:
            return
        for source in ready:
            data = source.recv(65536)
            if not data:
                return
            (right if source is left else left).sendall(data)


class ConnectHandler(socketserver.BaseRequestHandler):
    def handle(self) -> None:
        request = self.request.recv(4096).split(b"\r\n", 1)[0].split()
        if len(request) != 3 or request[0] != b"CONNECT":
            return
        _host, port = request[1].decode("ascii").rsplit(":", 1)
        upstream = socket.create_connection(("127.0.0.1", int(port)), timeout=5)
        self.request.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        relay(self.request, upstream)


def live_transport_checks(work: Path) -> None:
    farsite = os.environ.get("FARSITE_BIN") or shutil.which("farsite-web") or shutil.which("farsite") or str(ROOT / "target/debug/farsite-web")
    require(Path(farsite).is_file() or shutil.which(farsite), "compiled farsite binary not found")
    cert, key, client_cert = tls_material(work)
    ca = work / "ca.pem"
    def https_server(require_client: bool = False) -> tuple[http.server.ThreadingHTTPServer, threading.Thread]:
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), PageHandler)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        if require_client:
            context.verify_mode = ssl.CERT_REQUIRED
            context.load_verify_locations(cafile=str(ca))
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, thread
    socket_path = work / "verify-transport.sock"
    def invoke(session: str, args: list[str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [farsite, "--socket", str(socket_path), "--session", session, *args],
            capture_output=True, text=True, timeout=30,
        )
    try:
        server, thread = https_server()
        try:
            url = f"https://127.0.0.1:{server.server_address[1]}/"
            require(invoke("tls-strict", ["open", url]).returncode != 0, "self-signed HTTPS unexpectedly succeeded without ignore flag")
            result = invoke("tls-ignore", ["--ignore-https-errors", "open", url])
            require(result.returncode == 0, f"self-signed HTTPS with ignore flag failed: {result.stdout} {result.stderr}")
        finally:
            server.shutdown(); server.server_close(); thread.join()
        server, thread = https_server(True)
        try:
            port = server.server_address[1]
            url = f"https://127.0.0.1:{port}/"
            require(invoke("mtls-none", ["--ignore-https-errors", "req", "GET", url]).returncode != 0, "mTLS unexpectedly succeeded without client certificate")
            result = invoke("mtls-ok", ["--client-cert", str(client_cert), "--client-key", str(work / "client.key"), "--ignore-https-errors", "req", "GET", url])
            require(result.returncode == 0 and "farsite-live-transport-ok" in result.stdout, f"mTLS with client certificate failed: {result.stdout} {result.stderr}")
        finally:
            server.shutdown(); server.server_close(); thread.join()
        page = http.server.ThreadingHTTPServer(("127.0.0.1", 0), PageHandler)
        page_thread = threading.Thread(target=page.serve_forever, daemon=True)
        page_thread.start()
        socks = socketserver.ThreadingTCPServer(("127.0.0.1", 0), SocksHandler)
        socks_thread = threading.Thread(target=socks.serve_forever, daemon=True)
        socks_thread.start()
        try:
            result = invoke("socks-live", ["--proxy", f"socks5://127.0.0.1:{socks.server_address[1]}", "open", f"http://socks-live.test:{page.server_address[1]}/"])
            require(result.returncode == 0 and "farsite-live-transport-ok" in result.stdout, f"SOCKS5 proxy check failed: {result.stdout} {result.stderr}")
        finally:
            socks.shutdown(); socks.server_close(); socks_thread.join()
            page.shutdown(); page.server_close(); page_thread.join()
        server, thread = https_server()
        proxy = socketserver.ThreadingTCPServer(("127.0.0.1", 0), ConnectHandler)
        proxy_thread = threading.Thread(target=proxy.serve_forever, daemon=True)
        proxy_thread.start()
        try:
            url = f"https://connect-tls.test:{server.server_address[1]}/"
            result = invoke("connect-live", ["--proxy", f"http://127.0.0.1:{proxy.server_address[1]}", "--ignore-https-errors", "open", url])
            require(result.returncode == 0 and "farsite-live-transport-ok" in result.stdout, f"HTTPS CONNECT proxy check failed: {result.stdout} {result.stderr}")
        finally:
            proxy.shutdown(); proxy.server_close(); proxy_thread.join()
            server.shutdown(); server.server_close(); thread.join()
    finally:
        subprocess.run([farsite, "--socket", str(socket_path), "daemon", "stop"], capture_output=True, text=True, timeout=10)
    print("PASS live ephemeral TLS, mTLS, SOCKS5, and HTTPS CONNECT")


def electron_check(work: Path) -> None:
    import json, urllib.request
    electron = os.environ.get("ELECTRON_BIN") or shutil.which("electron")
    farsite = os.environ.get("FARSITE_BIN") or shutil.which("farsite-web") or shutil.which("farsite") or str(ROOT / "target/debug/farsite-web")
    if not electron:
        print("SKIP (no Electron binary)")
        return
    require(Path(farsite).is_file() or shutil.which(farsite), "farsite CLI not found for Electron attach check")
    html = b"<!doctype html><title>Electron Live App</title><main><button id=btn onclick=\"this.textContent='ElectronClicked'\">PressMe</button></main>"
    class ElectronPage(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(200); self.send_header("Content-Type", "text/html; charset=utf-8"); self.send_header("Content-Length", str(len(html))); self.end_headers(); self.wfile.write(html)
        def log_message(self, *_args: object) -> None: pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), ElectronPage)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    app_js = work / "electron-main.js"
    app_js.write_text(f'const {{ app, BrowserWindow }} = require("electron");\napp.whenReady().then(() => {{ const w = new BrowserWindow({{ width: 800, height: 600, show: false }}); w.loadURL({json.dumps(url)}); }});\n', encoding="utf-8")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    profile = work / "electron-profile"
    sock = work / "electron-attach.sock"
    process = subprocess.Popen([electron, str(app_js), f"--remote-debugging-port={port}", f"--user-data-dir={profile}"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    def run(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([farsite, "--socket", str(sock), "--session", "verify-electron-attach", "--engine", "chrome", "--connect", f"http://127.0.0.1:{port}", *args], capture_output=True, text=True, timeout=20)
    try:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            require(process.poll() is None, "Electron exited before CDP became available")
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as response:
                    if any(url in item.get("url", "") for item in json.loads(response.read())):
                        break
            except Exception:
                time.sleep(0.15)
        else:
            raise RuntimeError("Electron BrowserWindow target did not appear")
        targets = run("--json", "targets")
        require(targets.returncode == 0 and url in targets.stdout, f"farsite Electron targets failed: {targets.stdout} {targets.stderr}")
        require(run("attach-target", "--url-match", url).returncode == 0, "farsite Electron attach-target failed")
        found = run("--json", "find", "PressMe")
        require(found.returncode == 0, f"farsite Electron find failed: {found.stdout} {found.stderr}")
        ref = json.loads(found.stdout)["value"]["hits"][0]["ref"]
        require(run("act", ref, "click").returncode == 0, "farsite Electron click failed")
        evaluated = run("eval", "document.querySelector('#btn').textContent")
        require(evaluated.returncode == 0 and "ElectronClicked" in evaluated.stdout, f"farsite Electron eval failed: {evaluated.stdout}")
        require(run("session", "detach").returncode == 0 and process.poll() is None, "Electron must remain alive after detach")
        print("PASS farsite attach to Electron")
    finally:
        subprocess.run([farsite, "--socket", str(sock), "daemon", "stop"], capture_output=True, text=True, timeout=10)
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        server.shutdown(); server.server_close(); thread.join()


def webkit_webdriver_check(work: Path) -> None:
    import json, urllib.request
    driver = shutil.which("safaridriver") or shutil.which("WebKitWebDriver")
    farsite = os.environ.get("FARSITE_BIN") or shutil.which("farsite-web") or shutil.which("farsite") or str(ROOT / "target/debug/farsite-web")
    if not driver:
        print("SKIP (no WebKit WebDriver binary)")
        return
    if Path(driver).name == "safaridriver":
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        drv = subprocess.Popen([driver, "-p", str(port)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(0.8)
        enabled = False
        try:
            req = urllib.request.Request(f"http://127.0.0.1:{port}/session", data=b'{"capabilities":{}}', headers={"Content-Type": "application/json"})
            with urllib.request.urlopen(req, timeout=8) as resp:
                sid = json.loads(resp.read()).get("value", {}).get("sessionId")
                enabled = bool(sid)
                if sid:
                    urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/session/{sid}", method="DELETE"), timeout=5)
        except Exception:
            enabled = False
        finally:
            drv.terminate(); drv.wait(timeout=5)
        if not enabled:
            print("SKIP (safaridriver not enabled)")
            return
    html = b"<!doctype html><title>WebKit WebDriver Live</title><main><button id=go onclick=\"this.textContent='Clicked'\">Ready</button><input id=inp></main>"
    class WdPage(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(200); self.send_header("Content-Type", "text/html; charset=utf-8"); self.send_header("Content-Length", str(len(html))); self.end_headers(); self.wfile.write(html)
        def log_message(self, *_args: object) -> None: pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), WdPage)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    sock = work / "webkit-wd.sock"
    env = dict(os.environ, FARSITE_WEBKIT_WEBDRIVER="1")
    def run(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([farsite, "--socket", str(sock), "--session", "webkit-wd-live", "--engine", "webkit", *args], env=env, capture_output=True, text=True, timeout=30)
    try:
        require(run("open", url).returncode == 0, "WebKit WebDriver open failed")
        ref = json.loads(run("--json", "find", "Ready").stdout)["value"]["hits"][0]["ref"]
        require(run("act", ref, "click").returncode == 0, "WebKit WebDriver click failed")
        require("Clicked" in run("eval", "document.querySelector('#go').textContent").stdout, "WebKit WebDriver click did not mutate DOM")
        iref = json.loads(run("--json", "find", "--css", "#inp").stdout)["value"]["hits"][0]["ref"]
        require(run("act", iref, "type", "wd-typed").returncode == 0, "WebKit WebDriver type failed")
        require("wd-typed" in run("eval", "document.querySelector('#inp').value").stdout, "WebKit WebDriver type did not mutate input")
        shot = work / "webkit-wd.png"
        require(run("shot", "--out", str(shot)).returncode == 0 and shot.is_file() and shot.stat().st_size > 100, "WebKit WebDriver screenshot failed")
        print(f"PASS live WebKit WebDriver ({Path(driver).name})")
    finally:
        subprocess.run([farsite, "--socket", str(sock), "daemon", "stop"], env=env, capture_output=True, text=True, timeout=10)
        server.shutdown(); server.server_close(); thread.join()


def tauri_webdriver_check(work: Path) -> None:
    import json
    farsite = os.environ.get("FARSITE_BIN") or shutil.which("farsite-web") or shutil.which("farsite") or str(ROOT / "target/debug/farsite-web")
    seen_caps: list[dict] = []
    class MockTauriDriver(http.server.BaseHTTPRequestHandler):
        def _send(self, value: object) -> None:
            raw = json.dumps({"value": value}).encode()
            self.send_response(200); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(raw))); self.end_headers(); self.wfile.write(raw)
        def do_GET(self) -> None:
            self._send({"ready": True} if self.path == "/status" else None)
        def do_DELETE(self) -> None:
            self._send(None)
        def do_POST(self) -> None:
            size = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(size) or b"{}")
            if self.path == "/session":
                seen_caps.append(body)
                self._send({"sessionId": "tauri-sess-1", "capabilities": {}})
            elif self.path.endswith("/execute/sync"):
                script = body.get("script", "")
                if "__farsiteCollectSnapshot(" in script and script.startswith("return "):
                    self._send(json.dumps({"url": "tauri://localhost/", "title": "Tauri App", "viewport": [800, 600], "nodes": [], "dirty_ids": [], "removed_refs": [], "iframe_rects": []}))
                else:
                    self._send("ok")
            elif self.path.endswith("/execute/async"):
                script = body.get("script", "")
                self._send({"ok": True, "value": "true" if "document.readyState" in script else "Tauri App"})
            else:
                self._send(None)
        def log_message(self, *_args: object) -> None: pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockTauriDriver)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    sock = work / "tauri-wd.sock"
    app_path = str(work / "demo-tauri-app")
    env = dict(os.environ, FARSITE_TAURI_APP=app_path)
    def run(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([farsite, "--socket", str(sock), "--session", "tauri-wd", "--engine", "webkit", "--connect", f"http://127.0.0.1:{server.server_address[1]}", *args], env=env, capture_output=True, text=True, timeout=20)
    try:
        opened = run("open", "http://127.0.0.1/")
        require(opened.returncode == 0, f"Tauri WebDriver open failed: {opened.stdout} {opened.stderr}")
        require(seen_caps and seen_caps[0]["capabilities"]["alwaysMatch"].get("tauri:options") == {"application": app_path}, f"missing tauri:options in {seen_caps}")
        evaluated = run("eval", "document.title")
        require(evaluated.returncode == 0 and "Tauri App" in evaluated.stdout, f"Tauri eval failed: {evaluated.stdout}")
        print("PASS Tauri WebDriver capability forwarding (FARSITE_TAURI_APP)")
    finally:
        subprocess.run([farsite, "--socket", str(sock), "daemon", "stop"], env=env, capture_output=True, text=True, timeout=10)
        server.shutdown(); server.server_close(); thread.join()


def main() -> int:
    try:
        with tempfile.TemporaryDirectory(prefix="farsite-package-check-") as temporary:
            work = Path(temporary)
            installer_check(work)
            config_checks()
            live_transport_checks(work)
            tauri_webdriver_check(work)
            webkit_webdriver_check(work)
            electron_check(work)
        return 0
    except Exception as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
