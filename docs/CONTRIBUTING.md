# Contributing

Thanks for looking. Read [ARCHITECTURE.md](ARCHITECTURE.md) first. It shows where things live.

## What you need

- Rust, from https://rustup.rs. The crate uses edition 2021.
- A C and C++ compiler. `build.rs` builds `native/*.c` and `native/*.cpp` on every OS, through the `cc` crate. On macOS it also builds the Objective-C files in `native/`.
- Linux only, for the X11 backend: `sudo apt-get install -y xdotool wmctrl x11-utils build-essential`. `xdotool` does input, `wmctrl` lists windows, and `xprop` (from `x11-utils`) is used by the backend. The backend also has fallbacks (`ydotool`, `wtype`, `grim`, `import`, `scrot`) that you only need for those paths.
- Mac only, for the Mac app: Apple silicon, the macOS 26 SDK, and `swiftc`. See `scripts/package-pilot.sh`.
- Python 3 for the scripts in `tests/`. They use only the standard library, plus `tests/mcpclient.py`.

## Build

```bash
cargo build --release
```

This builds for the machine you are on. The binary is `target/release/windows-mcp-rs` (`.exe` on Windows).

The Windows build the tests look for is a cross build:

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

`tests/tool_surface.py` expects `target/x86_64-pc-windows-gnu/release/windows-mcp-rs.exe`, so on macOS or Linux you need this build to run it. We did not run these commands for this doc.

## Checks CI runs

These come from `.github/workflows/ci.yml` and `scripts/`.

```bash
RUSTFLAGS="-D warnings" cargo check --tests
RUST_TEST_THREADS=1 cargo test --lib || RUST_TEST_THREADS=1 cargo test --bins
cargo build --release
scripts/check_tri_os.sh      # host check, then cross checks for the targets you have installed
python3 scripts/ship.py      # cargo test, then cargo build --release, prints "Preflight OK"
```

Notes:

- `scripts/check_tri_os.sh` runs the cross checks with `|| true`. A failed cross check does not stop the script. Read its output.
- The `windows-desktop` CI job runs `tests/windows_live.ps1` on `windows-latest`. It is a scripted Notepad test, not a model-driven one.

## The tool list is frozen

The server exposes a fixed list of tools. A tool name change breaks the permissions people have already set in their agents (`tests/tool_surface.py` says a changed name resets Gemini permissions).

- Do not add, remove or rename a top-level tool in a normal change. Add a feature as an optional argument or an `action` value on an existing tool.
- `tests/tool_surface.py` fails if the live list differs from `baseline/tools_list.json`. It sets its own server, on `WMCP_TEST_PORT` (default 8005).
- A deliberate tool change needs `ALLOW_TOOL_CHANGE=1` and a note to users, so they can approve the new tools again.

## Test scripts that need a running server

Start a server, then point the script at it.

```bash
python3 tests/parity.py http://127.0.0.1:8000        # parity with the Python windows-mcp
python3 tests/bench.py http://127.0.0.1:8000 out.json # timings, writes JSON
python3 tests/tool_surface.py                         # starts its own server; needs the Windows build above
```

`tests/public_check.py` checks the live OAuth well-known endpoints. `tests/mac/` has Swift proofs for macOS. Read the header of each file before you run it, because some need a signed-in desktop.

## Examples

```bash
cargo run --example protocol_lab   # plays both sides of the CLI protocol, no live provider
```

- `examples/places_lab.rs` checks the macOS UI protocol. It needs a Mac.
- `examples/held_out.rs` runs against a live provider. It needs your own keys in your own environment. Never commit them.
- `examples/score.rs` scores a synthetic endurance corpus.

## Local model eval

```bash
cd tools/holo
cargo run --release --offline -- run --label base
cargo run --release --offline -- screenspot --label base --limit 200
```

The `screenspot` command downloads ScreenSpot-Pro into `~/.cache/pilot-eval/screenspot-pro`, so it needs network access. `tools/holo` is its own Cargo workspace. It is not part of the app build. `runs/` is ignored by git, so keep results out of commits unless they are reviewed.

## Before you open a pull request

- `cargo check --tests` and `cargo test --lib` pass with `RUST_TEST_THREADS=1`.
- The tool list still matches `baseline/tools_list.json`.
- No keys, tokens, personal names, emails, IP addresses or device names in code, docs or logs. Use `<key>`, `<hub>`, `<mac>` and `<pc>` as placeholders.
- Docs match the code. If you change a flag or a path, change the doc in the same pull request.

## Known gaps

- There is no LICENSE file yet. Until one is added, the terms of reuse are not set.
- `SETUP.md` and `dist/SETUP.md` still describe the older Gemini-first setup. This doc did not change them.
- Some `src/` files and old logs still use dash characters. We left those alone for this doc.
