"""Hub sanity check on spare ports (never the live server, never the live hub).
Starts a plain node and a hub (each with a temp config copied from the live one, overlay off), registers the
node with the hub over /hub/join, then checks: the hub lists 26 tools, every tool has the optional `computer`
argument, `Computers` works, and calls with computer="TestNode" are forwarded and labelled.
Env: WMCP_TEST_PORT (hub, default 8006); the node uses hub port + 1.
"""
import json, os, re, subprocess, sys, tempfile, time, urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(ROOT, "target", "x86_64-pc-windows-gnu", "release", "windows-mcp-rs.exe")
LIVE = os.path.expandvars(r"%USERPROFILE%\.windows-mcp\config.toml")
HUB_PORT = int(os.environ.get("WMCP_TEST_PORT", "8006"))
NODE_PORT = HUB_PORT + 1
HUB_KEY = "hubkey-" + "h" * 24
NODE_KEY = "nodekey-" + "n" * 24
JOIN = "join-" + "j" * 24


def cfg(extra, keys):
    txt = open(LIVE, "r", encoding="utf-8-sig").read()
    # keep only what the test needs from the live config; drop its hub/node/security sections
    txt = re.sub(r"(?ms)^\[(hub|node|security)\].*?(?=^\[|\Z)", "", txt)
    txt = re.sub(r"(?m)^(overlay|public_url)\s*=.*$", "", txt)
    if re.search(r"(?m)^\[rust\]\s*$", txt):
        txt = re.sub(r"(?m)^(\[rust\]\s*)$", r"\1\noverlay = false", txt, count=1)
    else:
        txt += "\n[rust]\noverlay = false\n"
    txt += f'\n[security]\napi_keys = ["{keys}"]\n'
    txt += extra
    d = tempfile.mkdtemp(prefix="wmcp_hub_")
    p = os.path.join(d, "config.toml")
    open(p, "w", encoding="utf-8").write(txt)
    return p


def rpc(port, key, method, params, timeout=60):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    r = urllib.request.Request(f"http://127.0.0.1:{port}/mcp", data=body, headers={"Content-Type": "application/json", "Authorization": "Bearer " + key, "Accept": "application/json, text/event-stream"})
    return json.loads(urllib.request.urlopen(r, timeout=timeout).read())


def wait(port):
    for _ in range(60):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1)
            return
        except Exception:
            time.sleep(0.25)
    raise SystemExit(f"server on {port} did not start")


def main():
    procs = []
    fails = []
    def check(name, ok, info=""):
        print(("[PASS] " if ok else "[FAIL] ") + name + (f" {info}" if info else ""))
        if not ok:
            fails.append(name)
    try:
        node_cfg = cfg("", NODE_KEY)
        hub_cfg = cfg(f'\n[hub]\nname = "TestHub"\njoin_token = "{JOIN}"\n', HUB_KEY)
        flags = dict(stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        procs.append(subprocess.Popen([BIN, "--config", node_cfg, "--port", str(NODE_PORT)], **flags))
        procs.append(subprocess.Popen([BIN, "--config", hub_cfg, "--port", str(HUB_PORT)], **flags))
        wait(NODE_PORT); wait(HUB_PORT)
        # non-hub node
        nt = rpc(NODE_PORT, NODE_KEY, "tools/list", {})["result"]["tools"]
        check("node tools/list = 25", len(nt) == 25, len(nt))
        check("node has no Computers", "Computers" not in {t["name"] for t in nt})
        # register the node with the hub (the hub's own join API)
        body = json.dumps({"token": JOIN, "name": "TestNode", "os": "Windows", "url": f"http://127.0.0.1:{NODE_PORT}", "api_key": NODE_KEY, "aliases": ["tn"]}).encode()
        r = urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{HUB_PORT}/hub/join", data=body, headers={"Content-Type": "application/json"}), timeout=30)
        check("hub accepted join", r.status == 200)
        time.sleep(1)
        ht = rpc(HUB_PORT, HUB_KEY, "tools/list", {})["result"]["tools"]
        names = {t["name"] for t in ht}
        check("hub tools/list = 26", len(ht) == 26, len(ht))
        check("hub has Computers", "Computers" in names)
        missing = [t["name"] for t in ht if t["name"] != "Computers" and "computer" not in t["inputSchema"].get("properties", {})]
        check("every hub tool has `computer`", not missing, missing)
        for n in ("Look", "Browser", "Batch", "SiteMemory"):
            check(f"hub lists {n}", n in names)
        comp = rpc(HUB_PORT, HUB_KEY, "tools/call", {"name": "Computers", "arguments": {}})["result"]
        txt = json.dumps(comp)
        check("Computers lists TestNode", "TestNode" in txt)
        # forwarded calls (read-only tools; no desktop input)
        for tool, args in (("SiteMemory", {"action": "list"}), ("Batch", {"steps": [{"tool": "Wait", "args": {"duration": 0.1}}]}), ("Look", {"question": "x", "file": "does-not-exist.png"})):
            res = rpc(HUB_PORT, HUB_KEY, "tools/call", {"name": tool, "arguments": dict(args, computer="tn")})["result"]
            t = res["content"][0]["text"]
            check(f"forward {tool} -> TestNode", t.startswith("[TestNode]") or "TestNode" in t, t[:90].replace("\n", " "))
        # round-4 parameters must survive the hub's `computer` forwarding
        tid = "hubcheck-" + str(int(time.time()))
        res = rpc(HUB_PORT, HUB_KEY, "tools/call", {"name": "Batch", "arguments": {"computer": "tn", "task_id": tid, "steps": [{"tool": "Wait", "args": {"duration": 0.1}, "idempotency_key": tid + "-k"}]}})["result"]
        t = res["content"][0]["text"]
        check("forward durable Batch (task_id, idempotency_key)", "TestNode" in t and tid in t and not res.get("isError"), t[:120].replace("\n", " "))
        res = rpc(HUB_PORT, HUB_KEY, "tools/call", {"name": "SiteMemory", "arguments": {"computer": "tn", "action": "ledger", "key": tid}})["result"]
        t = res["content"][0]["text"]
        check("forward SiteMemory ledger shows the task on TestNode", tid in t, t[:120].replace("\n", " "))
        res = rpc(HUB_PORT, HUB_KEY, "tools/call", {"name": "Batch", "arguments": {"steps": [{"tool": "Wait", "args": {"duration": 0.1}}]}})["result"]
        check("local Batch on hub labelled TestHub", res["content"][0]["text"].startswith("[TestHub]"), res["content"][0]["text"][:60])
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try: p.wait(timeout=5)
            except Exception: p.kill()
    print("RESULT:", "FAIL " + ", ".join(fails) if fails else "all passed")
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
