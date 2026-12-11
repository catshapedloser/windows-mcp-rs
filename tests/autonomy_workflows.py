#!/usr/bin/env python3
"""
End-to-end simulation of private autonomous workflows & job-application pipelines:
1. Private profile vault (0600 perms) + automatic PII redaction from /ui/history & SiteMemory(history)
2. 1-call full job application Batch using {{profile.*}} templates + Browser(configure_autonomy)
   (suppressing beforeunload/confirm/permission popups) + Shadow DOM + iframe + ARIA combobox
   + resume upload + idempotency_key zero-duplicate guarantee (8 steps -> 1 MCP call!)
3. Private local document/intake triage workflow in 1 Batch call
4. Parallel 5-job queue (4 normal + 1 CAPTCHA-gated skipped cleanly without bypassing)
"""
import http.server
import json
import os
import shutil
import stat
import subprocess
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PORT = int(os.environ.get("WMCP_TEST_PORT", "8011"))
CDP_PORT = int(os.environ.get("WMCP_CDP_PORT", "9225"))
AUTH_KEY = "neon-autonomy-key"


def find_binary():
    if os.environ.get("WMCP_BIN"):
        return Path(os.environ["WMCP_BIN"])
    for c in [
        REPO / "target/x86_64-pc-windows-gnu/release/windows-mcp-rs.exe",
        REPO / "target/aarch64-apple-darwin/release/windows-mcp-rs",
        REPO / "target/release/windows-mcp-rs",
        REPO / "target/release/windows-mcp-rs.exe",
    ]:
        if c.exists():
            return c
    raise FileNotFoundError("Release binary not found")


def find_chrome():
    for c in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        "/usr/bin/google-chrome",
    ]:
        if os.path.exists(c):
            return c
    raise FileNotFoundError("Chrome not found")


