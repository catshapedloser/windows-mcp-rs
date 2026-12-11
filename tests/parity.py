"""Parity tests for a windows-mcp compatible server: python parity.py <base_url>"""
import base64, json, subprocess, sys, time, urllib.parse
import mcpclient as m

base = sys.argv[1]
results = []
def check(name, fn):
    try:
        print("..", name, flush=True); detail = fn(); results.append((name, True, detail or ""))
    except Exception as e:
        results.append((name, False, f"{type(e).__name__}: {e}"[:400]))

baseline = json.load(open("../baseline/tools_list.json"))
state = {}

def t_discovery():
    st, h, b = m.req("GET", base + "/.well-known/oauth-authorization-server"); assert st == 200, st
    md = json.loads(b); assert "S256" in md["code_challenge_methods_supported"]
    st, h, b = m.req("GET", base + "/.well-known/oauth-protected-resource/mcp"); assert st == 200, f"PRM {st}"
    pr = json.loads(b); assert pr["authorization_servers"], pr
    return f"issuer={md['issuer']} resource={pr['resource']}"
def t_unauth():
    st, h, b = m.req("POST", base + "/mcp", b"{}", {"Content-Type": "application/json"}); assert st == 401, st
    wa = h.get("WWW-Authenticate") or h.get("www-authenticate"); assert wa and "resource_metadata" in wa, wa
def t_bad_secret():
    saved = m.SEC; m.SEC = "wrong"
    try:
        try: m.oauth_token(base); raise RuntimeError("token issued with wrong secret")
        except AssertionError: pass
    finally: m.SEC = saved
def t_bad_redirect():
    q = urllib.parse.urlencode(dict(response_type="code", client_id=m.CID, redirect_uri="https://evil.example/cb", code_challenge="x"*43, code_challenge_method="S256"))
    st, h, b = m.req("GET", f"{base}/oauth/authorize?{q}"); assert st == 400, st
def t_token():
    md, tok = m.oauth_token(base); state["tok"] = tok
def t_refresh():
    # full flow again, then exchange the refresh token
    verifier_flow = m.req
    import secrets, hashlib
    v = secrets.token_urlsafe(48); ch = base64.urlsafe_b64encode(hashlib.sha256(v.encode()).digest()).rstrip(b"=").decode()
    red = "https://gemini.google.com/oauth/callback"
    q = urllib.parse.urlencode(dict(response_type="code", client_id=m.CID, redirect_uri=red, code_challenge=ch, code_challenge_method="S256", state="s"))
    st, h, b = m.req("GET", f"{base}/oauth/authorize?{q}"); assert st == 302, (st, b)
    code = urllib.parse.parse_qs(urllib.parse.urlparse(h.get("Location") or h.get("location")).query)["code"][0]
    basic = base64.b64encode(f"{m.CID}:{m.SEC}".encode()).decode()
    st, h, b = m.req("POST", base + "/oauth/token", urllib.parse.urlencode(dict(grant_type="authorization_code", code=code, code_verifier=v, client_id=m.CID, redirect_uri=red)).encode(),
                     {"Content-Type": "application/x-www-form-urlencoded", "Authorization": "Basic " + basic}); assert st == 200, (st, b)
    rt = json.loads(b)["refresh_token"]
    st, h, b = m.req("POST", base + "/oauth/token", urllib.parse.urlencode(dict(grant_type="refresh_token", refresh_token=rt, client_id=m.CID, client_secret=m.SEC)).encode(),
                     {"Content-Type": "application/x-www-form-urlencoded"}); assert st == 200, (st, b)
    return "google redirect + client_secret_basic + refresh ok"

def client():
    c = m.Client(base, state["tok"]); state["init"] = c.init(); state["c"] = c; return c
def t_init():
    c = client(); return state["init"]["serverInfo"]
def t_tools():
    st, res, n = state["c"].rpc("tools/list", {}); got = res["result"]
    assert got == baseline, "tools/list differs from baseline"
    return f"{len(got['tools'])} tools identical"
def call(name, args):
    res, n = state["c"].call(name, args); r = res["result"]
    assert not r.get("isError"), json.dumps(r)[:300]
    return r
def text(r): return "\n".join(i.get("text", "") for i in r["content"] if i["type"] == "text")
def t_snapshot():
    r = call("Snapshot", {}); t = text(r); assert "UI Tree:" in t and "window" in t, t[:300]
    return f"{len(t)} chars"
def t_snapshot_vision():
    r = call("Snapshot", {"use_vision": True}); img = [i for i in r["content"] if i["type"] == "image"]; assert img
    return f"{len(base64.b64decode(img[0]['data']))//1024} KB {img[0]['mimeType']}"
def t_screenshot():
    r = call("Screenshot", {}); img = [i for i in r["content"] if i["type"] == "image"]; assert img
    raw = base64.b64decode(img[0]["data"]); assert len(raw) > 1000
    return f"{len(raw)//1024} KB {img[0]['mimeType']}"
