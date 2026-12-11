"""End-to-end test of all 20 tools against a running mac-mcp-rs (Python 3.9+, stdlib only).

    python3 tests/mac/mac_test.py [http://127.0.0.1:8000] [--no-switch]

Uses the OAuth PKCE flow with the credentials in ~/.mac-mcp/config.toml (or $MCP_CONFIG).
Background-action tests run on a small window this script opens itself (TestWindow.swift, never
activated) and closes at the end. Nothing touches the user's clipboard (Clipboard is read only),
mouse (Move goes to the current cursor position) or keyboard (Shortcut taps Shift only)."""
import json, os, re, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import mcpclient as m  # noqa: E402

BASE = next((a for a in sys.argv[1:] if a.startswith("http")), "http://127.0.0.1:8000")
DO_SWITCH = "--no-switch" not in sys.argv
results = []
c = None


def call(name, args):
    t = time.time()
    res, _ = c.call(name, args)
    r = res.get("result") or {}
    # hub mode: "[Mac mini] " prefix on text results, "(ran on ...)" after JSON results
    parts = [x.get("text", "") for x in r.get("content", []) if x.get("type") == "text" and not re.match(r"^\(ran on .*\)$", x.get("text", ""))]
    text = re.sub(r"^\[[^\]\n]{1,64}\] ", "", "\n".join(parts))
    return bool(r.get("isError")), text, r, int((time.time() - t) * 1000)


def rec(name, status, detail=""):
    results.append((name, status, detail.replace("\n", " ")[:160]))
    print(f"[{status}] {name}: {detail[:300]}")


def label(tree, pattern):
    for line in tree.splitlines():
        if re.search(pattern, line):
            mm = re.search(r"\[id:(\d+)\]", line)
            if mm:
                return int(mm.group(1))
    return None


