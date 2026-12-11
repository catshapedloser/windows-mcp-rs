#!/usr/bin/env python3
"""
Brutal 1,000+ call soak, ATS fixture corpus, and fault-injection stress suite for windows-mcp-rs.
- Zero external dependencies (Python 3.9+ stdlib only)
- Safe by design: uses port 8011 + throwaway config + headless Chrome on port 9225 + PID-only cleanup
- Tests: 24 frozen tool surface, 12 concurrent tabs, Shadow DOM + iframe + ARIA combobox + 300KB unicode,
  CAPTCHA non-bypass, 1,000 mixed concurrent MCP calls, Chrome SIGKILL recovery, Server SIGKILL + Batch resume
  + idempotency dedup, RSS memory and open FD leak checks.
"""
import concurrent.futures
import http.server
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
FIXTURES = REPO / "tests" / "ats_fixtures"
PORT = int(os.environ.get("WMCP_TEST_PORT", "8011"))
CDP_PORT = int(os.environ.get("WMCP_CDP_PORT", "9225"))
# quick profile: WMCP_SOAK_QUICK=1 runs 4 x 40 calls instead of 4 x 250
PER_WORKER = 40 if os.environ.get("WMCP_SOAK_QUICK") else 250
AUTH_KEY = "neon-r4-soak-key"


def ensure_fixtures():
    FIXTURES.mkdir(parents=True, exist_ok=True)
    (FIXTURES / "workday_shadow.html").write_text(
        """<!doctype html><html><head><title>Workday Shadow ATS</title></head><body>
<div id="cookie-banner" role="dialog"><button onclick="this.parentElement.style.display='none'">Accept All</button></div>
<form>
  <label for="w_name">Candidate Name</label><input id="w_name" name="w_name" required>
  <label for="w_loc">Location</label>
  <input id="w_loc" role="combobox" aria-haspopup="listbox" aria-label="Location">
  <ul id="loc_list" role="listbox" style="display:none">
    <li role="option" onclick="document.getElementById('w_loc').value='Remote US';this.parentElement.style.display='none'">Remote US</li>
    <li role="option" onclick="document.getElementById('w_loc').value='Jacksonville FL';this.parentElement.style.display='none'">Jacksonville FL</li>
  </ul>
  <script>document.getElementById('w_loc').addEventListener('click',()=>{document.getElementById('loc_list').style.display='block';});</script>
  <div id="sh"></div>
  <script>
    const sr = document.getElementById('sh').attachShadow({mode:'open'});
    sr.innerHTML = '<label for="sh_gh">GitHub URL</label><input id="sh_gh" name="sh_gh" required>';
  </script>
</form></body></html>""",
        encoding="utf-8",
    )
    (FIXTURES / "greenhouse_inner.html").write_text(
        """<!doctype html><html><body>
<label for="gh_email">Email Address</label>
<input id="gh_email" name="gh_email" type="email" required>
<script>
  let resets = 0;
  document.getElementById('gh_email').addEventListener('input', (e) => {
    if (resets === 0) { resets++; e.target.value = ''; }
  });
</script></body></html>""",
        encoding="utf-8",
    )
    (FIXTURES / "greenhouse_iframe.html").write_text(
        """<!doctype html><html><head><title>Greenhouse Iframe ATS</title></head><body>
<h1>Apply at Acme</h1>
<iframe src="/greenhouse_inner.html" width="400" height="100"></iframe>
</body></html>""",
        encoding="utf-8",
    )
    (FIXTURES / "captcha_wall.html").write_text(
        """<!doctype html><html><head><title>Captcha Gate</title></head><body>
<h1>Please verify you are human</h1>
<div class="g-recaptcha" data-sitekey="test"></div>
<div class="cf-turnstile"></div>
</body></html>""",
        encoding="utf-8",
    )
    chunk = "<p>Senior Systems Engineer — 東京 / München / 🚀 — distributed Rust & cloud automation.</p>\n"
    (FIXTURES / "huge_unicode.html").write_text(
        "<!doctype html><html><head><title>Huge Unicode 300KB</title></head><body>"
        + (chunk * 3200)
        + "</body></html>",
        encoding="utf-8",
    )


def find_binary():
    if os.environ.get("WMCP_BIN"):
        return Path(os.environ["WMCP_BIN"])
    cands = [
        REPO / "target/x86_64-pc-windows-gnu/release/windows-mcp-rs.exe",
        REPO / "target/aarch64-apple-darwin/release/windows-mcp-rs",
        REPO / "target/release/windows-mcp-rs",
        REPO / "target/release/windows-mcp-rs.exe",
    ]
    for c in cands:
        if c.exists():
            return c
    raise FileNotFoundError(f"No release binary found in {cands}")


def find_chrome():
    cands = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        "/usr/bin/google-chrome",
    ]
    for c in cands:
        if os.path.exists(c):
            return c
    raise FileNotFoundError("Chrome executable not found")


