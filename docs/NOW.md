# CircuitPaw Pilot | engineering handoff

16 December 2026, 12:27 UTC. Development and testing stopped at the owner's request. Source candidate 6436 on `circuitpaw/pilot`, based on `f37c555`. No release tag, deployment or permission change accompanies this checkpoint. The test accounts, private history, host records and build artifacts stay outside this public snapshot.

## What is live

* Both installed Mac applications reported build 6434 at handoff. The last physical iPhone build verified earlier was 6433. The current phone version is unknown.
* The internal 6435 iOS upload was accepted for processing. That does not confirm distribution or installation.
* Build 6436 compiled as a signed Mac candidate and iOS Release simulator build. It was never installed on either live Mac or verified on a physical phone. The new recorder has no demonstrated end to end result. Do not tell the owner to start testing yet.

## First priority for the next owner

Make failures observable before any provider or feature work. The installed product has sometimes returned advice, code, a refusal or an answer card instead of taking an action. A connection indicator or a successful model turn cannot establish access to a browser, control or document.

1. Review the 6436 changes in `phone/Shared/Run*.swift`, `phone/Shared/RecentRuns.swift`, `companion/RunEvents.swift`, `companion/RunWindow.swift`, `companion/Desk.swift`, `companion/Controller.swift`, `companion/PhoneBridge.swift`, `phone/PilotRemote/RemoteSession.swift` and `src/pilot/{mod,codex,task_outcome}.rs`. The candidate associates submitted instructions, transcript revisions, receipt timing, provider, context, action attempts and evidence with a run. The intended store uses authenticated encryption and a device local key. The health command omits request and reply text. An empty store cannot establish a successful write.
2. Reconcile the failed workday check. Verify privacy filtering, key access, persistence after relaunch, failure handling and device correlation. Record a normal success and a real failure through the installed UI. Check the target independently. Distinguish answers, verified reads, verified changes, missing proof, blocked work and cancellation. A run must remain diagnosable if no listener or receipt arrives.
3. Give a clear test signal for each verified device and build. Let the owner try varied unseen tasks. Preserve failures. Do not change providers or specialize for the examples first.
4. Trace where the chosen agent loses the requested app or browser context. Inspect native control eligibility, selected window, task context, actual provider tools, listener state, retries and result classification. Check `src/pilot/app_action.rs` (the `permitted_window` filter excludes browsers), `src/pilot/app_action/live.rs`, `src/pilot/context_access.rs`, `src/pilot/places.rs`, `companion/Connections.swift`, `src/pilot/client_setup.rs` and `src/pilot/inbox.rs`. The current Claude launch path hands off to a terminal. Verify a real listener, accepted task and result separately from sign in. The owner's specific failed requests have no reliable historical trace.
5. Preserve the stable MCP contract. Use only approved accounts and test surfaces. Never conflate fixture checks, synthesized audio, simulator actions or scripted workflows with autonomous use of the installed app. Independent verification and a real recording are required for a product demonstration.

## Evidence at the stop

* 6436 Rust suite finished with 623 passed, 4 ignored and 2 filtered. Three companion checks returned 19, 21 and 48 passing checks. The synthetic protocol and isolated agent contract completed. The isolated workday test exited 5 when jq could not parse the scope result. No diagnosis or retest followed.
* 6436 reported enabled with zero records via `--recent-run-health`. No successful and failed pair was read back. No live capture permission requests should be triggered during diagnostics.
* Earlier 6435 tests used a Release phone simulator on a physical Mac. Two direct native presses took 211 and 145 ms. A model driven Preview request failed in 7.61 s, then succeeded in 3.53 s on the revised candidate with an independent window check. These measure distinct paths. Paced synthetic speech produced 135 finals and 89 exact matches over 675 s. Live phone and Mac dictation, roaming, general reliability and performance against Skydive remain unproven.

Private checkpoint history ends at `docs/archive/NOW-2026-12-16-1226.md` in the originating workspace only. The owner has a separate requirements and recovery handoff.