def main():
    global c
    meta, tok = m.oauth_token(BASE)
    c = m.Client(BASE, tok)
    c.init()
    st, r, _ = c.rpc("tools/list")
    tools = r["result"]["tools"]
    base = json.load(open(os.path.join(HERE, "..", "..", "baseline", "tools_list.json"), encoding="utf-8"))["tools"]
    tools20 = [t for t in tools if t["name"] in {b["name"] for b in base}]
    for t in tools20:  # hub mode adds an optional `computer` argument
        t["inputSchema"]["properties"].pop("computer", None)
        t["inputSchema"]["properties"].pop("full_values", None)  # additive Snapshot option
    same = [t["name"] for t in tools20] == [t["name"] for t in base] and all(a["inputSchema"] == b["inputSchema"] for a, b in zip(tools20, base))
    rec("tools/list (20 tools, schemas == Windows baseline, + ReportProblem)", "PASS" if same and len(tools20) == 20 and "ReportProblem" in [t["name"] for t in tools] else "FAIL", f"{len(tools)} tools")

    err, txt, r, ms = call("DisplayInventory", {})
    ok = not err and json.loads(txt) and "bounds" in txt
    rec("DisplayInventory", "PASS" if ok else "FAIL", f"{ms}ms {txt[:120]}")

    err, txt, r, ms = call("Screenshot", {})
    imgs = [x for x in r.get("content", []) if x.get("type") == "image"]
    rec("Screenshot", "PASS" if not err and ("UI Tree" in txt or imgs) else "FAIL", f"{ms}ms images={len(imgs)} {len(txt)} chars")

    err, snap, r, ms = call("Snapshot", {})
    granted = "Accessibility: NOT GRANTED" not in snap
    rec("Snapshot", "PASS" if not err and "Focused Window" in snap else "FAIL", f"{ms}ms {len(snap)} chars, accessibility={'granted' if granted else 'NOT granted'}")
    cur = re.search(r"Cursor Position: \((-?\d+), (-?\d+)\)", snap)
    front = re.search(r"Focused Window:\n.*\n.*\n(.+?)\s{2,}\d", snap)
    front_name = front.group(1).strip() if front else None

    # ---- test window (background actions)
    tw = None
    exe = "/tmp/mcp-testwindow"
    if not os.path.exists(exe) or os.path.getmtime(exe) < os.path.getmtime(os.path.join(HERE, "TestWindow.swift")):
        subprocess.run(["swiftc", "-O", os.path.join(HERE, "TestWindow.swift"), "-o", exe], check=True)
    tw = subprocess.Popen([exe], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1.5)
    try:
        err, snap, r, ms = call("Snapshot", {})
        perm = "NEEDS-PERMISSION"
        if not granted:
            for n in ["Click (background)", "Type (background)", "Scroll (background)", "MultiSelect (background)", "MultiEdit (background)", "App resize", "WaitFor"]:
                rec(n, perm, "Accessibility not granted to the server binary")
            err, txt, _, _ = call("Click", {"loc": [5, 5]})
            rec("Click without permission returns hint", "PASS" if err and "Privacy & Security > Accessibility" in txt else "FAIL", txt)
        else:
            btn = label(snap, r'button "MCP Test Button"')
            f1 = label(snap, r'"MCP Field One"')
            f2 = label(snap, r'"MCP Field Two"')
            chk = label(snap, r'"MCP Test Check"')
            ra = label(snap, r'"Row Alpha"')
            rg = label(snap, r'"Row Gamma"')
            sa = label(snap, r'scroll area "MCP Scroll Area"') or label(snap, r'"MCP Scroll Area"')
            rec("Snapshot finds test window controls", "PASS" if None not in (btn, f1, f2, chk, ra, rg, sa) else "FAIL", f"button={btn} f1={f1} f2={f2} check={chk} rows={ra},{rg} scroll={sa}")

            err, txt, _, ms = call("Click", {"label": btn})
            time.sleep(0.2)
            _, s2, _, _ = call("WaitFor", {"condition": "text_exists", "text": "Clicks: 1", "window_name": "MCP Test Window", "timeout": 3})
            rec("Click (background)", "PASS" if not err and "background" in txt and "satisfied" in s2 else "FAIL", f"{ms}ms {txt} | {s2}")

            err, txt, _, ms = call("Type", {"label": f1, "text": "hello mac", "clear": True})
            _, s2, _, _ = call("WaitFor", {"condition": "element_exists", "text": "hello mac", "window_name": "MCP Test Window", "timeout": 3})
            rec("Type (background)", "PASS" if not err and "background" in txt and "satisfied" in s2 else "FAIL", f"{ms}ms {txt} | {s2}")

            err, txt, _, ms = call("Click", {"label": chk})
            _, s3, _, _ = call("Snapshot", {})
            ok = any("MCP Test Check" in l and '[value:"on"]' in l for l in s3.splitlines())
            rec("Click checkbox (background toggle)", "PASS" if not err and ok else "FAIL", f"{ms}ms {txt}")

            sa = label(s3, r'"MCP Scroll Area"') or sa
            err, txt, _, ms = call("Scroll", {"label": sa, "direction": "down", "wheel_times": 5})
            rec("Scroll (background)", "PASS" if not err and "background" in txt else "FAIL", f"{ms}ms {txt}")

            ra = label(s3, r'"Row Alpha"'); rg = label(s3, r'"Row Gamma"')
            err, txt, _, ms = call("MultiSelect", {"labels": [ra, rg]})
            rec("MultiSelect (background)", "PASS" if not err and "background" in txt else "FAIL", f"{ms}ms {txt}")

            f1 = label(s3, r'"MCP Field One"'); f2 = label(s3, r'"MCP Field Two"')
            err, txt, _, ms = call("MultiEdit", {"labels": [[f1, "one"], [f2, "two"]]})
            rec("MultiEdit (background)", "PASS" if not err and txt.count("in the background") == 2 and "every field verified" in txt else "FAIL", f"{ms}ms {txt}")

            err, txt, _, ms = call("App", {"mode": "resize", "name": "MCP Test Window", "window_size": [480, 320]})
            rec("App resize", "PASS" if not err and "480x320" in txt else "FAIL", f"{ms}ms {txt}")

            err, txt, _, ms = call("WaitFor", {"condition": "element_enabled", "text": "MCP Test Button", "window_name": "MCP Test Window", "timeout": 3})
            rec("WaitFor", "PASS" if not err and "satisfied" in txt else "FAIL", f"{ms}ms {txt}")

            if DO_SWITCH and front_name:
                err, txt, _, ms = call("App", {"mode": "switch", "name": "MCP Test Window"})
                err2, txt2, _, _ = call("App", {"mode": "switch", "name": front_name})
                rec("App switch (and back)", "PASS" if not err and not err2 else "FAIL", f"{ms}ms {txt} | back: {txt2}")
            else:
                rec("App switch", "SKIPPED", "--no-switch")

        if cur:
            err, txt, _, ms = call("Move", {"loc": [int(cur.group(1)), int(cur.group(2))]})
            rec("Move (to the current cursor position)", ("PASS" if not err else "FAIL") if granted else ("PASS" if "Accessibility" in txt else "FAIL"), f"{ms}ms {txt[:120]}")
        err, txt, _, ms = call("Shortcut", {"shortcut": "shift"})
        rec("Shortcut (shift only)", ("PASS" if not err else "FAIL") if granted else ("NEEDS-PERMISSION" if "Accessibility" in txt else "FAIL"), f"{ms}ms {txt[:120]}")
    finally:
        if tw:
            tw.terminate()

    err, txt, _, ms = call("Wait", {"duration": 0.2})
    rec("Wait", "PASS" if not err and "0.2" in txt else "FAIL", f"{ms}ms {txt}")
    err, txt, _, ms = call("Clipboard", {"mode": "get"})
    rec("Clipboard get (set not run: user's clipboard)", "PASS" if not err and "lipboard" in txt else "FAIL", f"{ms}ms {len(txt)} chars")
    err, txt, _, ms = call("PowerShell", {"command": "echo hello-$((40+2)); uname -m"})
    rec("PowerShell (zsh fallback)", "PASS" if not err and "hello-42" in txt and "Status Code: 0" in txt else "FAIL", f"{ms}ms {txt}")
    err, txt, _, ms = call("PowerShell", {"command": "sleep 5", "timeout": 1})
    rec("PowerShell timeout", "PASS" if "timed out" in txt else "FAIL", f"{ms}ms {txt}")

    d = "/tmp/mcp-fs-test"
    subprocess.run(["rm", "-rf", d])
    ok = True; det = []
    for args, want in [
        ({"mode": "write", "path": f"{d}/a.txt", "content": "line1\nline2\nline3"}, "Wrote"),
        ({"mode": "read", "path": f"{d}/a.txt", "offset": 2, "limit": 1}, "line2"),
        ({"mode": "info", "path": f"{d}/a.txt"}, "Type: File"),
        ({"mode": "copy", "path": f"{d}/a.txt", "destination": f"{d}/b.txt"}, "Copied"),
        ({"mode": "move", "path": f"{d}/b.txt", "destination": f"{d}/c.txt"}, "Moved"),
        ({"mode": "list", "path": d}, "c.txt"),
        ({"mode": "search", "path": d, "pattern": "*.txt"}, "Found 2"),
        ({"mode": "delete", "path": d, "recursive": True}, "Deleted directory"),
    ]:
        err, txt, _, _ = call("FileSystem", args)
        good = not err and want in txt
        ok &= good
        det.append(f"{args['mode']}={'ok' if good else 'FAIL:' + txt[:60]}")
    rec("FileSystem (8 modes)", "PASS" if ok else "FAIL", " ".join(det))

    err, txt, _, ms = call("Process", {"mode": "list", "sort_by": "cpu", "limit": 5})
    rec("Process list", "PASS" if not err and "PID" in txt else "FAIL", f"{ms}ms")
    sl = subprocess.Popen(["sleep", "300"])
    err, txt, _, ms = call("Process", {"mode": "kill", "pid": sl.pid})
    time.sleep(0.2)
    rec("Process kill (own sleep)", "PASS" if not err and "Terminated" in txt and sl.poll() is not None else "FAIL", f"{ms}ms {txt}")

    dom = "com.windowsmcp.test"
    e1, t1, _, _ = call("Registry", {"mode": "set", "path": dom, "name": "k", "value": "42", "type": "DWord"})
    e2, t2, _, _ = call("Registry", {"mode": "get", "path": dom, "name": "k"})
    e3, t3, _, _ = call("Registry", {"mode": "list", "path": dom})
    e4, t4, _, _ = call("Registry", {"mode": "delete", "path": dom})
    e5, t5, _, _ = call("Registry", {"mode": "get", "path": "HKCU:\\Software\\X", "name": "y"})
    ok = not (e1 or e2 or e3 or e4) and "= 42" in t2 and e5 and "defaults" in t5
    rec("Registry -> defaults (set/get/list/delete + HKCU message)", "PASS" if ok else "FAIL", f"{t2} | {t5[:80]}")

    err, txt, _, ms = call("Notification", {"title": "mac-mcp-rs test", "message": "Notification tool test", "app_id": "test"})
    rec("Notification", "PASS" if not err else "FAIL", f"{ms}ms {txt}")
    err, txt, _, ms = call("Scrape", {"url": "https://example.com"})
    rec("Scrape (http)", "PASS" if not err and "example" in txt.lower() and "Content:" in txt else "FAIL", f"{ms}ms {txt[:80]}")
    err, txt, _, ms = call("Scrape", {"url": "https://example.com", "use_dom": True})
    rec("Scrape use_dom (no browser focused -> message)", "PASS" if ("No DOM" in txt or "Content" in txt) else "FAIL", f"{ms}ms {txt[:100]}")
    err, txt, _, ms = call("Snapshot", {"use_dom": True})
    rec("Snapshot use_dom", "PASS" if (not err and "document" in txt) or "requires a focused browser" in txt or "Accessibility" in txt else "FAIL", f"{ms}ms {txt[:120] if err else 'tree ok'}")

    print("\nSUMMARY")
    for n, s, d_ in results:
        print(f"{s:16} {n}")
    return 0 if all(s != "FAIL" for _, s, _ in results) else 1


if __name__ == "__main__":
    sys.exit(main())