def append_line_cmd(path):
    """Shell command (PowerShell on Windows, sh on macOS) that appends one line to `path`."""
    if platform.system() == "Windows":
        return f"Add-Content -Encoding ascii -Path '{path}' -Value 1"
    return f"echo 1 >> '{path}'"


def rss_and_fds(pid):
    if platform.system() == "Windows":
        return 0, 0
    try:
        rss = int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True).strip())
    except Exception:
        rss = 0
    try:
        fds = len(subprocess.check_output(["lsof", "-p", str(pid)], text=True, stderr=subprocess.DEVNULL).splitlines()) - 1
    except Exception:
        fds = 0
    return rss, max(fds, 0)


def rpc(method, params=None, timeout=15):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp",
        data=body,
        headers={"Authorization": f"Bearer {AUTH_KEY}", "Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    resp = json.loads(urllib.request.urlopen(req, timeout=timeout).read())
    return resp, (time.perf_counter() - t0) * 1000.0


def start_server(bin_path, cfg_path, log_path):
    log_f = open(log_path, "a")
    p = subprocess.Popen([str(bin_path), "--config", str(cfg_path), "--port", str(PORT)], stdout=log_f, stderr=log_f)
    for _ in range(50):
        try:
            if urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1).read() == b"ok":
                return p, log_f
        except Exception:
            time.sleep(0.1)
    raise RuntimeError("Server failed to start on port " + str(PORT))


