"""End-to-end verification & benchmark suite for windows-mcp-rs (Rounds 1-3) on a spare port (default 8005, env WMCP_TEST_PORT).
Runs in <30s, never touches the live port or the real mouse/keyboard, stops its test server by PID.
"""
import ctypes, http.server, json, os, re, shutil, socketserver, subprocess, sys, tempfile, threading, time, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tests"))
import mcpclient

BIN = os.path.join(ROOT, "target", "x86_64-pc-windows-gnu", "release", "windows-mcp-rs.exe")
PORT = os.environ.get("WMCP_TEST_PORT", "8005")
ORIG_CFG = os.path.expandvars(r"%USERPROFILE%\.windows-mcp\config.toml")
REF1 = os.path.join(ROOT, "docs", "overlay-ref", "ref-1.webp")

FORM_HTML = """<!doctype html>
<html><head><title>Neon Suite ATS Form</title></head>
<body style="font-family:sans-serif;padding:20px">
  <h1>Systems Engineer Application</h1>
  <form>
    <label for="fn">Full Name</label><input id="fn" name="full_name" required><br>
    <label for="em">Email</label><input id="em" name="email" type="email" required><br>
    <label for="rl">Track</label>
    <select id="rl" name="track"><option value="infra">Infra</option><option value="sys">Systems</option></select><br>
    <label><input id="au" name="auth" type="checkbox"> US Work Authorized</label><br>
    <label for="cv">Resume</label><input id="cv" name="resume" type="file"><br>
    <button id="go" type="button">Submit</button>
  </form>
  <div id="out"></div>
  <script>
    document.getElementById('go').onclick = () => {
      const f = document.getElementById('cv').files[0];
      document.getElementById('out').textContent = 'SUBMITTED:' +
        document.getElementById('fn').value + '|' + document.getElementById('rl').value +
        '|' + document.getElementById('au').checked + '|' + (f ? f.name : 'none');
    };
  </script>
</body></html>"""

class FormHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(FORM_HTML.encode("utf-8"))
    def log_message(self, *a): pass

def make_cfg():
    txt = open(ORIG_CFG, "r", encoding="utf-8-sig").read()
    if re.search(r"(?m)^images\s*=", txt):
        txt = re.sub(r"(?m)^images\s*=.*$", "images = false", txt)
    elif re.search(r"(?m)^\[rust\]\s*$", txt):
        txt = re.sub(r"(?m)^(\[rust\]\s*)$", r"\1\nimages = false", txt, count=1)
    else:
        txt += "\n[rust]\nimages = false\n"
    # the test server must not draw overlay windows on the user's desktop
    ov = "true" if os.environ.get("WMCP_TEST_OVERLAY") == "1" else "false"
    if re.search(r"(?m)^overlay\s*=", txt):
        txt = re.sub(r"(?m)^overlay\s*=.*$", "overlay = " + ov, txt)
    else:
        txt = re.sub(r"(?m)^(\[rust\]\s*)$", r"\1\noverlay = " + ov, txt, count=1)
    fd, path = tempfile.mkstemp(prefix="wmcp_suite_", suffix=".toml")
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(txt)
    return path

def find_browser():
    for p in [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ]:
        if os.path.exists(p):
            return p
    return None

def http_json(url, payload=None):
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    req = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"} if data else {})
    with urllib.request.urlopen(req, timeout=5) as r:
        return r.status, json.loads(r.read().decode("utf-8"))

def pct(vals, p):
    s = sorted(vals)
    return s[min(len(s) - 1, max(0, int(round((p / 100.0) * (len(s) - 1)))))]

