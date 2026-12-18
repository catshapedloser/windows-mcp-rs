# Comparison with Skydive

Skydive is OpenAI's computer use feature in the ChatGPT desktop app for macOS. It is a product. This repo is a local server and a Mac app that let an agent use a computer over MCP.

We have not run a task test against Skydive. There is no speed or accuracy comparison in this doc, because we have no numbers for it. The numbers we do have are about our server against the old Python server, and they are listed below with that caveat.

## How to read this

- Every claim about Skydive has the page it came from and the date we read it. The pages can change. Check them again before you publish anything from this doc.
- Every claim about this repo has the file it came from.
- "Not stated" means the page we read does not say it. It does not mean the feature is missing.

## What OpenAI says about Skydive

Everything here was read on 2026-12-18. These are paraphrases, not quotes.

- Runs in the ChatGPT desktop app for macOS only today. Windows is "soon", with no date. Source: https://openai.com/index/meet-skydive/ and https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- Needs macOS 26 or later. The chip type is not stated. Source: https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- Asks for Screen Recording so it can see the screen, Accessibility (or "Device Control and Data Access") for clicks and typing, and Microphone (optional). Source: https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- Stop options: an on-screen stop button, double Esc within one second, and the same keyboard shortcut. Source: https://openai.com/index/meet-skydive/. Read 2026-12-18.
- User input takes priority over the agent. Mouse movement or typing can pause it. It also auto-pauses at 50% or more of the 5-hour or weekly allowance. Source: https://openai.com/index/meet-skydive/ and https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- Asks for review before it sends a message or permanently deletes files. Source: https://openai.com/index/meet-skydive/. Read 2026-12-18.
- The overlay can show text, drawings and annotations. Source: https://openai.com/index/meet-skydive/. Read 2026-12-18.
- It streams live video of the whole desktop and audio to the model. The page says images, video and audio are "never stored or retained", but a transcript, text summary and action record may be kept if a safety check flags a concern. Source: https://openai.com/index/meet-skydive/. Read 2026-12-18.
- The help page says "we do not retain any video or audio data from the Skydive app" and "we do not train on any data from the Skydive app." Chats opened in ChatGPT or Codex follow the normal training settings. Source: https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- The safety page says it is powered by GPT-6.1 Terra (the launch page says the GPT-6 model family). The safety page also describes a real-time monitor that can stop a flagged response or action. Source: https://deploymentsafety.openai.com/gpt-6-1-terra/skydive and https://openai.com/index/meet-skydive/. Read 2026-12-18.
- Speed claims: "over 10x faster" than existing computer use (the basis is not defined), and "17x faster" (Default) and "26x faster" (Fastest) against GPT-6.1 Terra on its Fast tier. The page says these measure how fast the model sees new information and clicks. Source: https://openai.com/index/meet-skydive/ and https://deploymentsafety.openai.com/gpt-6-1-terra/skydive. Read 2026-12-18.
- OSWorld 2.1 (the name on the page): about 2 minutes per task against 11 minutes, "over 5x", with accuracy called "similar". The page also gives a median human time of 1.6 hours per task. Source: https://openai.com/index/meet-skydive/. Read 2026-12-18.
- Plans, as the help page gives them: not included with Plus or Business Standard. Pro 100, 200 and 500 include it outside the EEA, UK and Switzerland. A Business Premium seat can use it everywhere. "Fastest" uses allowance faster and is only on Pro 500. Source: https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.
- Usage is billed in credits per second. The page gives 50 credits per minute at Default. Source: https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac. Read 2026-12-18.

Not stated on the pages we read: task count, success rate, hardware, which model tier the OSWorld run used, what "10x" is measured against, whether it works with MCP or other agents, phone control, where processing happens, the monitor's logs, and whether any source code is public. Sources: https://openai.com/index/meet-skydive/, https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac, https://deploymentsafety.openai.com/gpt-6-1-terra/skydive. Read 2026-12-18.

## What this repo does (checkable from files)