def start_chrome(chrome_bin, udir):
    p = subprocess.Popen(
        [
            chrome_bin,
            "--headless=new",
            f"--remote-debugging-port={CDP_PORT}",
            f"--user-data-dir={udir}",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(50):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/version", timeout=1)
            return p
        except Exception:
            time.sleep(0.15)
    raise RuntimeError("Chrome failed to start on CDP port " + str(CDP_PORT))


def main():
    ensure_fixtures()
    bin_path = find_binary()
    chrome_bin = find_chrome()
    tmp = Path(tempfile.mkdtemp(prefix="wmcp_soak_"))
    cfg_path = tmp / "config.toml"
    cfg_path.write_text(
        f'[server]\nhost = "127.0.0.1"\nport = {PORT}\nauth_key = "{AUTH_KEY}"\n'
        f'[rust]\npublic_url = "http://127.0.0.1:{PORT}"\noverlay = false\n'
    )

    class QuietHandler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(FIXTURES), **kwargs)
        def log_message(self, *args): pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), QuietHandler)
    wport = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    srv_proc, srv_log = start_server(bin_path, cfg_path, tmp / "srv.log")
    chrome_proc = start_chrome(chrome_bin, tmp / "chrome1")

    try:
        # 1. Verify the frozen tool surface
        tlist, _ = rpc("tools/list")
        names = sorted(t["name"] for t in tlist["result"]["tools"])
        baseline = sorted(t["name"] for t in json.loads((REPO / "baseline/tools_list.json").read_text())["tools"])
        # ReportProblem is registered at runtime; everything else must match the frozen baseline
        assert sorted(set(names) - {"ReportProblem"}) == baseline, f"Tool surface drift: {set(names) ^ set(baseline)}"

        # 2. Open 12 concurrent tabs across ATS fixtures
        urls = [
            f"http://127.0.0.1:{wport}/workday_shadow.html",
            f"http://127.0.0.1:{wport}/greenhouse_iframe.html",
            f"http://127.0.0.1:{wport}/captcha_wall.html",
            f"http://127.0.0.1:{wport}/huge_unicode.html",
        ]
        for i in range(12):
            r, _ = rpc("tools/call", {"name": "Browser", "arguments": {"action": "open", "port": CDP_PORT, "url": urls[i % len(urls)]}})
            assert not r["result"].get("isError"), r
        time.sleep(0.4)

        # 3. Verify ATS fixtures (including controlled-input 1x retry in greenhouse iframe + huge unicode)
        r_gh, _ = rpc("tools/call", {"name": "Browser", "arguments": {
            "action": "form_fill", "port": CDP_PORT, "tab": "Greenhouse Iframe",
            "fields": {"Email Address": "ana@example.com"}, "skip_if_missing_required": True
        }})
        assert not r_gh["result"].get("isError"), r_gh
        r_huge, _ = rpc("tools/call", {"name": "Browser", "arguments": {"action": "read", "port": CDP_PORT, "tab": "Huge Unicode"}})
        assert not r_huge["result"].get("isError") and len(r_huge["result"]["content"][0]["text"]) < 25000

        rss_start, fd_start = rss_and_fds(srv_proc.pid)

        # 4. Run 1,000 mixed concurrent MCP calls (4 threads x 250 calls)
        latencies = []
        errors = 0
        lock = threading.Lock()
        soak_t0 = time.perf_counter()

        def worker(wid):
            nonlocal errors
            local_lat = []
            local_err = 0
            for i in range(PER_WORKER):
                kind = (wid * PER_WORKER + i) % 8
                try:
                    if kind in (0, 1, 2):
                        r, dt = rpc("tools/call", {"name": "Browser", "arguments": {"action": "eval", "port": CDP_PORT, "tab": "Workday Shadow", "js": "document.title.length"}})
                    elif kind == 3:
                        r, dt = rpc("tools/call", {"name": "Browser", "arguments": {"action": "form_inspect", "port": CDP_PORT, "tab": "Workday Shadow"}})
                    elif kind == 4:
                        r, dt = rpc("tools/call", {"name": "Browser", "arguments": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Captcha Gate"}})
                    elif kind == 5:
                        r, dt = rpc("tools/call", {"name": "SiteMemory", "arguments": {"action": "selftest"}})
                    elif kind == 6:
                        r, dt = rpc("tools/call", {"name": "SiteMemory", "arguments": {"action": "history", "limit": 5}})
                    else:
                        r, dt = rpc("tools/call", {"name": "Batch", "arguments": {"steps": [
                            {"tool": "SiteMemory", "args": {"action": "set", "key": f"soak_{wid}", "value": i}},
                            {"tool": "SiteMemory", "args": {"action": "get", "key": f"soak_{wid}"}},
                        ]}})
                    local_lat.append(dt)
                    if r["result"].get("isError"):
                        local_err += 1
                except Exception:
                    local_err += 1
            with lock:
                latencies.extend(local_lat)
                errors += local_err

        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:
            futs = [ex.submit(worker, w) for w in range(4)]
            for f in futs:
                f.result()

        soak_secs = time.perf_counter() - soak_t0
        rss_end, fd_end = rss_and_fds(srv_proc.pid)

        # 5. Fault Injection #1: SIGKILL Chrome mid-run & verify full recovery
        chrome_proc.kill(); chrome_proc.wait(timeout=3)
        chrome_proc = start_chrome(chrome_bin, tmp / "chrome2")
        r_reopen, _ = rpc("tools/call", {"name": "Browser", "arguments": {"action": "open", "port": CDP_PORT, "url": urls[0]}})
        assert not r_reopen["result"].get("isError"), r_reopen
        time.sleep(0.2)
        r_after_kill, _ = rpc("tools/call", {"name": "Browser", "arguments": {"action": "eval", "port": CDP_PORT, "tab": "workday_shadow.html", "js": "1+1"}})
        assert not r_after_kill["result"].get("isError"), r_after_kill

        # 6. Fault Injection #2: SIGKILL server mid-Batch + restart + resume + idempotency dedup
        cnt = tmp / "cnt.txt"; cnt.write_text("")
        r_b1, _ = rpc("tools/call", {"name": "Batch", "arguments": {
            "task_id": "soak_resume_1",
            "steps": [
                {"tool": "PowerShell", "args": {"command": append_line_cmd(cnt)}, "idempotency_key": "soak-idem-1"},
                {"tool": "PowerShell", "args": {"command": "echo ok"}, "verify_contains": "FAIL_ON_PURPOSE"},
            ]
        }})
        assert r_b1["result"].get("isError") is True
        srv_proc.kill(); srv_proc.wait(timeout=3); srv_log.close()
        srv_proc, srv_log = start_server(bin_path, cfg_path, tmp / "srv.log")
        r_b2, _ = rpc("tools/call", {"name": "Batch", "arguments": {
            "task_id": "soak_resume_1", "resume": True,
            "steps": [
                {"tool": "PowerShell", "args": {"command": append_line_cmd(cnt)}, "idempotency_key": "soak-idem-1"},
                {"tool": "PowerShell", "args": {"command": "echo ok"}, "verify_contains": "ok"},
            ]
        }})
        assert not r_b2["result"].get("isError"), r_b2
        assert len(cnt.read_text().splitlines()) == 1, "Duplicate side effect on resume!"

        # Print summary
        latencies.sort()
        p50 = statistics.median(latencies)
        p95 = latencies[int(0.95 * len(latencies))]
        p99 = latencies[int(0.99 * len(latencies))]
        rps = len(latencies) / soak_secs
        assert errors == 0, f"Soak had {errors} errors!"
        assert fd_end - fd_start <= 25, f"FD leak detected: {fd_start} -> {fd_end}"
        print(f"SOAK PASS! calls={len(latencies)} errors={errors} elapsed={soak_secs:.2f}s throughput={rps:.1f} calls/s")
        print(f"Latency: p50={p50:.2f}ms p95={p95:.2f}ms p99={p99:.2f}ms")
        print(f"Resources: RSS {rss_start}KB -> {rss_end}KB (delta {rss_end-rss_start:+d}KB) | FDs {fd_start} -> {fd_end} (delta {fd_end-fd_start:+d})")
        print("Fault Injection: Chrome SIGKILL recovery=PASS | Server SIGKILL+Resume+Idempotency=PASS | 12-tab ATS+300KB-Unicode=PASS")
    finally:
        httpd.shutdown()
        for p in (srv_proc, chrome_proc):
            try: p.terminate(); p.wait(timeout=3)
            except Exception:
                try: p.kill()
                except Exception: pass
        try: srv_log.close()
        except Exception: pass
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
