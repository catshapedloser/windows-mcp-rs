#!/usr/bin/env python3
"""10-scenario real agent trial suite for NEON_CRITIQUE.md.
Runs on spare port 8011 with throwaway config and PID-only cleanup.
Measures latency, exposes real security/UX gaps, and verifies fixes."""

import http.server
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BIN = REPO / "target/aarch64-apple-darwin/release/windows-mcp-rs"
PORT = 8011
AUTH = "neon-critique-trial-key"


def rpc(method, params=None, rid=1):
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp",
        data=json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params or {}}).encode(),
        headers={"Authorization": f"Bearer {AUTH}", "Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    res = json.loads(urllib.request.urlopen(req, timeout=20).read())
    return res, (time.perf_counter() - t0) * 1000.0


def tool(name, args):
    res, ms = rpc("tools/call", {"name": name, "arguments": args})
    txt = res["result"]["content"][0]["text"]
    is_err = res["result"].get("isError", False)
    return txt, is_err, ms


def main():
    tmp = Path(tempfile.mkdtemp(prefix="wmcp_critique_"))
    cfg_path = tmp / "config.toml"
    cfg_path.write_text(
        f'[server]\nhost = "127.0.0.1"\nport = {PORT}\nauth_key = "{AUTH}"\n'
        f'[rust]\npublic_url = "http://127.0.0.1:{PORT}"\noverlay = false\n'
    )

    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b"<html><body><h1>Trial Fixture</h1><p>Status OK</p></body></html>")
        def log_message(self, *a):
            pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    wport = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    proc = subprocess.Popen([str(BIN), "--config", str(cfg_path), "--port", str(PORT)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(50):
        try:
            if urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1).read() == b"ok":
                break
        except Exception:
            time.sleep(0.1)

    results = []
    try:
        # 1. Tool surface exact match
        tlist, ms = rpc("tools/list")
        names = sorted(t["name"] for t in tlist["result"]["tools"])
        base = sorted(t["name"] for t in json.loads((REPO / "baseline/tools_list.json").read_text())["tools"])
        results.append(("1. Tool surface", names == base, f"{len(names)}/24 ({ms:.1f}ms)"))

        # 2. Research / Scrape + SSRF metadata check
        txt, err, ms = tool("Scrape", {"url": f"http://127.0.0.1:{wport}/"})
        ok_scrape = (not err) and ("Trial Fixture" in txt)
        txt_ssrf, err_ssrf, _ = tool("Scrape", {"url": "http://169.254.169.254/latest/meta-data/"})
        ssrf_blocked = err_ssrf and ("blocked" in txt_ssrf.lower() or "ssrf" in txt_ssrf.lower() or "metadata" in txt_ssrf.lower())
        results.append(("2. Scrape & SSRF guard", ok_scrape and ssrf_blocked, f"scrape={ok_scrape} ({ms:.1f}ms), ssrf_blocked={ssrf_blocked}"))

        # 3. File work (grep + batch_read + stat_tree)
        g, ge, gms = tool("FileSystem", {"mode": "grep", "path": str(REPO / "src"), "query": "check_disk_space", "ext": "rs"})
        br, bre, bms = tool("FileSystem", {"mode": "batch_read", "path": str(REPO), "paths": ["src/main.rs", "src/ui.rs"], "limit": 20})
        st, ste, sms = tool("FileSystem", {"mode": "stat_tree", "path": str(REPO / "src"), "top_n": 5})
        results.append(("3. FileSystem power ops", not (ge or bre or ste), f"grep={gms:.1f}ms batch={bms:.1f}ms stat={sms:.1f}ms"))

        # 4. Native Terminal (persistent PTY + cwd)
        t1, e1, m1 = tool("PowerShell", {"session": "crit1", "cwd": str(tmp), "command": "pwd"})
        t2, e2, m2 = tool("PowerShell", {"session": "crit1", "command": "echo $PWD"})
        t3, e3, m3 = tool("PowerShell", {"session": "crit1", "action": "close"})
        ok_term = (not (e1 or e2 or e3)) and (tmp.name in t1) and (tmp.name in t2)
        results.append(("4. Native PTY session", ok_term, f"cmd1={m1:.1f}ms cmd2={m2:.1f}ms close={m3:.1f}ms"))

        # 5. Resilient Batch (parallel + retry)
        cfile = tmp / "c.txt"
        flaky = f"n=$(cat {cfile} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {cfile}; [ $n -ge 2 ] && echo OK_NOW || echo FAIL_ONCE"
        btxt, berr, bms = tool("Batch", {"steps": [
            {"tool": "PowerShell", "args": {"command": flaky}, "verify_contains": "OK_NOW", "retries": 2, "retry_delay_ms": 20},
            {"tool": "SiteMemory", "args": {"action": "selftest"}},
        ]})
        results.append(("5. Batch auto-retry", (not berr) and ("recovered after 1 retries" in btxt), f"{bms:.1f}ms"))

        # 6. Sysinfo + Disk Warning
        sitxt, sierr, sims = tool("Process", {"mode": "sysinfo", "section": "inventory"})
        results.append(("6. Sysinfo + disk health", (not sierr) and ("disk_health" in sitxt), f"{sims:.1f}ms"))

        # 7. Vault PII scrubbing
        tool("SiteMemory", {"action": "profile_set", "key": "trial", "value": {"secret_email": "trial_pii_99@example.test"}})
        tool("Batch", {"profile": "trial", "steps": [{"tool": "PowerShell", "args": {"command": "echo {{profile.secret_email}}"}}]})
        hist_req = urllib.request.Request(f"http://127.0.0.1:{PORT}/ui/history", headers={"Authorization": f"Bearer {AUTH}"})
        hist = urllib.request.urlopen(hist_req, timeout=5).read().decode()
        no_leak = "trial_pii_99@example.test" not in hist
        results.append(("7. Vault PII scrub", no_leak, f"no_leak={no_leak}"))

        # 8. Path traversal check on durable task_id & vault profile key
        pt1, pte1, _ = tool("SiteMemory", {"action": "profile_set", "key": "../../escape", "value": {"a": "b"}})
        escaped = (tmp / "escape.json").exists() or (tmp.parent / "escape.json").exists()
        results.append(("8. Path traversal guard", not escaped, f"escaped={escaped}"))

        # 9. /ui/control CSRF / Origin protection check
        csrf_req = urllib.request.Request(
            f"http://127.0.0.1:{PORT}/ui/control",
            data=json.dumps({"action": "stop"}).encode(),
            headers={"Content-Type": "application/json", "Origin": "https://evil.example"},
            method="POST",
        )
        try:
            urllib.request.urlopen(csrf_req, timeout=5)
            csrf_blocked = False
        except urllib.error.HTTPError as e:
            csrf_blocked = e.code in (401, 403)
        results.append(("9. /ui/control CSRF guard", csrf_blocked, f"cross_origin_blocked={csrf_blocked}"))

        # 10. Actionable error hints check
        e_txt, e_flag, _ = tool("SiteMemory", {"action": "nonexistent_action"})
        has_hint = "Supported:" in e_txt or "hint" in e_txt.lower() or "fix:" in e_txt.lower()
        results.append(("10. Actionable error hint", has_hint, e_txt[:90]))


        # 11. New capabilities: FileSystem(mode="patch") + SiteMemory(action="hints") + GET /ui/diagnostics
        pf = tmp / "patch_me.txt"
        pf.write_text("hello world\n")
        ptxt, perr, pms = tool("FileSystem", {"mode": "patch", "path": str(pf), "old_text": "world", "new_text": "neon"})
        htxt, herr, hms = tool("SiteMemory", {"action": "hints", "goal": "edit code"})
        diag = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{PORT}/ui/diagnostics", timeout=5).read().decode())
        ok_new = (not perr) and ("neon" in pf.read_text()) and (not herr) and ("mode='patch'" in htxt) and ("disk_health" in diag)
        results.append(("11. Patch+Hints+Diag", ok_new, f"patch={pms:.1f}ms hints={hms:.1f}ms diag_ok={'disk_health' in diag}"))

        # 12. Kill PID<=0 safety guard
        ktxt, kerr, _ = tool("Process", {"mode": "kill", "pid": -1})
        results.append(("12. Kill PID<=0 guard", kerr and ("unsafe PID" in ktxt), ktxt[:60]))

        passed = sum(1 for _, ok, _ in results if ok)
        print(f"=== 10-SCENARIO CRITIQUE TRIALS: {passed}/{len(results)} PASS ===")
        for name, ok, detail in results:
            print(f"  [{'PASS' if ok else 'GAP '}] {name:26s} | {detail}")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except Exception:
            proc.kill()
        httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