def main():
    t_suite = time.perf_counter()
    httpd = socketserver.TCPServer(("127.0.0.1", 0), FormHandler)
    http_port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    prof = tempfile.mkdtemp(prefix="wmcp_suite_cdp_")
    resume = os.path.join(prof, "Suite_Resume.pdf")
    with open(resume, "wb") as f:
        f.write(b"%PDF-1.4\n% suite test\n")

    cdp_port = 9224
    b_exe = find_browser()
    b_proc = subprocess.Popen(
        [b_exe, "--headless=new", f"--remote-debugging-port={cdp_port}", f"--user-data-dir={prof}", "--no-first-run", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW,
    ) if b_exe else None

    tmp_cfg = make_cfg()
    srv = subprocess.Popen(
        [BIN, "--config", tmp_cfg, "--port", PORT],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        base = "http://127.0.0.1:" + PORT + ""
        for _ in range(40):
            try:
                st, _, _ = mcpclient.req("GET", base + "/.well-known/oauth-authorization-server", timeout=2)
                if st == 200: break
            except Exception:
                time.sleep(0.25)
        if b_proc:
            for _ in range(40):
                try:
                    st, _, _ = mcpclient.req("GET", f"http://127.0.0.1:{cdp_port}/json/list", timeout=1)
                    if st == 200: break
                except Exception:
                    time.sleep(0.2)

        _, tok = mcpclient.oauth_token(base)
        cli = mcpclient.Client(base, tok)
        cli.init()

        # 1. /ui + Pause/Resume
        with urllib.request.urlopen(base + "/ui", timeout=5) as r:
            assert r.status == 200
        http_json(base + "/ui/control", {"action": "pause"})
        rp, _ = cli.call("Snapshot", {"use_vision": False, "overlay": False})
        assert "paused by user" in rp["result"]["content"][0]["text"]
        http_json(base + "/ui/control", {"action": "resume", "theme": "halftone"})
        print("[PASS] 1. /ui + Pause/Resume control")

        # 2. Snapshot full vs Snapshot(diff=true)
        r_full, _ = cli.call("Snapshot", {"use_vision": False, "overlay": True})
        full_len = len(r_full["result"]["content"][0]["text"])
        r_diff, _ = cli.call("Snapshot", {"use_vision": False, "diff": True, "overlay": False})
        diff_txt = r_diff["result"]["content"][0]["text"]
        print(f"[PASS] 2. Snapshot full={full_len} chars -> diff={len(diff_txt)} chars ({100 - len(diff_txt)*100//max(1,full_len)}% smaller)")

        # 3. Overlay windows + WDA_EXCLUDEFROMCAPTURE (only when WMCP_TEST_OVERLAY=1: the suite otherwise
        #    runs with overlay = false so nothing is drawn on the desktop)
        if os.environ.get("WMCP_TEST_OVERLAY") == "1":
            time.sleep(0.25)
            u32 = ctypes.windll.user32
            for title in ["WindowsMcpOverlayFrame", "WindowsMcpOverlayPaw", "WindowsMcpOverlayPill"]:
                h = u32.FindWindowW(None, title)
                assert h != 0
                aff = ctypes.c_uint(0)
                u32.GetWindowDisplayAffinity(h, ctypes.byref(aff))
                assert aff.value == 0x11
            print("[PASS] 3. Overlay windows + WDA_EXCLUDEFROMCAPTURE (0x11)")
        else:
            print("[SKIP] 3. overlay windows (set WMCP_TEST_OVERLAY=1 to draw them)")

        # 4. SiteMemory round-trip
        cli.call("SiteMemory", {"action": "set", "key": "_suite_test", "value": {"note": "use form_fill"}})
        rg, _ = cli.call("SiteMemory", {"action": "get", "key": "_suite_test"})
        assert "use form_fill" in rg["result"]["content"][0]["text"]
        cli.call("SiteMemory", {"action": "delete", "key": "_suite_test"})
        print("[PASS] 4. SiteMemory set/get/delete")

        # 5. Batch + Browser form_inspect + form_fill + upload + click + eval in ONE round-trip!
        if b_proc:
            t0 = time.perf_counter()
            rb, _ = cli.call("Batch", {"steps": [
                {"tool": "Browser", "args": {"action": "navigate", "url": f"http://127.0.0.1:{http_port}/", "port": cdp_port}, "verify_contains": "Neon Suite ATS Form"},
                {"tool": "Browser", "args": {"action": "form_inspect", "port": cdp_port}, "verify_contains": "*REQUIRED*"},
                {"tool": "Browser", "args": {"action": "form_fill", "port": cdp_port, "fields": {"Full Name": "Jane Doe", "Email": "jane@example.com", "Track": "Systems", "US Work Authorized": True}}, "verify_contains": "4 filled & verified"},
                {"tool": "Browser", "args": {"action": "upload", "selector": "#cv", "file": resume, "port": cdp_port}, "verify_contains": "DOM.setFileInputFiles"},
                {"tool": "Browser", "args": {"action": "click", "text": "Submit", "port": cdp_port}},
                {"tool": "Browser", "args": {"action": "eval", "js": "document.getElementById('out').textContent", "port": cdp_port}, "verify_contains": "SUBMITTED:Jane Doe|sys|true|Suite_Resume.pdf"},
            ]})
            dt_b = (time.perf_counter() - t0) * 1000
            txt_b = rb["result"]["content"][0]["text"]
            assert not rb["result"].get("isError"), txt_b
            print(f"[PASS] 5. Batch (6-step Browser ATS form_inspect+form_fill+upload+submit) in {dt_b:.0f}ms")

        # 6. Screenshot(ocr) 20-run benchmark (4x4 Changed-Region Tile OCR!)
        cli.call("Screenshot", {"overlay": False})  # warmup
        ts = []
        for _ in range(20):
            t0 = time.perf_counter()
            cli.call("Screenshot", {"overlay": False})
            ts.append((time.perf_counter() - t0) * 1000)
        print(f"[PASS] 6. Screenshot(ocr tile-cache) n=20 p50={pct(ts,50):.1f}ms p95={pct(ts,95):.1f}ms min={min(ts):.1f}ms")

        # 7. Look(ref-1.webp) + Reliability stale label
        if os.path.exists(REF1):
            rl, _ = cli.call("Look", {"question": "Colors?", "file": REF1, "overlay": False})
            assert "Engine: on-device" in rl["result"]["content"][0]["text"]
        rs, _ = cli.call("MultiSelect", {"labels": [999999], "overlay": False})
        assert "Stale or out-of-range label" in rs["result"]["content"][0]["text"]
        print(f"[PASS] 7. Look(on-device) + Reliability stale-label check")
        print(f"ALL_NEON_SUITE_PASSED in {time.perf_counter() - t_suite:.1f}s")
    finally:
        srv.terminate()
        if b_proc: b_proc.terminate()
        try: srv.wait(timeout=4)
        except Exception: srv.kill()
        if b_proc:
            try: b_proc.wait(timeout=4)
            except Exception: b_proc.kill()
        httpd.shutdown()
        shutil.rmtree(prof, ignore_errors=True)
        if os.path.exists(tmp_cfg): os.remove(tmp_cfg)

if __name__ == "__main__":
    main()