def t_display():
    r = call("DisplayInventory", {}); assert r["structuredContent"]["result"][0]["resolution"]
def t_move():
    out = subprocess.run(["powershell", "-NoProfile", "-Command", "Add-Type -A System.Windows.Forms;$p=[Windows.Forms.Cursor]::Position;\"$($p.X),$($p.Y)\""], capture_output=True, text=True).stdout.strip()
    x, y = map(int, out.split(",")); r = call("Move", {"loc": [x, y]}); return text(r)
def t_clipboard():
    old = text(call("Clipboard", {"mode": "get"}))
    call("Clipboard", {"mode": "set", "text": "parity-test-✓"}); got = text(call("Clipboard", {"mode": "get"}))
    assert "parity-test-✓" in got, got
    if old.startswith("Clipboard content:\n"): call("Clipboard", {"mode": "set", "text": old[len("Clipboard content:\n"):]})
def t_wait(): call("Wait", {"duration": 0})
def t_powershell():
    r = call("PowerShell", {"command": "Write-Output 'hi-from-ps'"}); assert "hi-from-ps" in r["structuredContent"]["result"]
def t_fs():
    r = call("FileSystem", {"mode": "info", "path": "C:\\Windows"}); assert "Directory" in text(r) or "directory" in text(r).lower()
def t_process():
    r = call("Process", {"mode": "list", "limit": 5}); assert "PID" in text(r) or "pid" in text(r).lower()
def t_registry():
    r = call("Registry", {"mode": "get", "path": "HKCU:\\Control Panel\\Desktop", "name": "WallPaper"}); return text(r)[:80]
def t_scrape():
    r = call("Scrape", {"url": "https://example.com", "use_sampling": False}); assert "domain" in text(r).lower() and "Content:" in text(r), text(r)[:200]
def t_waitfor():
    r = call("WaitFor", {"condition": "element_exists", "text": "Minimize", "timeout": 5}); return text(r)
def t_chrome_dom():
    title = subprocess.run(["powershell", "-NoProfile", "-Command", "(Get-Process chrome | ? { $_.MainWindowTitle -like '*Google Chrome' } | select -First 1).MainWindowTitle"], capture_output=True, text=True).stdout.strip()
    assert title, "no Chrome window open"
    prev = subprocess.run(["powershell", "-NoProfile", "-Command", "Add-Type -Name W -Namespace U -MemberDefinition '[DllImport(\"user32.dll\")] public static extern System.IntPtr GetForegroundWindow();';[U.W]::GetForegroundWindow().ToInt64()"], capture_output=True, text=True).stdout.strip()
    try:
        call("App", {"mode": "switch", "name": title}); time.sleep(0.3)
        t0 = time.perf_counter(); r = call("Snapshot", {"use_dom": True}); dt = (time.perf_counter() - t0) * 1000
        t = text(r); fw = t[t.find("Focused Window"):t.find("Opened Windows")]
        assert "Google Chrome" in fw, fw[:300]
        tree = t[t.find("UI Tree:"):]; assert "document" in tree and tree.count("\n") > 5, tree[:500]
        r2 = call("Scrape", {"url": "about:current", "use_dom": True}); assert "Content:" in text(r2)
        return f"{dt:.0f} ms, {tree.count(chr(10))} lines"
    finally:
        if prev: subprocess.run(["powershell", "-NoProfile", "-Command", f"Add-Type -Name W2 -Namespace U -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(System.IntPtr h);';[U.W2]::SetForegroundWindow([IntPtr]{prev})"])

for n, f in [("oauth discovery", t_discovery), ("unauthenticated 401 + WWW-Authenticate", t_unauth), ("wrong client_secret rejected", t_bad_secret),
             ("foreign redirect_uri rejected", t_bad_redirect), ("PKCE token flow", t_token), ("Gemini redirect + refresh_token", t_refresh),
             ("initialize", t_init), ("tools/list schema parity", t_tools), ("Snapshot", t_snapshot), ("Snapshot use_vision", t_snapshot_vision),
             ("Screenshot", t_screenshot), ("DisplayInventory", t_display), ("Move (safe, in place)", t_move), ("Clipboard roundtrip", t_clipboard),
             ("Wait", t_wait), ("PowerShell", t_powershell), ("FileSystem info", t_fs), ("Process list", t_process), ("Registry get", t_registry),
             ("Scrape http", t_scrape), ("WaitFor", t_waitfor), ("Chrome tab DOM read", t_chrome_dom)]:
    check(n, f)
ok = sum(1 for r in results if r[1])
for n, p, d in results: print(f"{'PASS' if p else 'FAIL'}  {n:42s} {d}")
print(f"\n{ok}/{len(results)} passed")
json.dump([{"test": n, "pass": p, "detail": d} for n, p, d in results], open(f"../baseline/parity_{urllib.parse.urlparse(base).port or 443}.json", "w"), indent=1)
sys.exit(0 if ok == len(results) else 1)
