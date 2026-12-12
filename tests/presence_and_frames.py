#!/usr/bin/env python3
"""
Verification suite for Round 5 Addendum D & E:
- D: 100-call non-interference regression (proves frontmost app & clipboard are untouched),
     user presence in /health?detail=1 and Snapshot, smart foreground-busy deferral.
- E: Local-only background CDP frame recording at 5+ fps on an animated HTML window,
     on-device keyframe extraction + text-diff timeline (analyze_frames), get_frame (/media/{id}),
     and cheap frame-diff watch (detecting live changes).
"""
import http.server, json, re, shutil, subprocess, tempfile, threading, time, urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PORT = 8011
CDP_PORT = 9225
KEY = "r5-de-key"


def front_app():
    try:
        return subprocess.check_output(["lsappinfo", "front"], text=True).strip()
    except Exception:
        return ""


def read_clipboard():
    try:
        return subprocess.check_output(["pbpaste"], text=True)
    except Exception:
        return ""


def main():
    bin_path = REPO / "target/aarch64-apple-darwin/release/windows-mcp-rs"
    chrome_bin = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    tmp = Path(tempfile.mkdtemp(prefix="wmcp_de_"))
    web = tmp / "web"
    web.mkdir()
    (web / "anim.html").write_text("""<!doctype html><html><head><title>Anim Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#111;color:#eee">
  <h1 id="stage">STAGE_1: Loading</h1>
  <div id="box" style="width:120px;height:40px;background:#e11d48"></div>
  <input id="note" placeholder="status">
  <script>
    const stages = [
      ['STAGE_1: Loading', '#e11d48', '120px'],
      ['STAGE_2: Processing Form', '#f59e0b', '240px'],
      ['STAGE_3: Validating', '#3b82f6', '360px'],
      ['DONE_STABLE: Complete', '#10b981', '480px'],
    ];
    let i = 0;
    const t = setInterval(() => {
      i++;
      if (i >= stages.length) { clearInterval(t); return; }
      document.getElementById('stage').textContent = stages[i][0];
      document.getElementById('box').style.background = stages[i][1];
      document.getElementById('box').style.width = stages[i][2];
    }, 350);
  </script>
</body></html>""")

    class H(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **kw):
            super().__init__(*a, directory=str(web), **kw)
        def log_message(self, *a): pass

    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    wport = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    cfg = tmp / "config.toml"
    cfg.write_text(f'[server]\nhost="127.0.0.1"\nport={PORT}\nauth_key="{KEY}"\n[rust]\npublic_url="http://127.0.0.1:{PORT}"\noverlay=false\n')

    srv = subprocess.Popen([str(bin_path), "--config", str(cfg), "--port", str(PORT)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    chrome = subprocess.Popen(
        [chrome_bin, "--headless=new", f"--remote-debugging-port={CDP_PORT}", f"--user-data-dir={tmp/'c'}",
         "--no-first-run", "--no-default-browser-check", "--disable-gpu", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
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

        def call(name, args):
            body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}).encode()
            req = urllib.request.Request(f"http://127.0.0.1:{PORT}/mcp", data=body, headers={"Authorization": f"Bearer {KEY}", "Content-Type": "application/json"})
            t0 = time.perf_counter()
            r = json.loads(urllib.request.urlopen(req, timeout=20).read())["result"]
            return r["content"][0]["text"], bool(r.get("isError")), (time.perf_counter() - t0) * 1000

        # --- ITEM D: Presence + Busy Deferral + 100-Call Non-Interference ---
        front_before = front_app()
        clip_before = read_clipboard()

        hd = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health?detail=1").read())
        assert "user_presence" in hd and "idle_secs" in hd["user_presence"], hd

        snap_txt, err, _ = call("Snapshot", {})
        assert not err and "[Presence: user_idle=" in snap_txt, snap_txt

        # Smart mode switching: foreground request while user busy MUST defer cleanly!
        busy_txt, busy_err, _ = call("Click", {"mode": "foreground", "simulate_busy": True})
        assert busy_err and "needs foreground, user is busy" in busy_txt, busy_txt

        # Open animated test window on headless Chrome
        call("Browser", {"action": "open", "port": CDP_PORT, "url": f"http://127.0.0.1:{wport}/anim.html"})
        time.sleep(0.15)

        # 100 mixed background calls
        t100 = time.perf_counter()
        for i in range(100):
            k = i % 4
            if k == 0:
                _, e, _ = call("Browser", {"action": "eval", "port": CDP_PORT, "tab": "Anim Test", "js": "1+1"})
            elif k == 1:
                _, e, _ = call("SiteMemory", {"action": "selftest"})
            elif k == 2:
                _, e, _ = call("Process", {"mode": "sysinfo", "section": "inventory", "cache_ttl_secs": 30})
            else:
                _, e, _ = call("Snapshot", {"diff": True})
            assert not e, f"Call {i} failed"
        ms_100 = (time.perf_counter() - t100) * 1000

        assert front_app() == front_before, "Foreground app changed during 100-call run!"
        assert read_clipboard() == clip_before, "Clipboard changed during 100-call run!"

        # --- ITEM E: Record + Analyze Frames + Get Frame + Watch ---
        # Reload anim.html so all 4 stages play cleanly during recording
        call("Browser", {"action": "navigate", "port": CDP_PORT, "tab": "Anim Test", "url": f"http://127.0.0.1:{wport}/anim.html"})
        rec_txt, err, _ = call("Screenshot", {"action": "record_start", "cdp_port": CDP_PORT, "tab": "Anim Test", "fps": 6, "max_secs": 8})
        assert not err and "recording_id=" in rec_txt, rec_txt
        rec_id = re.search(r"recording_id=(rec_[a-zA-Z0-9]+)", rec_txt).group(1)

        time.sleep(1.7)
        stop_txt, err, _ = call("Screenshot", {"action": "record_stop", "recording_id": rec_id})
        assert not err and "frames=" in stop_txt, stop_txt

        ana_txt, err, ms_ana = call("Screenshot", {"action": "analyze_frames", "recording_id": rec_id, "threshold": 0.01})
        assert not err and "Timeline (what changed when):" in ana_txt and "keyframes=" in ana_txt, ana_txt

        gf_txt, err, _ = call("Look", {"action": "get_frame", "recording_id": rec_id, "index": 0})
        assert not err and "/media/" in gf_txt, gf_txt
        m_url = re.search(r"(http://127\.0\.0\.1:\d+/media/[a-zA-Z0-9_-]+)", gf_txt).group(1)
        png_bytes = urllib.request.urlopen(m_url, timeout=3).read()
        assert png_bytes[:4] == b"\x89PNG", "Served frame is not valid PNG!"

        # Watch test: trigger a text change in 300ms while watch is polling
        def trigger_change():
            time.sleep(0.35)
            call("Browser", {"action": "eval", "port": CDP_PORT, "tab": "Anim Test", "js": "document.getElementById('stage').textContent='WATCH_TRIGGERED_OK'"})
        th = threading.Thread(target=trigger_change)
        th.start()
        w_txt, err, ms_watch = call("Screenshot", {"action": "watch", "cdp_port": CDP_PORT, "tab": "Anim Test", "until": "change", "timeout_secs": 5, "interval_ms": 120})
        th.join()
        assert not err and "Watch detected change" in w_txt, w_txt

        print(f"ADDENDUM D & E PASS!")
        print(f"  Item D: 100-call mixed run={ms_100:.1f}ms | frontmost_app=UNCHANGED | clipboard=UNCHANGED | busy_deferral=PASS")
        print(f"  Item E: {stop_txt}")
        print(f"  Analyze: {ms_ana:.1f}ms | Watch trigger: {ms_watch:.1f}ms | Served PNG frame: {len(png_bytes)}B")
        print(ana_txt)
    finally:
        httpd.shutdown()
        for p in (srv, chrome):
            try: p.terminate(); p.wait(timeout=3)
            except Exception:
                try: p.kill()
                except Exception: pass
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
