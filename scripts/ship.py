#!/usr/bin/env python3
"""One-command preflight verifier for windows-mcp-rs releases."""
import subprocess, sys

def run(cmd):
    print(f"+ {' '.join(cmd)}")
    r = subprocess.run(cmd)
    if r.returncode != 0:
        sys.exit(r.returncode)

if __name__ == "__main__":
    run(["cargo", "test"])
    run(["cargo", "build", "--release"])
    print("Preflight OK: tests + release build passed with zero errors.")
