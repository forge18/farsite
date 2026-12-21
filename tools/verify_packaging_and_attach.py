#!/usr/bin/env python3
"""Offline checks for release packaging, security configuration, and Electron attach."""
from __future__ import annotations

import hashlib
import http.server
import os
import re
import shutil
import socket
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
    target = subprocess.check_output(["uname", "-m"], text=True).strip()
    arch = "aarch64" if target in ("arm64", "aarch64") else "x86_64"
    os_name = subprocess.check_output(["uname", "-s"], text=True).strip()
    platform = "apple-darwin" if os_name == "Darwin" else "unknown-linux-gnu"
    archive_name = f"farsite-{arch}-{platform}.tar.gz"
    served = work / "served"
    served.mkdir()
    binary = served / "farsite"
    binary.write_text("#!/bin/sh\nprintf 'farsite 1.0.0\\n'\n", encoding="utf-8")
    binary.chmod(0o755)
    archive = served / archive_name
    with tarfile.open(archive, "w:gz") as bundle:
        bundle.add(binary, arcname="farsite")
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
                installed = prefix / "farsite"
                require(installed.is_file() and os.access(installed, os.X_OK), "installer did not install executable")
                require(subprocess.check_output([str(installed)], text=True).strip() == "farsite 1.0.0", "installed binary failed")
        server.shutdown()
        thread.join()
    print("PASS installer local install and checksum rejection")


def config_checks() -> None:
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    formula = (ROOT / "packaging/homebrew/farsite.rb").read_text(encoding="utf-8")
    version = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', cargo)
    require(version and version.group(1) == "1.0.0", "workspace version is not 1.0.0")
    require(re.search(r'(?m)^\s*version\s+"1\.0\.0"', formula) is not None, "Homebrew version mismatch")
    for field in ('desc "', 'homepage "', 'version "', 'bin.install "farsite"'):
        require(field in formula, f"Homebrew formula missing {field}")
    if shutil.which("ruby"):
        check = subprocess.run(["ruby", "-c", str(ROOT / "packaging/homebrew/farsite.rb")], capture_output=True, text=True)
        require(check.returncode == 0, f"Ruby syntax invalid: {check.stderr}")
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


def electron_check(work: Path) -> None:
    electron = os.environ.get("ELECTRON_BIN") or shutil.which("electron")
    farsite = os.environ.get("FARSITE_BIN") or shutil.which("farsite") or str(Path.home() / ".cargo/bin/farsite")
    if not electron:
        print("SKIP (no Electron binary)")
        return
    require(Path(farsite).is_file() or shutil.which(farsite), "farsite CLI not found for Electron attach check")
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    profile = work / "electron-profile"
    process = subprocess.Popen([electron, "--headless", "--no-sandbox", f"--remote-debugging-port={port}", f"--user-data-dir={profile}", "about:blank"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError("Electron exited before CDP became available")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("Electron CDP endpoint did not start")
        result = subprocess.run([farsite, "--session", "verify-electron-attach", "--engine", "chrome", "--connect", f"http://127.0.0.1:{port}", "targets"], capture_output=True, text=True, timeout=20)
        require(result.returncode == 0 and '"count"' in result.stdout, f"farsite Electron attach failed: {result.stderr}")
        print("PASS farsite attach to Electron")
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def main() -> int:
    try:
        with tempfile.TemporaryDirectory(prefix="farsite-package-check-") as temporary:
            work = Path(temporary)
            installer_check(work)
            config_checks()
            electron_check(work)
        return 0
    except Exception as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
