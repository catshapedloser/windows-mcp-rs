import sys, os, time, json, ctypes, subprocess
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcpclient import *
u = ctypes.windll.user32
u.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
out = os.path.join(os.environ["TEMP"], "bgform.txt")
for f in (out, out + ".state"):
    if os.path.exists(f): os.remove(f)
fg0 = u.GetForegroundWindow()
p = subprocess.Popen(["powershell", "-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden",
                      "-File", os.path.join(os.path.dirname(os.path.abspath(__file__)), "bgform.ps1"), out],
                     creationflags=0x08000000)
for _ in range(100):
    if os.path.exists(out) and os.path.getsize(out) > 0: break
    time.sleep(0.1)
pts = dict(l.split("=") for l in open(out).read().split())
pt = {k: [int(x) for x in v.split(",")] for k, v in pts.items()}
time.sleep(0.5)
class P(ctypes.Structure): _fields_ = [("x", ctypes.c_long), ("y", ctypes.c_long)]
c0 = P(); u.GetCursorPos(ctypes.byref(c0))
fg1 = u.GetForegroundWindow()
base = os.environ.get("WMCP_BASE", "http://127.0.0.1:8000")
_, tok = oauth_token(base)
c = Client(base, tok)
res = []
for name, args in [("Type", {"loc": pt["box"], "text": "hello from background"}),
                   ("Click", {"loc": pt["btn"]}),
                   ("Click", {"loc": pt["chk"]})]:
    st, r, _ = c.rpc("tools/call", {"name": name, "arguments": args})
    res.append(r["result"]["content"][0]["text"])
time.sleep(0.8)
c1 = P(); u.GetCursorPos(ctypes.byref(c1))
fg2 = u.GetForegroundWindow()
state = open(out + ".state").read()
p.kill()
print("\n".join(res))
print(state.strip())
def title(h):
    b = ctypes.create_unicode_buffer(200); u.GetWindowTextW(h, b, 200); return b.value
print("fg before:", title(fg1), "| after:", title(fg2), "| cursor before:", (c0.x, c0.y), "after:", (c1.x, c1.y))
print("foreground unchanged:", fg1 == fg2, "| cursor unchanged:", (c0.x, c0.y) == (c1.x, c1.y), "| form stole focus at launch:", fg0 != fg1)
