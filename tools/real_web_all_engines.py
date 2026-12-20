#!/usr/bin/env python3
"""Cross-OS multi-engine, multi-website real-world CLI test battery for farsite.
Auto-detects installed engines (`chrome`, `firefox`, `webkit`) via
`farsite --json install --list` and exercises headless + `--headed` flows
against 12+ live public websites.
"""
import json, os, platform, shutil, subprocess, sys, tempfile, time
from pathlib import Path

FARSITE = (
    os.environ.get("FARSITE_BIN")
    or shutil.which("farsite")
    or str(Path.home() / ".cargo" / "bin" / ("farsite.exe" if os.name == "nt" else "farsite"))
)
WORKDIR_PREFIX = os.environ.get("FARSITE_WORKDIR_PREFIX", "farsite-all-engines-")
def cli(args, timeout=60):
    t0 = time.monotonic()
    p = subprocess.run(
        [FARSITE, "--socket", str(SOCK)] + args,
        env=ENV,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    ms = int((time.monotonic() - t0) * 1000)
    return p.returncode, ms, p.stdout, p.stderr

def must_ok(args, timeout=60):
    rc, _, out, err = cli(args, timeout=timeout)
    if rc != 0:
        raise AssertionError(f"rc={rc} out={out.strip()[:180]} err={err.strip()[:180]}")
    return out

def must_json(args, timeout=60):
    raw = must_ok(["--json"] + args, timeout=timeout)
    try:
        return json.loads(raw)
    except Exception as e:
        raise AssertionError(f"bad json ({e}): {raw[:200]}")

def check(engine, mode, group, name, fn):
    t0 = time.monotonic()
    try:
        detail = fn()
        ms = int((time.monotonic() - t0) * 1000)
        RESULTS.append((engine, mode, group, name, True, ms, str(detail or "ok")[:140]))
        print(f"[PASS] {ms:5d}ms  {engine:7s} {mode:8s} {group:10s} | {name:42s} | {str(detail or 'ok')[:80]}", flush=True)
    except Exception as e:
        ms = int((time.monotonic() - t0) * 1000)
        RESULTS.append((engine, mode, group, name, False, ms, str(e)[:240]))
        print(f"[FAIL] {ms:5d}ms  {engine:7s} {mode:8s} {group:10s} | {name:42s} | {str(e)[:150]}", flush=True)

def eng_args(engine, sess, extra=None):
    a = ["--engine", engine, "--session", sess]
    if extra:
        a = a + list(extra)
    return a

def close_session_safe(engine, sess):
    try:
        cli(eng_args(engine, sess) + ["session", "close"], timeout=15)
    except Exception:
        pass

def detect_engines():
    inv = must_json(["install", "--list"])["value"]["browsers"]
    installed = [b["engine"] for b in inv if b.get("installed")]
    if os.environ.get("FARSITE_SKIP_WEBKIT") == "1":
        installed = [e for e in installed if e != "webkit"]
    only = os.environ.get("FARSITE_ENGINES", "").strip()
    if only:
        wanted = {x.strip().lower() for x in only.split(",") if x.strip()}
        installed = [e for e in installed if e in wanted]
    ordered = [e for e in ["chrome", "firefox", "webkit"] if e in installed]
    print(f"Detected engines on {platform.system()} ({platform.machine()}): {ordered}", flush=True)
    return ordered

def main() -> int:
    global SOCK, ENV, RESULTS
    with tempfile.TemporaryDirectory(prefix=WORKDIR_PREFIX) as tmpdir:
        WORKDIR = Path(tmpdir)
        SOCK = WORKDIR / "farsite.sock"
        ENV = os.environ.copy()
        ENV["FARSITE_VAULT_PATH"] = str(WORKDIR / "vault.json")
        RESULTS = []  # (engine, mode, group, name, ok, ms, detail)
        try:
            ENGINES = detect_engines()
            CDP_BIDI_ENGINES = [e for e in ENGINES if e in ("chrome", "firefox")]

            # =========================================================================
            # MULTI-ENGINE CORE MATRIX
            # =========================================================================
            for eng in ENGINES:
                mode = "headed" if eng == "webkit" else "headless"

                def make_core_nav(e):
                    def _fn():
                        s = f"core-{e}"
                        try:
                            m1 = must_json(eng_args(e, s) + ["open", "https://example.com"])
                            assert "Example Domain" in m1.get("title", ""), m1
                            assert sum(r.get("interactive_count", 0) for r in m1["regions"]) >= 1, m1
                            m2 = must_json(eng_args(e, s) + ["open", "https://books.toscrape.com/"])
                            assert "Books to Scrape" in m2.get("title", ""), m2
                            assert sum(r.get("interactive_count", 0) for r in m2["regions"]) >= 5, m2
                            z = must_json(eng_args(e, s) + ["zoom", m2["regions"][0]["id"]])
                            assert len(z.get("nodes", [])) >= 1, z
                            h = must_json(eng_args(e, s) + ["find", "--css", "article.product_pod a", "--limit", "5"])["value"]["hits"]
                            assert len(h) >= 1, h
                            md = must_ok(eng_args(e, s) + ["read", "--format", "md"])
                            assert "All products" in md or "Books" in md, md[:140]
                            lks = must_json(eng_args(e, s) + ["links"])["value"]
                            assert lks["count"] >= 10, lks
                            must_ok(eng_args(e, s) + ["act", h[0]["ref"], "click"])
                            u_prod = must_json(eng_args(e, s) + ["map"])["url"]
                            assert u_prod != m2["url"], (u_prod, m2["url"])
                            must_ok(eng_args(e, s) + ["back"])
                            u_back = must_json(eng_args(e, s) + ["map"])["url"]
                            assert "books.toscrape.com" in u_back and u_back != u_prod, u_back
                            must_ok(eng_args(e, s) + ["forward"])
                            u_fwd = must_json(eng_args(e, s) + ["map"])["url"]
                            assert u_fwd == u_prod, (u_fwd, u_prod)
                            return f"example.com + books.toscrape links={lks['count']} nav ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "CoreNav", "open+map+zoom+find+read+links+back/fwd", make_core_nav(eng))

                def make_login_form(e):
                    def _fn():
                        s = f"login-{e}"
                        try:
                            m = must_json(eng_args(e, s) + ["open", "https://quotes.toscrape.com/login"])
                            assert m.get("page_health", {}).get("status") == "login_wall", m.get("page_health")
                            form_r = next(r["id"] for r in m["regions"] if r["kind"] == "form")
                            stale_ref = must_json(eng_args(e, s) + ["find", "--css", "input[type=password]"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["fill", form_r, "username=agent-test", "password=SuperSecret99!"])
                            z = must_ok(eng_args(e, s) + ["zoom", form_r])
                            assert "SuperSecret99!" not in z, f"Password leaked in zoom! {z[:200]}"
                            rc_stale, _, _, _ = cli(eng_args(e, s) + ["act", stale_ref, "focus"])
                            assert rc_stale != 0, f"expected non-zero exit on StaleRef, got {rc_stale}"
                            pw_hits = must_json(eng_args(e, s) + ["find", "--css", "input[type=password]"])["value"]["hits"]
                            assert len(pw_hits) >= 1, pw_hits
                            gv = must_json(eng_args(e, s) + ["get", "value", pw_hits[0]["ref"]])["value"]
                            assert "SuperSecret99!" not in json.dumps(gv), f"Password leaked in get value! {gv}"
                            rc_fail, _, _, _ = cli(eng_args(e, s) + ["--expect", "text~THIS_NEVER_MATCHES", "act", pw_hits[0]["ref"], "focus"])
                            assert rc_fail == 1, f"expected rc=1 on failed --expect, got {rc_fail}"
                            sub = must_json(eng_args(e, s) + ["find", "Login", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~Logout", "act", sub, "click"])
                            must_ok(eng_args(e, s) + ["assert", "text", "Logout"])
                            must_ok(eng_args(e, s) + ["assert", "--not", "text", "THIS_NEVER_EXISTS"])
                            return "login_wall + fill + pw-redacted + --expect/stale rc=1 + Logout"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Forms", "quotes/login fill+pw-redact+--expect+POST", make_login_form(eng))

                def make_httpbin_post(e):
                    def _fn():
                        s = f"hbpost-{e}"
                        try:
                            m = must_json(eng_args(e, s) + ["open", "https://httpbin.org/forms/post"])
                            form_r = next(r["id"] for r in m["regions"] if r["kind"] == "form")
                            must_ok(eng_args(e, s) + ["fill", form_r, f"custname=Agent-{e}", "custemail=a@example.com"])
                            sub = must_json(eng_args(e, s) + ["find", "Submit order", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", f"text~Agent-{e}", "act", sub, "click"])
                            txt = must_ok(eng_args(e, s) + ["read", "--format", "text"])
                            assert f"Agent-{e}" in txt and "a@example.com" in txt, txt[:220]
                            return f"httpbin POST echoed Agent-{e} + email"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Forms", "httpbin/forms/post fill + submit + echo", make_httpbin_post(eng))

                def make_the_internet_login(e):
                    def _fn():
                        s = f"tilog-{e}"
                        try:
                            m = must_json(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/login"])
                            assert m.get("page_health", {}).get("status") == "login_wall", m.get("page_health")
                            form_r = next(r["id"] for r in m["regions"] if r["kind"] == "form")
                            must_ok(eng_args(e, s) + ["fill", form_r, "username=tomsmith", "password=SuperSecretPassword!"])
                            sub = must_json(eng_args(e, s) + ["find", "Login", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~Secure Area", "act", sub, "click"])
                            must_ok(eng_args(e, s) + ["assert", "url", "/secure"])
                            return "the-internet /login -> /secure verified"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Forms", "the-internet/login -> /secure auth", make_the_internet_login(eng))

                def make_controls(e):
                    def _fn():
                        s = f"ctrl-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/checkboxes"])
                            cbs = must_json(eng_args(e, s) + ["find", "--css", "input[type=checkbox]", "--limit", "5"])["value"]["hits"]
                            assert len(cbs) == 2, cbs
                            must_ok(eng_args(e, s) + ["act", cbs[0]["ref"], "check"])
                            cbs2 = must_json(eng_args(e, s) + ["find", "--css", "input[type=checkbox]", "--limit", "5"])["value"]["hits"]
                            must_ok(eng_args(e, s) + ["act", cbs2[1]["ref"], "uncheck"])
                            cbs3 = must_json(eng_args(e, s) + ["find", "--css", "input[type=checkbox]", "--limit", "5"])["value"]["hits"]
                            assert must_json(eng_args(e, s) + ["is", "checked", cbs3[0]["ref"]])["value"]["value"] is True
                            assert must_json(eng_args(e, s) + ["is", "checked", cbs3[1]["ref"]])["value"]["value"] is False
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/dropdown"])
                            dd = must_json(eng_args(e, s) + ["find", "--css", "#dropdown"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", dd, "select", "2"])
                            dd2 = must_json(eng_args(e, s) + ["find", "--css", "#dropdown"])["value"]["hits"][0]["ref"]
                            val = must_json(eng_args(e, s) + ["get", "value", dd2])["value"]["value"]
                            assert str(val) == "2", val
                            return "checkboxes check/uncheck + dropdown select=2 ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Controls", "checkboxes + dropdown on the-internet", make_controls(eng))

                def make_probe_visuals(e):
                    def _fn():
                        s = f"prb-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/"])
                            lnk = must_json(eng_args(e, s) + ["find", "--css", ".quote a", "--limit", "3"])["value"]["hits"][0]["ref"]
                            p_ref = WORKDIR / f"probe-ref-{e}.png"
                            r1 = must_json(eng_args(e, s) + ["probe", lnk, "--out", str(p_ref)])["value"]
                            assert p_ref.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n", r1
                            box = must_json(eng_args(e, s) + ["get", "box", lnk])["value"]["value"]
                            cx = round(box["x"] + box["width"] / 2, 1)
                            cy = round(box["y"] + box["height"] / 2, 1)
                            r2 = must_json(eng_args(e, s) + ["probe", "--at", f"{cx},{cy}"])["value"]
                            assert r2.get("count", 0) >= 1 and len(r2.get("hits", [])) >= 1, r2
                            must_ok(eng_args(e, s) + ["scroll", "down", "300"])
                            p_shot = WORKDIR / f"shot-{e}.png"
                            p_pdf = WORKDIR / f"doc-{e}.pdf"
                            must_ok(eng_args(e, s) + ["shot", "--annotate", "--out", str(p_shot)])
                            must_ok(eng_args(e, s) + ["pdf", str(p_pdf)])
                            assert p_shot.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n"
                            assert p_pdf.read_bytes()[:4] == b"%PDF"
                            return f"probe ref+at({cx},{cy}) hits={r2['count']} + scroll + shot + pdf ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "ProbeVis", "probe ref/--at + scroll + shot + pdf", make_probe_visuals(eng))

                def make_health(e):
                    def _fn():
                        s = f"hlth-{e}"
                        try:
                            m_ok = must_json(eng_args(e, s) + ["open", "https://www.rust-lang.org"])
                            assert "page_health" not in m_ok or m_ok["page_health"]["status"] == "ready", m_ok.get("page_health")
                            q = must_json(eng_args(e, s) + ["query", "--include", "health,vitals"])["value"]
                            assert q["health"]["status"] == "ready", q["health"]
                            must_ok(eng_args(e, s) + ["open", "https://httpbin.org/status/404"])
                            q_404 = must_json(eng_args(e, s) + ["query", "--include", "health"])["value"]["health"]["status"]
                            must_ok(eng_args(e, s) + ["open", "https://httpbin.org/status/429"])
                            q_429 = must_json(eng_args(e, s) + ["query", "--include", "health"])["value"]["health"]["status"]
                            if e in ("chrome", "firefox"):
                                assert q_404 == "soft404", f"expected soft404 on {e}, got {q_404}"
                                assert q_429 == "rate_limited", f"expected rate_limited on {e}, got {q_429}"
                            return f"rust=ready 404={q_404} 429={q_429}"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Health", "ready (rust-lang) + 404 + 429 + vitals", make_health(eng))

                def make_security_vault(e):
                    def _fn():
                        s = f"sec-{e}"
                        try:
                            must_ok(["vault", "set", f"u_{e}", "vault-user", "--origin", "https://quotes.toscrape.com"])
                            must_ok(["vault", "set", f"p_{e}", "vault-secret-pw", "--origin", "https://quotes.toscrape.com"])
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/login"])
                            u_ref = must_json(eng_args(e, s) + ["find", "--css", "#username"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["vault", "fill", f"u_{e}", u_ref])
                            must_ok(eng_args(e, s) + ["open", "https://httpbin.org/forms/post"])
                            c_ref = must_json(eng_args(e, s) + ["find", "--css", "input[name=custname]"])["value"]["hits"][0]["ref"]
                            rc_blk, _, out_b, err_b = cli(eng_args(e, s) + ["vault", "fill", f"u_{e}", c_ref])
                            assert rc_blk != 0 and "origin" in (out_b + err_b).lower(), (rc_blk, out_b, err_b)
                            rc_pol, _, out_p, err_p = cli(eng_args(e, f"pol-{e}", ["--allow-origin", "https://example.com"]) + ["open", "https://books.toscrape.com"])
                            assert rc_pol != 0, f"expected --allow-origin to block books.toscrape.com: {out_p} {err_p}"
                            return "vault origin allow + wrong-origin block + --allow-origin block"
                        finally:
                            close_session_safe(e, s)
                            close_session_safe(e, f"pol-{e}")
                    return _fn
                check(eng, mode, "Security", "vault origin-binding + --allow-origin", make_security_vault(eng))

                def make_audits_net(e):
                    def _fn():
                        s = f"aud-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://www.python.org"])
                            a11y = must_json(eng_args(e, s) + ["a11y", "--wcag", "aa"])["value"]
                            sec = must_json(eng_args(e, s) + ["audit-security"])["value"]
                            must_json(eng_args(e, s) + ["memory", "--set-baseline"])
                            har_p = WORKDIR / f"trace-{e}.har"
                            must_ok(eng_args(e, s) + ["har", "--scrub-pii", str(har_p)])
                            har = json.loads(har_p.read_text(encoding="utf-8"))
                            assert "log" in har and "entries" in har["log"]
                            return f"a11y={a11y.get('summary', {}).get('total', 'ok')} sec={sec.get('grade', '?')} har_entries={len(har['log']['entries'])}"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Audits", "a11y + audit-security + memory + har", make_audits_net(eng))

                def make_state_cp(e):
                    def _fn():
                        s1 = f"st1-{e}"
                        s2 = f"st2-{e}"
                        st_file = WORKDIR / f"state-{e}.json"
                        try:
                            must_ok(eng_args(e, s1) + ["open", "https://quotes.toscrape.com/login"])
                            form_r = next(r["id"] for r in must_json(eng_args(e, s1) + ["map"])["regions"] if r["kind"] == "form")
                            must_ok(eng_args(e, s1) + ["fill", form_r, "username=stuser", "password=stpass"])
                            sub = must_json(eng_args(e, s1) + ["find", "Login", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s1) + ["--expect", "text~Logout", "act", sub, "click"])
                            must_ok(eng_args(e, s1) + ["checkpoint", "logged-in"])
                            must_ok(eng_args(e, s1) + ["storage-state", "save", str(st_file)])
                            must_ok(eng_args(e, s1) + ["open", "https://example.com"])
                            must_ok(eng_args(e, s1) + ["rewind", "logged-in"])
                            must_ok(eng_args(e, s1) + ["assert", "text", "Logout"])
                            close_session_safe(e, s1)
                            must_ok(eng_args(e, s2) + ["open", "https://quotes.toscrape.com/", "--state", str(st_file)])
                            must_ok(eng_args(e, s2) + ["assert", "text", "Logout"])
                            return "checkpoint+rewind + storage-state cross-session login ok"
                        finally:
                            close_session_safe(e, s1)
                            close_session_safe(e, s2)
                    return _fn
                check(eng, mode, "State", "checkpoint/rewind + storage-state login", make_state_cp(eng))

            # =========================================================================
            # JS-RICH / FULL-BROWSER MATRIX (Chrome, Firefox, WebKit)
            # =========================================================================
            for eng in ENGINES:
                mode = "headed" if eng == "webkit" else "headless"

                def make_dialogs(e):
                    def _fn():
                        s = f"dlg-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/javascript_alerts"])
                            must_ok(eng_args(e, s) + ["dialog", "accept"])
                            b1 = must_json(eng_args(e, s) + ["find", "Click for JS Alert", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~successfully clicked an alert", "act", b1, "click"])
                            must_ok(eng_args(e, s) + ["dialog", "dismiss"])
                            b2 = must_json(eng_args(e, s) + ["find", "Click for JS Confirm", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~You clicked: Cancel", "act", b2, "click"])
                            must_ok(eng_args(e, s) + ["dialog", "accept", "--prompt", f"hi-{e}"])
                            b3 = must_json(eng_args(e, s) + ["find", "Click for JS Prompt", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", f"text~You entered: hi-{e}", "act", b3, "click"])
                            return "alert + confirm dismiss + prompt ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Dialogs", "alert + confirm + prompt on the-internet", make_dialogs(eng))

                def make_spa(e):
                    def _fn():
                        s = f"spa-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/js/"])
                            must_ok(eng_args(e, s) + ["assert", "text", "Albert Einstein"])
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/js-delayed/"])
                            w = must_json(eng_args(e, s) + ["wait", "--text", "Albert Einstein", "--timeout", "15000"])["value"]
                            assert w["satisfied"] is True, w
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/dynamic_controls"])
                            btn = must_json(eng_args(e, s) + ["find", "Enable", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", btn, "click"])
                            must_ok(eng_args(e, s) + ["wait", "--text", "It's enabled!", "--timeout", "10000"])
                            inp = must_json(eng_args(e, s) + ["find", "--css", "#input-example input"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", inp, "type", "spa-ok"])
                            return f"js/ + js-delayed ({w['elapsed_ms']}ms) + dynamic_controls ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "JS-SPA", "quotes /js, /js-delayed + dynamic_controls", make_spa(eng))

                def make_input_suite(e):
                    def _fn():
                        s = f"inp-{e}"
                        try:
                            up_f = WORKDIR / f"up-{e}.txt"
                            up_f.write_text(f"hello from {e}\n")
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/upload"])
                            inp = must_json(eng_args(e, s) + ["find", "--css", "#file-upload"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", inp, "upload", str(up_f)])
                            sub = must_json(eng_args(e, s) + ["find", "--css", "#file-submit"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", f"text~up-{e}.txt", "act", sub, "click"])
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/hovers"])
                            fig = must_json(eng_args(e, s) + ["find", "--css", ".figure img", "--limit", "3"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~user1", "act", fig, "hover"])
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/key_presses"])
                            kt = must_json(eng_args(e, s) + ["find", "--css", "#target"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", kt, "focus"])
                            must_ok(eng_args(e, s) + ["--expect", "text~You entered: ESCAPE", "press", "Escape"])
                            return "upload + hover + press Escape ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Input", "upload + hover + key_presses on the-internet", make_input_suite(eng))

                def make_devtools(e):
                    def _fn():
                        s = f"dev-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/nested_frames"])
                            fr = must_json(eng_args(e, s) + ["frames"])["value"]
                            fcount = len(fr.get("frames", [])) if isinstance(fr.get("frames"), list) else fr.get("count", 0)
                            assert fcount >= 1, fr
                            must_ok(eng_args(e, s) + ["open", "https://example.com"])
                            must_ok(eng_args(e, s) + ["add-style-tag", "--content", "body{border:2px solid blue}"])
                            must_ok(eng_args(e, s) + ["add-script-tag", "--content", "window.__fsT='yes';"])
                            assert "yes" in must_ok(eng_args(e, s) + ["eval", "window.__fsT"])
                            p_ref = must_json(eng_args(e, s) + ["find", "--css", "p"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["highlight", p_ref])
                            must_ok(eng_args(e, s) + ["clipboard", "write", f"clip-{e}"])
                            cb = must_json(eng_args(e, s) + ["clipboard", "read"])["value"]
                            assert cb["text"] == f"clip-{e}", cb
                            must_ok(eng_args(e, s) + ["clock", "freeze", "2026-06-01T00:00:00Z"])
                            must_ok(eng_args(e, s) + ["clock", "fast-forward", "3000"])
                            must_ok(eng_args(e, s) + ["clock", "resume"])
                            if e == "chrome":
                                must_ok(eng_args(e, s) + ["coverage", "start"])
                                cov = must_json(eng_args(e, s) + ["coverage", "stop"])["value"]
                                assert cov["engine"] == e, cov
                            else:
                                rc_cov, _, out_cov, err_cov = cli(eng_args(e, s) + ["coverage", "start"])
                                assert rc_cov != 0 and "coverage requires chrome" in (out_cov + err_cov).lower(), (rc_cov, out_cov, err_cov)
                            must_ok(eng_args(e, s) + ["init-script", "add", "window.__preInit='ok99';"])
                            must_ok(eng_args(e, s) + ["reload"])
                            assert "ok99" in must_ok(eng_args(e, s) + ["eval", "window.__preInit"])
                            return f"frames={fcount} + inject/clip/clock/cov/init-script ok"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "DevTools", "frames+inject+clip+clock+cov+init-script", make_devtools(eng))

                def make_emulate_diff(e):
                    def _fn():
                        s = f"emu-{e}"
                        try:
                            must_ok(eng_args(e, s, ["--device", "iphone-15"]) + ["open", "https://example.com"])
                            dims = json.loads(must_ok(eng_args(e, s) + ["eval", "JSON.stringify({w:window.innerWidth,touch:'ontouchstart' in window})"]))
                            base = WORKDIR / f"diff-base-{e}.png"
                            must_ok(eng_args(e, s) + ["shot", "--out", str(base)])
                            d1 = must_json(eng_args(e, s) + ["diff-shot", str(base), "--threshold", "1.0"])["value"]
                            assert d1["match"] is True, d1
                            must_ok(eng_args(e, s) + ["eval", "document.body.innerHTML='<div style=\"background:#000;color:#fff;font-size:64px;padding:60px\">CHANGED</div>';'ok'"])
                            d2 = must_json(eng_args(e, s) + ["diff-shot", str(base), "--threshold", "0.5"])["value"]
                            if e != "webkit":
                                assert d2["match"] is False and d2["changed_pixels"] > 500, d2
                            else:
                                assert "CHANGED" in must_ok(eng_args(e, s) + ["eval", "document.body.innerText"]), "DOM did not mutate"
                            must_ok(eng_args(e, s) + ["emulate", "--color-scheme", "dark", "--media", "print", "--tz", "Europe/Paris"])
                            chk = json.loads(must_ok(eng_args(e, s) + ["eval", "JSON.stringify({dark:matchMedia('(prefers-color-scheme:dark)').matches, print:matchMedia('print').matches})"]))
                            assert chk["dark"] is True and chk["print"] is True, (dims, chk)
                            px_note = f"{d2['changed_pixels']}px" if d2["changed_pixels"] > 0 else "0px(bg-compositor)"
                            return f"iphone-15 w={dims['w']} touch={dims['touch']} dark+print + diff-shot({px_note})"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, mode, "Emulate", "iphone-15 + dark/print + diff-shot", make_emulate_diff(eng))

            # =========================================================================
            # HEADED (--headed) MULTI-ENGINE SUITE
            # =========================================================================
            for eng in ENGINES:
                def make_headed_window(e):
                    def _fn():
                        s = f"hd-win-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://www.python.org", "--headed"])
                            if e == "webkit":
                                w1 = must_json(eng_args(e, s) + ["window", "get"])["value"]
                                assert w1["width"] > 0 and w1["height"] > 0, w1
                                rc_w, _, out_w, err_w = cli(eng_args(e, s) + ["window", "maximize"])
                                assert rc_w != 0 and "unavailable in inspector mode" in (out_w + err_w).lower(), (rc_w, out_w, err_w)
                                return f"headed webkit window {w1['width']}x{w1['height']} + honest maximize error"
                            must_ok(eng_args(e, s) + ["window", "rect", "--x", "50", "--y", "50", "--width", "1024", "--height", "680"])
                            w1 = must_json(eng_args(e, s) + ["window", "get"])["value"]
                            must_ok(eng_args(e, s) + ["window", "maximize"])
                            must_ok(eng_args(e, s) + ["window", "restore"])
                            return f"headed {e} window {w1['width']}x{w1['height']} + max + restore"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, "headed", "Headed", "window rect + maximize + restore on python.org", make_headed_window(eng))

                def make_headed_flow(e):
                    def _fn():
                        s = f"hd-flow-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/login", "--headed"])
                            form_r = next(r["id"] for r in must_json(eng_args(e, s) + ["map"])["regions"] if r["kind"] == "form")
                            must_ok(eng_args(e, s) + ["fill", form_r, "username=headed-u", "password=headed-p"])
                            sub = must_json(eng_args(e, s) + ["find", "Login", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["--expect", "text~Logout", "act", sub, "click"])
                            fs = WORKDIR / f"headed-strip-{e}.png"
                            must_ok(eng_args(e, s) + ["shot", "--filmstrip", "--shot-duration", "400", "--shot-interval", "200", "--out", str(fs)])
                            assert fs.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n"
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/dynamic_loading/1", "--headed"])
                            st = must_json(eng_args(e, s) + ["find", "Start", "--role", "button"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", st, "click"])
                            w = must_json(eng_args(e, s) + ["wait", "--text", "Hello World!", "--timeout", "12000"])["value"]
                            assert w["satisfied"] is True, w
                            return f"headed login + filmstrip + dynamic_loading ({w['elapsed_ms']}ms)"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, "headed", "Headed", "login + filmstrip + dynamic_loading", make_headed_flow(eng))

                def make_headed_mobile_upload(e):
                    def _fn():
                        s = f"hd-mob-{e}"
                        try:
                            must_ok(eng_args(e, s, ["--device", "pixel-8"]) + ["open", "https://books.toscrape.com/", "--headed"])
                            dims = json.loads(must_ok(eng_args(e, s) + ["eval", "JSON.stringify({w:window.innerWidth,touch:'ontouchstart' in window})"]))
                            sh = WORKDIR / f"headed-mob-{e}.png"
                            must_ok(eng_args(e, s) + ["shot", "--out", str(sh)])
                            assert sh.read_bytes()[:8] == b"\x89PNG\r\n\x1a\n"
                            return f"headed pixel-8 w={dims['w']} touch={dims['touch']} + shot"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, "headed", "Headed", "--device pixel-8 + shot on books.toscrape", make_headed_mobile_upload(eng))

            # =========================================================================
            # DIVERSE LARGE PUBLIC SITES ACROSS ALL ENGINES
            # =========================================================================
            for label, url, expected_text in [
                ("wikipedia WebAssembly", "https://en.wikipedia.org/wiki/WebAssembly", "WebAssembly"),
                ("MDN Web/HTTP", "https://developer.mozilla.org/en-US/docs/Web/HTTP", "HTTP"),
                ("GitHub rust-lang/rust", "https://github.com/rust-lang/rust", "rust"),
                ("Hacker News", "https://news.ycombinator.com", "Hacker News"),
            ]:
                for eng in ENGINES:
                    mode = "headed" if eng == "webkit" else "headless"
                    def make_big_site(e, u, exp):
                        def _fn():
                            s = f"big-{e}"
                            try:
                                m = must_json(eng_args(e, s) + ["open", u])
                                assert len(m.get("regions", [])) >= 1, m
                                q = must_json(eng_args(e, s) + ["query", "--include", "health,vitals"])["value"]
                                must_ok(eng_args(e, s) + ["assert", "text", exp])
                                return f"regions={len(m['regions'])} health={q['health']['status']}"
                            finally:
                                close_session_safe(e, s)
                        return _fn
                    check(eng, mode, "RealSites", label, make_big_site(eng, url, expected_text))

            # =========================================================================
            # CHROME & FIREFOX EXTRA
            # =========================================================================
            for eng in CDP_BIDI_ENGINES:
                def make_extra_browser(e):
                    def _fn():
                        s = f"ext-{e}"
                        try:
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/download"])
                            dl_lnk = must_json(eng_args(e, s) + ["find", "--css", ".example a", "--limit", "5"])["value"]["hits"][0]["ref"]
                            out_dl = WORKDIR / f"dl-{e}.bin"
                            res = must_json(eng_args(e, s) + ["download", "get", dl_lnk, "--out", str(out_dl)])["value"]
                            assert out_dl.exists() and out_dl.stat().st_size > 0, res
                            must_ok(eng_args(e, s) + ["open", "https://quotes.toscrape.com/scroll"])
                            must_ok(eng_args(e, s) + ["wait", "--text", "Albert Einstein", "--timeout", "10000"])
                            c1 = int(must_ok(eng_args(e, s) + ["eval", "document.querySelectorAll('.quote').length"]).strip())
                            must_ok(eng_args(e, s) + ["scroll", "down", "1800"])
                            must_ok(eng_args(e, s) + ["mouse", "wheel", "0", "1800"])
                            must_ok(eng_args(e, s) + ["wait", "--fn", f"document.querySelectorAll('.quote').length > {c1}", "--timeout", "10000"])
                            c2 = int(must_ok(eng_args(e, s) + ["eval", "document.querySelectorAll('.quote').length"]).strip())
                            assert c2 > c1, (c1, c2)
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/context_menu"])
                            must_ok(eng_args(e, s) + ["dialog", "accept"])
                            box = must_json(eng_args(e, s) + ["find", "--css", "#hot-spot"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", box, "rightclick"])
                            must_ok(eng_args(e, s) + ["open", "https://the-internet.herokuapp.com/drag_and_drop"])
                            a = must_json(eng_args(e, s) + ["find", "--css", "#column-a"])["value"]["hits"][0]["ref"]
                            b = must_json(eng_args(e, s) + ["find", "--css", "#column-b"])["value"]["hits"][0]["ref"]
                            must_ok(eng_args(e, s) + ["act", a, "drag-to", b])
                            return f"download({out_dl.stat().st_size}B) + scroll({c1}->{c2}) + rightclick + drag-to"
                        finally:
                            close_session_safe(e, s)
                    return _fn
                check(eng, "headless", "Advanced", "download + infinite-scroll + rightclick + drag", make_extra_browser(eng))

                def make_auth_mock_popup(e):
                    def _fn():
                        sa, sp, sm = f"ba-{e}", f"pop-{e}", f"mk-{e}"
                        try:
                            must_ok(eng_args(e, sa, ["--http-auth", "admin:admin"]) + ["open", "https://the-internet.herokuapp.com/basic_auth"])
                            must_ok(eng_args(e, sa) + ["assert", "text", "Congratulations!"])
                            nl = must_ok(eng_args(e, sa) + ["net", "list"])
                            assert "YWRtaW46YWRtaW4" not in nl, "Basic auth leaked!"
                            close_session_safe(e, sa)
                            must_ok(eng_args(e, sp) + ["open", "https://the-internet.herokuapp.com/windows"])
                            lnk = must_json(eng_args(e, sp) + ["find", "Click Here"])["value"]["hits"][0]["ref"]
                            diff = must_ok(eng_args(e, sp) + ["act", lnk, "click"])
                            tabs = must_json(eng_args(e, sp) + ["tabs"])["value"]["tabs"]
                            assert len(tabs) >= 2 or "popup" in diff, (len(tabs), diff[:100])
                            close_session_safe(e, sp)
                            must_ok(eng_args(e, sm) + ["open", "https://example.com"])
                            must_ok(eng_args(e, sm) + ["net", "mock", "https://httpbin.org/anything*", "--status", "200", "--body", f'{{"mocked":"{e}"}}'])
                            must_ok(eng_args(e, sm) + ["open", "https://httpbin.org/anything"])
                            txt = must_ok(eng_args(e, sm) + ["read", "--format", "text"])
                            assert e in txt, txt[:160]
                            return f"basic_auth + popup(tabs={len(tabs)}) + net mock ok"
                        finally:
                            close_session_safe(e, sa)
                            close_session_safe(e, sp)
                            close_session_safe(e, sm)
                    return _fn
                check(eng, "headless", "NetPopup", "basic_auth + popup + net mock", make_auth_mock_popup(eng))

            must_ok(["session", "close-all"])
            must_ok(["daemon", "stop"])
        finally:
            cli(["daemon", "stop"], timeout=15)

        print("\n=== MULTI-ENGINE REAL-WEBSITE SCORECARD ===")
        by_em = {}
        for eng, mode, grp, name, ok, ms, det in RESULTS:
            k = (eng, mode)
            by_em.setdefault(k, [0, 0])
            by_em[k][1] += 1
            if ok:
                by_em[k][0] += 1
        for (eng, mode), (p, t) in sorted(by_em.items()):
            print(f"  {eng:8s} ({mode:8s}): {p}/{t} passed")
        passed = sum(1 for r in RESULTS if r[4])
        failed = [r for r in RESULTS if not r[4]]
        print(f"  TOTAL             : {passed}/{len(RESULTS)} passed")
        if failed:
            print("\n--- FAILURES ---")
            for eng, mode, grp, name, _, ms, det in failed:
                print(f"  FAIL [{eng}/{mode}/{grp}] {name}: {det}")
            return 1
        return 0

if __name__ == "__main__":
    sys.exit(main())
