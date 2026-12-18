# Models

Short answer: This repo does not train a model. There is no training code, no fine-tuning, and no model weights in the repo. The code calls models that other companies host, or a local model server you set up yourself.

## What the repo does and does not contain

- No trained or fine-tuned model. We checked for fine-tune, LoRA, dataset, gradient, safetensors and gguf. The only hits were unrelated words in UI and test code, plus one path string for the local model.
- No weight files. There are no `.gguf`, `.safetensors`, `.onnx`, `.pt`, `.bin` or `.mlpackage` files, and no file over 1 MB.
- The job of this code is to pick a model, send it the screen and the task, and carry out the actions it asks for. The model does the reasoning. This code does the hands and the safety checks.

Check this yourself: `git ls-files | grep -iE '\.(gguf|safetensors|onnx|pt|bin|mlpackage)$'` should print nothing.

## Providers, as the code wires them

Here is how it works. The model id decides the provider. The rules live in `src/pilot/brain.rs` (`Brain::of`).

| Provider | How it connects | Model id starts with | What you need |
|---|---|---|---|
| OpenAI API | Your own API key, calls the Responses API (`src/pilot/openai/`) | Anything not listed below | An OpenAI API key in your config |
| ChatGPT plan | Through OpenAI's Codex CLI (`src/pilot/codex.rs`). The CLI keeps the sign-in | (Default route) | The Codex CLI, signed in |
| Claude | Runs your Claude Code CLI with stream-json (`src/pilot/claude/`) | `claude-` | The Claude Code CLI, signed in |
| Gemini | Google Antigravity agent over the Agent Client Protocol (`src/pilot/acp/`) | `gemini-` | Antigravity installed |
| Local Holo4 | The llama.cpp `llama-server` on 127.0.0.1 with a random port (`src/pilot/local/`) | `holo` | You need llama.cpp and the model files, set up by hand |

When you connect over MCP, the agent brings its own model (Claude Code, Codex, Gemini CLI, Cursor). This server gives that agent the tools. The tools do not need a model to run, with one exception: an optional Gemini call for the `Look` tool on Windows (`gemini_api_key` in `config.toml`). It is off by default.

## How a model is picked

1. The model id picks the provider (`brain.rs`).
2. The picker (`src/pilot/picker.rs`) picks the effort for each turn. A preference has a model, an effort and a priority: `Balanced`, `Speed` (the default) or `Quality`.
3. In each request, some words raise or lower the effort. Care words such as "carefully", "think hard" and "double check" push effort up. Speed words such as "quickly", "asap" and "make it quick" push it down.
4. When a job is struggling, `harder()` moves effort up one step. The steps are `none`, `minimal`, `low`, `medium`, `high`. It never goes past `high`.
5. `src/pilot/allowance.rs` skips a provider that has run out of usage until its limit resets. A request does not go to a model that cannot answer it.
6. `HistoryStore` in `src/pilot/picker.rs` keeps outcomes and timings in SQLite on macOS. It does not keep user ratings.

The model names the picker knows are in `src/pilot/picker_tables.rs` and `src/pilot/live_catalog.rs`. Those names are what the code asks for. We did not check which names are current with each provider.

## Token savings that exist in code

- Smaller pictures. Screenshots are capped at 1280 px wide and sent as JPEG at quality 75 (`max_image_width` and `jpeg_quality` in config). In the one-PC test in `REPORT.md`, a screenshot was 97 KB as JPEG, against 518 KB as PNG for the Python server.
- Text mode. With `images = false`, `Snapshot` sends a list of UI elements instead of a picture. The installers write this setting.
- `Snapshot` with `diff=true` sends only what changed (`src/ax_diff.rs`).
- `live_view.rs` tells each client what changed since its last look. Small caret moves are counted, not listed.
- `vision_ring.rs` finds changed regions between frames with a pixel diff. It has NEON, AVX2 and scalar code paths (`native/pilot_raster.c`, `native/diff_simd.cpp`).
- Stable element ids (`src/ids.rs`), so the agent does not search the whole screen again.
- No-model commands. `src/pilot/instant.rs` handles one key press, one scroll, one volume step or one music control. `timer.rs` handles timers and reminders. `habit.rs` handles repeat jobs. None of them call a model.
- `src/scrape.rs` keeps a 5-second cache for page reads.
- `src/cdp_pool.rs` reuses DevTools connections to the browser.
- OpenAI calls send a `prompt_cache_key` of `"pilot"` and chain turns with `previous_response_id`. The server can reuse earlier turns.
- The local Holo4 server flags are in `src/pilot/local/flags.rs`. The file calls them measured. We did not re-measure them for this doc.
- Claude prompt caching. We did not find a cache setting for Claude in `src/`. We did not add one to this doc.

## How quality is checked

What exists, and what we ran for this doc (nothing was run for this doc).

- Unit tests. 800 or more test functions are in `src`, `examples` and `tools` (count them with `grep -rE '#\[(tokio::)?test' src examples tools | wc -l`). CI runs `cargo test --lib` and falls back to `cargo test --bins`, with `RUST_TEST_THREADS=1`. See [CONTRIBUTING.md](CONTRIBUTING.md).
- Tool list freeze. `tests/tool_surface.py` checks the live tool list against `baseline/tools_list.json`.
- Parity and speed against the Python `windows-mcp`. `tests/parity.py` and `tests/bench.py`. The numbers in `REPORT.md` came from these on one Windows PC: parity 17 of 22 for the Python server and 22 of 22 for this server (3 runs). These measure server tools, not agent tasks.
- Local model eval. `tools/holo/` runs a simulated desk (`world.rs`). A task is judged by where the desk ends up, not by the clicks. The `screenspot` command runs ScreenSpot-Pro, which it downloads into `~/.cache/pilot-eval/screenspot-pro`. Result files go to `runs/`, which git ignores. No result files are committed.
- Held-out acceptance. `examples/held_out.rs` runs against a live provider and needs your own keys.

Known gaps in the eval setup:

- There are no published accuracy numbers for the local model in this repo.
- `tests/critique_trials.py` mentions `NEON_CRITIQUE.md`. That file is not in the repo.
- No head-to-head task test against any other agent has been run. See [COMPARISON.md](COMPARISON.md).

---

## Local model: in progress, not in this repository

The code can call a local `llama-server`. The model files are not in this repo, and no installer downloads them.
