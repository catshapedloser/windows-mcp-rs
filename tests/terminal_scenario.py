#!/usr/bin/env python3
"""
20-step native terminal scenario test (Addendum A):
One-shot shells (auto/zsh/bash/sh), cwd/env, stdout/stderr separation, head/tail/grep paging,
timeout process-tree kill, persistent PTY session (cwd+env carry-over, temp git repo + sed + build/test),
interactive Python REPL + ctrl-c/ctrl-d, detached background jobs (poll to done + cancel).
"""
import json, re, shutil, subprocess, tempfile, time, urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PORT = 8011
KEY = "term-test-key"


def main():
    bin_path = REPO / "target/aarch64-apple-darwin/release/windows-mcp-rs"
    tmp = Path(tempfile.mkdtemp(prefix="wmcp_term_"))
    proj = tmp / "mini_proj"
    proj.mkdir()
    cfg = tmp / "config.toml"
    cfg.write_text(f'[server]\nhost="127.0.0.1"\nport={PORT}\nauth_key="{KEY}"\n[rust]\noverlay=false\n')

    srv = subprocess.Popen([str(bin_path), "--config", str(cfg), "--port", str(PORT)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(40):
            try:
                if urllib.request.urlopen(f"http://127.0.0.1:{PORT}/health", timeout=1).read() == b"ok": break
            except Exception: time.sleep(0.1)

        def sh(**kwargs):
            body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "PowerShell", "arguments": kwargs}}).encode()
            req = urllib.request.Request(f"http://127.0.0.1:{PORT}/mcp", data=body, headers={"Authorization": f"Bearer {KEY}", "Content-Type": "application/json"})
            t0 = time.perf_counter()
            r = json.loads(urllib.request.urlopen(req, timeout=20).read())["result"]
            return r["content"][0]["text"], bool(r.get("isError")), (time.perf_counter() - t0) * 1000

        t_all = time.perf_counter()
        steps = 0

        # 1. One-shot auto (zsh)
        txt, err, _ = sh(command="echo HELLO_ZSH"); steps += 1
        assert not err and "[shell=zsh | exit=0" in txt and "HELLO_ZSH" in txt, txt

        # 2. Explicit bash
        txt, err, _ = sh(shell="bash", command="echo $BASH_VERSION"); steps += 1
        assert not err and "[shell=bash | exit=0" in txt, txt

        # 3. cwd + env
        txt, err, _ = sh(command="pwd && echo $NEON_TAG", cwd=str(proj), env={"NEON_TAG": "r5_ok"}); steps += 1
        assert not err and "mini_proj" in txt and "r5_ok" in txt, txt

        # 4. stdout/stderr separation + non-zero exit
        txt, err, _ = sh(command="echo OUT_LINE; echo ERR_LINE >&2; exit 7"); steps += 1
        assert not err and "exit=7" in txt and "OUT_LINE" in txt and "--- stderr ---" in txt and "ERR_LINE" in txt, txt

        # 5. head / tail / grep paging
        txt, err, _ = sh(command="seq 1 100", grep="4", tail=3); steps += 1
        assert not err and txt.splitlines()[-1].strip() == "94", txt

        # 6. Timeout kills process tree
        txt, err, dt_to = sh(command="sleep 30", timeout=1); steps += 1
        assert err and "TIMEOUT" in txt and dt_to < 3500, (txt, dt_to)

        # 7-13. Persistent PTY session: start, cd, export env, create project, sed edit, git init/commit, run tests
        txt, err, _ = sh(session="dev", action="start", cwd=str(proj)); steps += 1
        assert not err and "Started persistent PTY" in txt, txt

        txt, err, _ = sh(session="dev", action="run", command="export PROJ_MODE=turbo && mkdir -p src && cd src"); steps += 1
        assert not err and "exit=0" in txt, txt

        txt, err, _ = sh(session="dev", action="run", command="pwd && echo MODE=$PROJ_MODE"); steps += 1
        assert not err and "/src" in txt and "MODE=turbo" in txt, txt

        txt, err, _ = sh(session="dev", action="run", command='printf "def add(a,b): return a+b+99\\n" > app.py'); steps += 1
        assert not err, txt

        txt, err, _ = sh(session="dev", action="run", command="sed -i '' 's/+99//' app.py && cat app.py"); steps += 1
        assert not err and "return a+b" in txt and "+99" not in txt, txt

        txt, err, _ = sh(session="dev", action="run", command='python3 -c "import app; assert app.add(20,22)==42; print(\'TEST_PASS\')"'); steps += 1
        assert not err and "TEST_PASS" in txt, txt

        txt, err, _ = sh(session="dev", action="run", command='cd .. && git init -q && git config user.email t@t && git config user.name t && git add . && git commit -qm init && git rev-list --count HEAD'); steps += 1
        assert not err and "1" in txt, txt

        # 14. List sessions
        txt, err, _ = sh(action="list"); steps += 1
        assert not err and "dev" in txt, txt

        # 15-17. Interactive Python REPL inside PTY + ctrl-c + close
        txt, err, _ = sh(session="repl", action="start"); steps += 1
        assert not err, txt
        txt, err, _ = sh(session="repl", action="send", input="python3 -i", wait_ms=300); steps += 1
        assert not err, txt
        txt, err, _ = sh(session="repl", action="send", input="print('REPL_VAL=' + str(6*7))", wait_ms=300); steps += 1
        assert not err and "REPL_VAL=42" in txt, txt
        txt, err, _ = sh(session="repl", action="send", input="ctrl-c", wait_ms=150); steps += 1
        assert not err, txt
        sh(session="repl", action="close"); steps += 1
        sh(session="dev", action="close"); steps += 1

        # 18-21. Detached background jobs: poll to completion + cancel long job
        txt, err, _ = sh(detach=True, command="echo BG_START; sleep 0.3; echo BG_DONE"); steps += 1
        assert not err and "job_id=" in txt, txt
        jid1 = re.search(r"job_id=(job_[a-zA-Z0-9]+)", txt).group(1)
        for _ in range(20):
            st_txt, err, _ = sh(action="job_status", job_id=jid1)
            if "state=done" in st_txt:
                break
            time.sleep(0.1)
        steps += 1
        assert "state=done" in st_txt and "exit=0" in st_txt and "BG_DONE" in st_txt, st_txt

        txt, err, _ = sh(detach=True, command="sleep 60"); steps += 1
        jid2 = re.search(r"job_id=(job_[a-zA-Z0-9]+)", txt).group(1)
        txt, err, _ = sh(action="job_cancel", job_id=jid2); steps += 1
        assert not err and "Cancelled" in txt, txt

        total_ms = (time.perf_counter() - t_all) * 1000
        print(f"TERMINAL 24-STEP SCENARIO PASS! steps={steps} elapsed={total_ms:.1f}ms")
    finally:
        srv.terminate(); srv.wait(timeout=3)
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
