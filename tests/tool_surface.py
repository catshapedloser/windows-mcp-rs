"""Enforces the STABLE TOOL LIST RULE: fails if the live tools/list tool-name set differs from the
frozen list below unless ALLOW_TOOL_CHANGE=1 is set (a changed tool name resets Gemini permissions).
Starts its own server on a spare port (WMCP_TEST_PORT, default 8005) with a copy of the live config.
Non-hub node: 20 stock tools + ReportProblem + Look + Browser + Batch + SiteMemory = 25 (the hub adds Computers = 26).
"""
import json, os, re, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tests"))
import mcpclient

PORT = os.environ.get("WMCP_TEST_PORT", "8005")
BIN = os.path.join(ROOT, "target", "x86_64-pc-windows-gnu", "release", "windows-mcp-rs.exe")
CFG = os.path.expandvars(r"%USERPROFILE%\.windows-mcp\config.toml")
EXPECTED = {
    "App", "Browser", "Batch", "Clipboard", "Click", "DisplayInventory", "FileSystem", "Look", "Move",
    "MultiEdit", "MultiSelect", "Notification", "PowerShell", "Process", "Registry", "ReportProblem",
    "Screenshot", "Scrape", "Scroll", "Shortcut", "SiteMemory", "Snapshot", "Type", "Wait", "WaitFor",
}

def test_cfg():
    txt = open(CFG, "r", encoding="utf-8-sig").read()
    if re.search(r"(?m)^overlay\s*=", txt):
        txt = re.sub(r"(?m)^overlay\s*=.*$", "overlay = false", txt)
    elif re.search(r"(?m)^\[rust\]\s*$", txt):
        txt = re.sub(r"(?m)^(\[rust\]\s*)$", r"\1\noverlay = false", txt, count=1)
    else:
        txt += "\n[rust]\noverlay = false\n"
    fd, path = tempfile.mkstemp(prefix="wmcp_surface_", suffix=".toml")
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(txt)
    return path

def main():
    cfg = test_cfg()
    proc = subprocess.Popen(
        [BIN, "--config", cfg, "--port", PORT],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        base = "http://127.0.0.1:" + PORT
        for _ in range(40):
            try:
                st, _, _ = mcpclient.req("GET", base + "/.well-known/oauth-authorization-server", timeout=2)
                if st == 200: break
            except Exception:
                time.sleep(0.25)
        _, tok = mcpclient.oauth_token(base)
        cli = mcpclient.Client(base, tok)
        cli.init()
        st, tl, _ = cli.rpc("tools/list", {})
        assert st == 200, tl
        tools = tl["result"]["tools"]
        actual = {t["name"] for t in tools}
        expected = set(EXPECTED) | ({"Computers"} if "Computers" in actual else set())
        added = sorted(actual - expected)
        removed = sorted(expected - actual)
        if added or removed:
            msg = f"Tool surface drift! added={added} removed={removed}"
            if os.environ.get("ALLOW_TOOL_CHANGE") == "1":
                print(f"[WARN allowed via ALLOW_TOOL_CHANGE=1] {msg}")
            else:
                print(f"[FAIL] {msg}")
                sys.exit(1)
        # the steering rule: nothing may advertise select-all/copy/paste/cut as the way to read or replace text
        sc = next(t for t in tools if t["name"] == "Shortcut")["description"]
        assert "select-all" in sc, "Shortcut description lost its select-all/copy/paste steering"
        print(f"[PASS] tool_surface: {len(actual)} tools match the frozen list")
    finally:
        proc.terminate()
        try: proc.wait(timeout=4)
        except Exception: proc.kill()
        try: os.remove(cfg)
        except Exception: pass

if __name__ == "__main__":
    main()