- Platforms: Windows 10 and 11 (x64) with the fullest backend. On macOS, the target is Apple silicon, with the server and the CircuitPaw Pilot app. Linux on X11, with stubs for some tools. See [ARCHITECTURE.md](ARCHITECTURE.md) and the Linux notes in the [README](../README.md). Files: `src/uia.rs`, `src/mac/`, `src/linux/`.
- Any MCP client with an API key can connect: Claude Code, Codex, Gemini CLI, Cursor, Claude Desktop. File: `AGENTS.md`, `src/oauth.rs` (`check_bearer`).
- Model choice: OpenAI API key, the ChatGPT plan through the Codex CLI, Claude through the Claude Code CLI, Gemini through Antigravity, and a local Holo4 path. File: `src/pilot/brain.rs`. See [MODELS.md](MODELS.md).
- Phone control: Pilot Hands drives an iPhone from a Mac. It needs Xcode and developer signing. Files: `src/ios/mod.rs`, `phone/`. Not run for this doc.
- Source code is in this repo. There is no LICENSE file yet, so the terms of reuse are not set.
- Stop controls: the `/ui` page has Pause and Stop (`src/ui.rs`, `src/control.rs`). The Windows overlay has a Pause and Stop bar (`src/overlay.rs`). On macOS, double Esc and Ctrl+Space work (`src/interrupt.rs`). The Mac app has voice kill phrases (`companion/KillSwitch.swift`).
- Real input pauses automation. On macOS, the agent's own events carry a tag so the monitor can tell them from the user's (`src/interrupt.rs`).
- The model does not have to be in the cloud. The local path calls a `llama-server` on 127.0.0.1. The model files are not in the repo, and this doc did not run it.

## What we measured, and what it does not show

Source: `REPORT.md` in this repo, dated 2026-12-11. Method: the Python `windows-mcp` 0.8.5 against `windows-mcp-rs` on one Windows PC, median of 5 runs for timings. The screenshot row compares a PNG from the Python server with a JPEG at quality 75 from this server, so it is not the same image.

| Measure | Python server | This server |
|---|---|---|
| Cold start | 13,086 ms | 1,670 ms |
| Resident memory | 182 MB | 94 MB (53 MB idle) |
| Snapshot | 6,474 ms | 158 ms |
| Parity suite (`tests/parity.py`, 3 runs) | 17 of 22 | 22 of 22 |

These numbers say our server is faster than the Python server on those tool calls, on one machine. They do not compare us with Skydive. They do not measure how fast an agent finishes a task, and they do not measure accuracy on tasks.

## Where we are stronger (checkable only)

- Platforms. The repo has Windows, macOS and Linux code. OpenAI's pages say Skydive is macOS only today, with Windows "soon".
- MCP. Any MCP client can connect with a key. The Skydive pages we read do not mention MCP.
- Model choice. We ship four providers and a local path. OpenAI's safety page says Skydive is powered by GPT-6.1 Terra.
- Source. The code is in this repo. The Skydive pages do not say its code is public.
- Phone control. The repo has it in code. The Skydive pages do not mention phones.

## Where they are ahead or unknown

- Install. Skydive is an app inside an app people already have. Our Mac path is a shell script plus Tailscale, and the Mac app is built from source with `scripts/package-pilot.sh`. `.github/workflows/release.yml` builds the three server binaries, not the app. That is more steps.
- Speed. OpenAI reports 10x or more, 17x, 26x, and about 2 minutes against 11 on OSWorld 2.1. We have no agent-task speed numbers at all. The basis of the claims is not all stated.
- Accuracy. OpenAI says "similar" on OSWorld 2.1. We have no task accuracy numbers. The local model eval in `tools/holo/` has no committed results.
- Safety. OpenAI published an appendix with a real-time monitor and test numbers. Our safety gate is off by default (`[safety]` in `config.toml`), and we have no published monitor test.
- Data retention. OpenAI says it does not keep video or audio from the app. Our retention depends on the provider you pick and your settings. We have a zero-retention mode in `src/privacy.rs`, but we have not tested what it keeps.
- Reach. Skydive ships inside the ChatGPT app. This repo has no user numbers at all, so there is nothing to compare.
- Windows. OpenAI has not shipped it. Our Windows code exists and was not run for this doc.
- Unknown on both sides: task success rates, how often the monitor stops a real task, and how each product behaves when a user types during a run.
