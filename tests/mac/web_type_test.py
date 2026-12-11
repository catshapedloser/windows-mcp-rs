"""Regression test: typing into React-style controlled inputs in Chrome (macOS).

    python3 tests/mac/web_type_test.py [http://127.0.0.1:8000]

Starts a SEPARATE Chrome instance (its own temporary profile, so the user's Chrome windows and tabs are
never touched) on tests/web/react_input.html, types an email that used to arrive truncated
("jordanrepairs722@example.com" -> "22@example.com"), and checks both the tool's read-back and the page's
JS state. Runs three ways: background (AXValue), real keyboard, and Chrome DevTools (a second instance
with --remote-debugging-port). Quits its Chrome instances at the end.
"""
import json, os, re, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import mcpclient as m  # noqa: E402

BASE = next((a for a in sys.argv[1:] if a.startswith("http")), "http://127.0.0.1:8000")
PAGE = "file://" + os.path.abspath(os.path.join(HERE, "..", "web", "react_input.html"))
EMAIL = "jordanrepairs722@example.com"
results = []


def rec(name, ok, detail=""):
    results.append((name, ok))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}: {detail[:400]}")


def call(c, name, args):
    res, _ = c.call(name, args)
    r = res.get("result") or {}
    return bool(r.get("isError")), "\n".join(x.get("text", "") for x in r.get("content", []) if x.get("type") == "text")


def label(tree, pattern):
    for line in tree.splitlines():
        if re.search(pattern, line):
            mm = re.search(r"\[id:(\d+)\]", line)
            if mm:
                return int(mm.group(1))
    return None


def start_chrome(port=None):
    prof = tempfile.mkdtemp(prefix="mcp-chrome-test-")
    args = ["open", "-na", "Google Chrome", "--args", f"--user-data-dir={prof}", "--no-first-run",
            "--no-default-browser-check", "--disable-extensions", "--new-window", PAGE]
    if port:
        args.insert(5, f"--remote-debugging-port={port}")
    subprocess.run(args, check=True)
    return prof


def stop_chrome(prof):
    subprocess.run(["pkill", "-f", "--", f"--user-data-dir={prof}"], capture_output=True)
    time.sleep(1.0)
    shutil.rmtree(prof, ignore_errors=True)


def snapshot(c):
    for _ in range(20):
        err, tree = call(c, "Snapshot", {"use_dom": True, "use_vision": False})
        if "MCP React Test" in tree and label(tree, r'"Email"') is not None:
            return tree
        time.sleep(0.5)
    return tree


def page_state(c):
    _, tree = call(c, "Snapshot", {"use_dom": True, "use_vision": False})
    mm = re.search(r'State: (\{[^\n]*?\})', tree.replace('\\"', '"').replace("'", '"'))
    try:
        return json.loads(mm.group(1)) if mm else {}
    except ValueError:
        return {}


def run(c, mode, port=None):
    prof = start_chrome(port)
    try:
        time.sleep(2.5)
        tree = snapshot(c)
        email, name, pw = label(tree, r'"Email"'), label(tree, r'"Full name"'), label(tree, r'"Password"')
        if email is None:
            rec(f"{mode}: test page found", False, tree[:300])
            return
        bg = mode == "background"
        err, txt = call(c, "Type", {"label": email, "text": EMAIL, "clear": True, "background": bg})
        ok = not err and f'Field now contains: "{EMAIL}"' in txt and "WARNING" not in txt
        if mode == "devtools":
            ok = ok and "DevTools" in txt
        rec(f"{mode}: Type email reads back exactly", ok, txt)
        time.sleep(0.4)
        st = page_state(c)
        rec(f"{mode}: page JS state holds the full email", st.get("email") == EMAIL, json.dumps(st))
        err, txt = call(c, "Type", {"label": pw, "text": "s3cret-pass", "clear": True, "background": bg})
        rec(f"{mode}: password read-back shows only the length", not err and "11 characters" in txt and "s3cret" not in txt, txt)
        tree = snapshot(c)
        email, name = label(tree, r'"Email"'), label(tree, r'"Full name"')
        err, txt = call(c, "MultiEdit", {"labels": [[name, "Ana Example"], [email, "second@example.com"]], "background": bg})
        ok = not err and "every field verified" in txt and '"Ana Example"' in txt and '"second@example.com"' in txt
        rec(f"{mode}: MultiEdit reads back every field", ok, txt)
        time.sleep(0.4)
        st = page_state(c)
        rec(f"{mode}: page state after MultiEdit", st.get("name") == "Ana Example" and st.get("email") == "second@example.com", json.dumps(st))
    finally:
        stop_chrome(prof)


def main():
    meta, tok = m.oauth_token(BASE)
    c = m.Client(BASE, tok)
    c.init()
    run(c, "background")
    run(c, "keyboard")
    run(c, "devtools", port=9333)
    fails = [n for n, ok in results if not ok]
    print(f"\n{len(results) - len(fails)}/{len(results)} passed" + (f"; FAILED: {fails}" if fails else ""))
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
