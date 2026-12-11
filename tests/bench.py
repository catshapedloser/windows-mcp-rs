"""Benchmark a windows-mcp compatible server: python bench.py <base_url> <out.json>"""
import base64, json, statistics, subprocess, sys, time
import mcpclient as m

base, out = sys.argv[1], sys.argv[2]
N = 5
meta, tok = m.oauth_token(base)
c = m.Client(base, tok); c.init()

def timed(name, args):
    t = time.perf_counter(); res, n = c.call(name, args); dt = (time.perf_counter() - t) * 1000
    r = res.get("result") or {}
    assert "error" not in res and not r.get("isError"), (name, json.dumps(res)[:800])
    return dt, n, r

def median(name, args, n=N):
    rows = [timed(name, args) for _ in range(n)]
    return statistics.median(r[0] for r in rows), rows[-1]

def img_kb(r):
    for it in r.get("content", []):
        if it["type"] == "image":
            return round(len(base64.b64decode(it["data"])) / 1024, 1), it.get("mimeType")
    return None, None

def text(r):
    return "\n".join(it.get("text", "") for it in r.get("content", []) if it["type"] == "text")

res = {"base": base}
# warm-up
timed("Snapshot", {"use_vision": False})
res["snapshot_ms"], (_, n, r) = median("Snapshot", {"use_vision": False}); res["snapshot_bytes"] = n
res["screenshot_ms"], (_, n, r) = median("Screenshot", {}); res["screenshot_kb"], res["screenshot_mime"] = img_kb(r)
res["screenshot_response_kb"] = round(n / 1024, 1)
res["tools_list_ms"] = statistics.median(
    [(lambda t: (c.rpc("tools/list", {}), (time.perf_counter() - t) * 1000)[1])(time.perf_counter()) for _ in range(N)])

# Chrome DOM: focus a Chrome window, read DOM, then restore the previously focused window.
ps = ("Add-Type -Name W -Namespace U -MemberDefinition '[DllImport(\"user32.dll\")] public static extern System.IntPtr GetForegroundWindow();';"
      "[U.W]::GetForegroundWindow().ToInt64()")
prev = int(subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True, text=True).stdout.strip() or 0)
st = subprocess.run(["powershell", "-NoProfile", "-Command",
    "(Get-Process chrome | ? { $_.MainWindowTitle -like '*Google Chrome' } | select -First 1).MainWindowTitle"], capture_output=True, text=True).stdout.strip()
import re
st = re.sub(r"^\(\d+\)\s*", "", st)
res["chrome_window"] = st
print("switch:", timed("App", {"mode": "switch", "name": st})[2])
time.sleep(0.5)
res["chrome_dom_ms"], (_, n, r) = median("Snapshot", {"use_dom": True, "use_vision": False})
t = text(r); res["chrome_dom_bytes"] = n
fw = t[t.find("Focused Window"):t.find("Opened Windows")]
res["chrome_dom_ok"] = ("Google Chrome" in fw) and ("document" in t[t.find("UI Tree"):])
open(out.replace(".json", "_dom.txt"), "w", encoding="utf-8").write(t)
# safe input action: move the mouse to where it already is (no click) and a Wait 0
cur = subprocess.run(["powershell", "-NoProfile", "-Command",
    "Add-Type -A System.Windows.Forms;$p=[Windows.Forms.Cursor]::Position;\"$($p.X),$($p.Y)\""], capture_output=True, text=True).stdout.strip()
x, y = map(int, cur.split(","))
res["move_ms"], _ = median("Move", {"loc": [x, y]})
res["shortcut_noop_ms"], _ = median("Wait", {"duration": 0})
if prev:
    subprocess.run(["powershell", "-NoProfile", "-Command",
        f"Add-Type -Name W2 -Namespace U -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(System.IntPtr h);';[U.W2]::SetForegroundWindow([IntPtr]{prev})"])
json.dump(res, open(out, "w"), indent=2)
print(json.dumps(res, indent=2))