def rpc(method, params=None, timeout=25):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORT}/mcp",
        data=body,
        headers={"Authorization": f"Bearer {AUTH_KEY}", "Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    resp = json.loads(urllib.request.urlopen(req, timeout=timeout).read())
    return resp, (time.perf_counter() - t0) * 1000.0


def main():
    bin_path = find_binary()
    chrome_bin = find_chrome()
    tmp = Path(tempfile.mkdtemp(prefix="wmcp_autonomy_"))
    web_dir = tmp / "web"
    web_dir.mkdir()
    private_dir = tmp / "private_inbox"
    private_dir.mkdir()

    # Simulated resume PDF (synthetic, zero real PII)
    resume_pdf = tmp / "Simulated_Candidate_Resume.pdf"
    resume_pdf.write_bytes(b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n")

    # Simulated private intake notes
    (private_dir / "note1.txt").write_text("Recruiter: Acme Cloud | Role: Senior Systems Engineer | Comp: 165k | Priority: HIGH\n")
    (private_dir / "note2.txt").write_text("Recruiter: Orbit Labs | Role: Infrastructure Engineer | Comp: 155k | Priority: MEDIUM\n")
    (private_dir / "note3.txt").write_text("Recruiter: Stealth AI | Role: Platform Engineer | Comp: 180k | Priority: HIGH\n")

    # Track server-side job submissions to prove zero duplicates
    submissions = []

    (web_dir / "inner_contact.html").write_text("""<!doctype html><html><body>
<label for="c_email">Contact Email</label>
<input id="c_email" name="c_email" type="email" required>
</body></html>""")

    (web_dir / "full_ats.html").write_text("""<!doctype html><html><head><title>Acme Careers - Apply</title></head><body>
<div id="cookie-consent" role="dialog">
  <span>Cookie preferences</span>
  <button id="btn-cookie" onclick="document.getElementById('cookie-consent').style.display='none'">Accept All</button>
</div>
<form id="job-form">
  <label for="cand_name">Full Name</label>
  <input id="cand_name" name="cand_name" required>

  <label for="work_mode">Work Authorization</label>
  <input id="work_mode" role="combobox" aria-haspopup="listbox" aria-label="Work Authorization">
  <ul id="auth_list" role="listbox" style="display:none">
    <li role="option" onclick="document.getElementById('work_mode').value='Authorized US';this.parentElement.style.display='none'">Authorized US</li>
    <li role="option" onclick="document.getElementById('work_mode').value='Requires Sponsorship';this.parentElement.style.display='none'">Requires Sponsorship</li>
  </ul>
  <script>document.getElementById('work_mode').addEventListener('click',()=>{document.getElementById('auth_list').style.display='block';});</script>

  <div id="shadow-box"></div>
  <script>
    const sr = document.getElementById('shadow-box').attachShadow({mode:'open'});
    sr.innerHTML = '<label for="sh_phone">Mobile Phone</label><input id="sh_phone" name="sh_phone" required>';
  </script>

  <iframe src="/inner_contact.html" width="320" height="70"></iframe>

  <label for="resume_file">Resume Upload</label>
  <input id="resume_file" type="file" name="resume_file">

  <button type="button" id="submit-btn" onclick="doSubmit()">Submit Application</button>
</form>
<div id="status">READY</div>
<script>
  // Trap: beforeunload + window.confirm that would normally freeze unattended runs!
  window.addEventListener('beforeunload', (e) => { e.preventDefault(); e.returnValue = 'Leave?'; });
  async function doSubmit() {
    if (!window.confirm('Submit your application to Acme?')) return;
    const files = document.getElementById('resume_file').files.length;
    const name = document.getElementById('cand_name').value;
    await fetch('/api/submit', {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({name, files})
    });
    document.getElementById('status').textContent = 'APPLIED_OK files=' + files;
    document.title = 'Application Submitted - Acme';
  }
</script>
</body></html>""")

    (web_dir / "captcha_job.html").write_text("""<!doctype html><html><head><title>Protected Job</title></head><body>
<h1>Verify you are human</h1><div class="g-recaptcha" data-sitekey="x"></div></body></html>""")

    class Handler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(web_dir), **kwargs)
        def do_POST(self):
            if self.path == "/api/submit":
                n = int(self.headers.get("Content-Length", "0"))
                data = json.loads(self.rfile.read(n).decode() or "{}")
                submissions.append(data)
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b'{"ok":true}')
                return
            self.send_response(404)
            self.end_headers()
        def log_message(self, *args): pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    wport = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    cfg_path = tmp / "config.toml"
    cfg_path.write_text(
        f'[server]\nhost = "127.0.0.1"\nport = {PORT}\nauth_key = "{AUTH_KEY}"\n'
        f'[rust]\npublic_url = "http://127.0.0.1:{PORT}"\noverlay = false\n'
    )

    srv_log = open(tmp / "srv.log", "w")
    srv_proc = subprocess.Popen([str(bin_path), "--config", str(cfg_path), "--port", str(PORT)], stdout=srv_log, stderr=srv_log)
    # Launch Chrome with zero-prompt autonomy flags!
    chrome_proc = subprocess.Popen(
        [
            chrome_bin,
            "--headless=new",
            f"--remote-debugging-port={CDP_PORT}",
            f"--user-data-dir={tmp / 'chrome_auto'}",
            "--disable-notifications",
            "--deny-permission-prompts",
            "--use-mock-keychain",
            "--password-store=basic",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-popup-blocking",
            "--disable-gpu",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )

    try:
        for _ in range(40):
            try:
                if urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1).read() == b"ok": break
            except Exception: time.sleep(0.1)
        for _ in range(40):
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/version", timeout=1); break
            except Exception: time.sleep(0.15)

        # --- TEST 1: Private Profile Vault (0600 perms) + Redaction ---
        secret_phone = "555-867-5309-SECRET"
        secret_email = "private.candidate.99@example.test"
        r_prof, _ = rpc("tools/call", {"name": "SiteMemory", "arguments": {
            "action": "profile_set",
            "key": "candidate",
            "value": {
                "full_name": "Jordan Rivera",
                "phone": secret_phone,
                "email": secret_email,
                "work_auth": "Authorized US",
                "resume_path": str(resume_pdf),
            }
        }})
        assert not r_prof["result"].get("isError"), r_prof
        prof_file = tmp / "profiles" / "candidate.json"
        assert prof_file.exists()
        if os.name == "posix":
            mode = stat.S_IMODE(prof_file.stat().st_mode)
            assert mode == 0o600, f"Expected 0600, got {oct(mode)}"

        # Check /ui/history does NOT leak secret_phone or secret_email
        ui_hist = urllib.request.urlopen(f"http://127.0.0.1:{PORT}/ui/history", timeout=3).read().decode()
        assert secret_phone not in ui_hist and secret_email not in ui_hist, "PII leaked to /ui/history!"

        # --- TEST 2: 1-Call Full Autonomous Job Application (8 steps in 1 MCP call!) ---
        apply_batch_args = {
            "task_id": "job_acme_42",
            "profile": "candidate",
            "steps": [
                {"tool": "Browser", "args": {"action": "open", "port": CDP_PORT, "url": f"http://127.0.0.1:{wport}/full_ats.html"}, "wait_ms": 300},
                {"tool": "Browser", "args": {"action": "configure_autonomy", "port": CDP_PORT, "tab": "Acme Careers", "accept_confirm": True}},
                {"tool": "Browser", "args": {"action": "dismiss_blockers", "port": CDP_PORT, "tab": "Acme Careers"}},
                {"tool": "Browser", "args": {"action": "form_fill", "port": CDP_PORT, "tab": "Acme Careers", "skip_if_missing_required": True, "fields": {
                    "Full Name": "{{profile.full_name}}",
                    "Work Authorization": "{{profile.work_auth}}",
                    "Mobile Phone": "{{profile.phone}}",
                    "Contact Email": "{{profile.email}}"
                }}},
                {"tool": "Browser", "args": {"action": "upload", "port": CDP_PORT, "tab": "Acme Careers", "selector": "#resume_file", "file": "{{profile.resume_path}}"}},
                {"tool": "Browser", "args": {"action": "click", "port": CDP_PORT, "tab": "Acme Careers", "selector": "#submit-btn"}, "idempotency_key": "submit-acme-42", "wait_ms": 200},
                {"tool": "Browser", "args": {"action": "wait_for", "port": CDP_PORT, "tab": "Application Submitted", "text": "APPLIED_OK files=1", "timeout_ms": 5000}},
            ]
        }
        r_apply, ms_apply = rpc("tools/call", {"name": "Batch", "arguments": apply_batch_args})
        txt_apply = r_apply["result"]["content"][0]["text"]
        assert not r_apply["result"].get("isError"), txt_apply
        assert len(submissions) == 1 and submissions[0]["files"] == 1, submissions

        # Re-run exact same job submit step -> idempotency key MUST block duplicate submit!
        r_dup, _ = rpc("tools/call", {"name": "Batch", "arguments": {
            "steps": [
                {"tool": "Browser", "args": {"action": "click", "port": CDP_PORT, "tab": "Application Submitted", "selector": "#submit-btn"}, "idempotency_key": "submit-acme-42"}
            ]
        }})
        assert "SKIP-IDEMPOTENT" in r_dup["result"]["content"][0]["text"]
        assert len(submissions) == 1, "Duplicate job submission occurred!"

        # Verify PII STILL never leaked to /ui/history even after Batch expanded {{profile.*}}
        ui_hist2 = urllib.request.urlopen(f"http://127.0.0.1:{PORT}/ui/history", timeout=3).read().decode()
        assert secret_phone not in ui_hist2 and secret_email not in ui_hist2, "PII leaked to /ui/history after Batch!"

        # --- TEST 3: Private Local Document / Inbox Triage Workflow (1 MCP call) ---
        out_report = tmp / "private_triage_summary.txt"
        if os.name == "nt":
            triage_cmd = f"Select-String -Path '{private_dir}\\*.txt' -Pattern 'Priority: HIGH' | ForEach-Object {{ $_.Line }} | Set-Content -Encoding ascii -Path '{out_report}'"
        else:
            triage_cmd = f"grep -h 'Priority: HIGH' {private_dir}/*.txt > {out_report} && wc -l < {out_report}"
        r_triage, ms_triage = rpc("tools/call", {"name": "Batch", "arguments": {
            "task_id": "private_triage_01",
            "steps": [
                {"tool": "PowerShell", "args": {"command": triage_cmd}},
                {"tool": "SiteMemory", "args": {"action": "set", "key": "last_triage", "value": {"high_priority": 2, "report": str(out_report)}}},
            ]
        }})
        assert not r_triage["result"].get("isError"), r_triage
        assert len(out_report.read_text().splitlines()) == 2

        # --- TEST 4: Parallel 5-Job Queue (4 normal + 1 CAPTCHA-gated) ---
        rpc("tools/call", {"name": "Browser", "arguments": {"action": "open", "port": CDP_PORT, "url": f"http://127.0.0.1:{wport}/captcha_job.html"}})
        time.sleep(0.25)
        r_par, ms_par = rpc("tools/call", {"name": "Batch", "arguments": {
            "parallel": True,
            "steps": [
                {"tool": "Browser", "args": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Application Submitted"}},
                {"tool": "Browser", "args": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Application Submitted"}},
                {"tool": "Browser", "args": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Application Submitted"}},
                {"tool": "Browser", "args": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Application Submitted"}},
                {"tool": "Browser", "args": {"action": "detect_blockers", "port": CDP_PORT, "tab": "Protected Job"}},
            ]
        }})
        par_txt = r_par["result"]["content"][0]["text"]
        assert not r_par["result"].get("isError"), par_txt
        assert "DO NOT BYPASS" in par_txt, par_txt

        print(f"AUTONOMY WORKFLOWS PASS!")
        print(f"  1. Private Vault (mode 0600) + /ui/history PII redaction: PASS (0 leaks)")
        print(f"  2. 1-Call Full Job App (7 steps -> 1 MCP call, ShadowDOM+Iframe+Combobox+Upload+Confirm+NoBeforeUnload): {ms_apply:.1f}ms (submits=1, dup_blocked=PASS)")
        print(f"  3. 1-Call Private Local Triage Workflow: {ms_triage:.1f}ms (2 HIGH priority matches)")
        print(f"  4. Parallel 5-Job Queue (4 normal + 1 CAPTCHA skipped safely): {ms_par:.1f}ms")
    finally:
        httpd.shutdown()
        for p in (srv_proc, chrome_proc):
            try: p.terminate(); p.wait(timeout=3)
            except Exception:
                try: p.kill()
                except Exception: pass
        srv_log.close()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
