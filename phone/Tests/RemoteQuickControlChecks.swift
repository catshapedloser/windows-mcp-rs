// Offline UF-17 / UF-18 / UF-20 / UF-13 / UF-22 protocol & sequencer checks.
//   swiftc -swift-version 5 -parse-as-library phone/Shared/RemoteQuickControl.swift phone/Shared/PilotLink.swift phone/Shared/Conversation.swift phone/Shared/RemoteModels.swift phone/Shared/ActionFocus.swift phone/Shared/ViewSound.swift phone/Shared/VideoPacket.swift phone/Tests/RemoteQuickControlChecks.swift -o /tmp/rqc && /tmp/rqc
import Foundation

@main struct RemoteQuickControlChecks {
    static var failures = 0
    static func check(_ ok: Bool, _ what: String) {
        if !ok {
            failures += 1
            print("FAILED: \(what)")
        }
    }

    static func main() throws {
        let seq = RemoteQuickSequencer(deviceID: "iphone duo\n\t#1", sessionEpoch: 2)
        let stopPkt = seq.build(.stop, nowMs: 1_700_000_000_000)
        check(stopPkt != nil, "stop always builds")
        check(stopPkt?.command == "stop", "stop command string")
        check(stopPkt?.cmdSeq == 1, "first seq is 1")
        check(stopPkt?.sessionEpoch == 2, "epoch preserved")
        check(stopPkt?.deviceID == "iphoneduo#1", "exact sanitized device id")

        // Monotonic sequencing
        let pausePkt = seq.build(.pause, nowMs: 1_700_000_000_100)
        let resumePkt = seq.build(.resume, nowMs: 1_700_000_000_200)
        let undoPkt = seq.build(.undo, nowMs: 1_700_000_000_300)
        check(pausePkt?.cmdSeq == 2 && resumePkt?.cmdSeq == 3 && undoPkt?.cmdSeq == 4, "monotonic cmd_seq")

        // QuickSteer sanitization & control-char rejection
        check(seq.build(.quickSteer("   \t  "), nowMs: 1000) == nil, "empty/whitespace steer fails closed")
        check(seq.build(.quickSteer("click\u{07}save"), nowMs: 1000) == nil, "control char steer fails closed")
        let longSteer = String(repeating: "a", count: 220)
        let steerPkt = seq.build(.quickSteer("  change   18   to   12  "), nowMs: 1_700_000_000_400)
        check(steerPkt?.command == "quick_steer" && steerPkt?.steerText == "change 18 to 12", "steer whitespace normalized")
        let clampedPkt = seq.build(.quickSteer(longSteer), nowMs: 1_700_000_000_500)
        check(clampedPkt?.steerText?.count == 160, "steer clamped to 160 chars")

        // Constraint injection (UF-22)
        let rulePkt = seq.build(.injectConstraint("Do not click Send"), nowMs: 1_700_000_000_600)
        check(rulePkt?.command == "quick_steer" && rulePkt?.steerText == "Constraint: Do not click Send", "constraint prefix applied")

        // ConfirmCountdown fail-closed checks
        check(seq.build(.confirmCountdown(holdID: 0), nowMs: 1_700_000_000_700) == nil, "zero hold_id fails closed")
        check(seq.build(.confirmCountdown(holdID: 42), nowMs: 0) == nil, "zero sent_ms fails closed")
        let confirmPkt = seq.build(.confirmCountdown(holdID: 42), nowMs: 1_700_000_000_700)
        check(confirmPkt?.command == "confirm_countdown" && confirmPkt?.holdID == 42 && confirmPkt?.sentMs == 1_700_000_000_700, "valid confirm_countdown packet")

        // Epoch advance resets seq back to 1
        check(!seq.syncEpoch(2), "same epoch ignored")
        check(!seq.syncEpoch(1), "lower epoch ignored")
        check(seq.syncEpoch(5), "higher epoch accepted")
        let afterEpoch = seq.build(.pause, nowMs: 1_700_000_000_800)
        check(afterEpoch?.sessionEpoch == 5 && afterEpoch?.cmdSeq == 1, "seq resets on epoch advance")

        // Wire JSON key parity with Rust POST /ui/phone-command
        let encoder = JSONEncoder()
        let encoded = try encoder.encode(confirmPkt!)
        check(encoded.count <= LinkPacket.quickCommand.maxLength, "packet fits LinkPacket.quickCommand maxLength")
        let obj = try JSONSerialization.jsonObject(with: encoded) as? [String: Any]
        check(obj?["device_id"] as? String == "iphoneduo#1", "json device_id key")
        check((obj?["session_epoch"] as? NSNumber)?.uint64Value == 2, "json session_epoch key")
        check((obj?["cmd_seq"] as? NSNumber)?.uint64Value == 8, "json cmd_seq key")
        check((obj?["sent_ms"] as? NSNumber)?.uint64Value == 1_700_000_000_700, "json sent_ms key")
        check((obj?["hold_id"] as? NSNumber)?.uint64Value == 42, "json hold_id key")
        check(obj?["command"] as? String == "confirm_countdown", "json command key")

        // Direct Hub URLRequest construction
        let req = try RemoteHubCommandClient.makeRequest(
            baseURL: URL(string: "http://127.0.0.1:8000")!,
            bearerToken: "test-token",
            packet: confirmPkt!
        )
        check(req.url?.path == "/ui/phone-command", "hub endpoint path")
        check(req.httpMethod == "POST", "hub HTTP method")
        check(req.value(forHTTPHeaderField: "Authorization") == "Bearer test-token", "hub bearer auth header")

        // Backward-compatible RemoteStatus decode (legacy Mac without new fields)
        let legacyJSON = """
        {"device":"Mini","state":"Pilot tasks","activity":"Ready","note":"","prompt":"","reply":"","canSave":false,"canShorten":false,"tasksOnly":true,"model":"","canDirect":true,"canControl":false,"aspect":1.6,"quality":"ok","media":false,"agents":[],"models":[]}
        """
        let legacy = try JSONDecoder().decode(RemoteStatus.self, from: Data(legacyJSON.utf8))
        check(legacy.device == "Mini" && legacy.sessionEpoch == nil && legacy.fleetNodes == nil && legacy.privacyRedactions == nil, "legacy RemoteStatus decodes cleanly")

        // Modern RemoteStatus roundtrip (with UF-17/18/20/13/22 fields)
        var modern = legacy
        modern.sessionEpoch = 5
        modern.activeHoldID = 9
        modern.holdUntilMs = 1_700_000_005_000
        modern.holdSummary = "Send email"
        modern.goalID = "g-1"
        modern.goalTitle = "Organize desktop"
        modern.goalStep = 2
        modern.goalTotal = 4
        modern.goalState = "running"
        modern.goalConstraints = ["Keep Downloads untouched"]
        modern.recentGoals = [RemoteGoalReceipt(goalID: "g-0", label: "Check disk", badge: "Done", canZeroTokenReplay: true)]
        modern.fleetNodes = [
            RemoteFleetNode(name: "Mac mini", os: "macOS", grade: "healthy", version: "0.82.0", latencyMs: 4),
            RemoteFleetNode(name: "Windows", os: "Windows", grade: "offline", version: "0.81.0", latencyMs: nil, fixHint: "update-windows.ps1")
        ]
        modern.privacyRedactions = 3
        modern.privacyZeroRetention = true
        modern.efficiencyBadge = "84% local"
        modern.localModels = [
            RemoteLocalModel(
                key: "holo-pilot-4b-v2",
                badgeLine: "Holo-Pilot-4B v2.5 (Zero-Harm) (29/37 | 80% | 3.4 GB)",
                selectable: true,
                isActive: true,
                blockReason: nil,
                integrityVerified: true,
                provenanceStatus: "verified_sha256"
            ),
            RemoteLocalModel(
                key: "tampered-model",
                badgeLine: "Tampered GGUF",
                selectable: false,
                isActive: false,
                blockReason: "SHA-256 mismatch",
                integrityVerified: false,
                provenanceStatus: "checksum_mismatch"
            )
        ]
        modern.activeLocalModelKey = "holo-pilot-4b-v2"
        modern.localFellBackFromPin = false
        modern.localSavingsPill = "7d: 88% local | 42.5k tok saved"
        modern.efficiencySummary = RemoteEfficiencySummary(
            savingsPill: "7d: 88% local | 42.5k tok saved",
            weeklyBadge: "7d: 88% local | 42.5k tok saved",
            localFreeTurns: 22,
            totalTurns: 25,
            localFreePct: 88,
            totalTokensSaved: 42_500,
            zeroTokenReplays: 4,
            activeModelDisplay: "Holo-Pilot-4B"
        )
        let modernBytes = try encoder.encode(modern)
        let decoded = try JSONDecoder().decode(RemoteStatus.self, from: modernBytes)
        check(decoded.sessionEpoch == 5 && decoded.activeHoldID == 9 && decoded.fleetNodes?.count == 2 && decoded.privacyRedactions == 3 && decoded.privacyZeroRetention == true && decoded.goalConstraints == ["Keep Downloads untouched"] && decoded.recentGoals?.count == 1, "modern RemoteStatus roundtrips cleanly")
        check(decoded.localModels?.count == 2 && decoded.activeLocalModelKey == "holo-pilot-4b-v2" && decoded.efficiencySummary?.totalTokensSaved == 42_500 && decoded.localSavingsPill == "7d: 88% local | 42.5k tok saved", "RemoteStatus local models & efficiency roundtrip cleanly")

        // Compact ack decode
        let ack = try JSONDecoder().decode(RemoteQuickAck.self, from: Data("{\"ok\":true,\"seq\":8,\"status\":\"countdown_confirmed\"}".utf8))
        check(ack.ok && ack.seq == 8 && ack.status == "countdown_confirmed", "RemoteQuickAck decodes cleanly")

        // End-to-end roundtrip: RemoteQuickSequencer -> JSON -> PhoneRemoteCommandGuard -> RemoteQuickAck
        var guardGate = PhoneRemoteCommandGuard(sessionEpoch: 5)
        let phoneSeq = RemoteQuickSequencer(deviceID: "iphone-duo", sessionEpoch: 5)
        func sendThroughWire(_ pkt: RemoteQuickCommand, nowMs: UInt64) throws -> (PhoneRemoteCommandGuard.Outcome, RemoteQuickAck) {
            let wireBytes = try encoder.encode(pkt)
            check(wireBytes.count <= LinkPacket.quickCommand.maxLength, "wire quickCommand <= 512 B")
            let decodedPkt = try JSONDecoder().decode(RemoteQuickCommand.self, from: wireBytes)
            let outcome = guardGate.process(
                deviceID: decodedPkt.deviceID,
                sessionEpoch: decodedPkt.sessionEpoch,
                cmdSeq: decodedPkt.cmdSeq,
                sentMs: decodedPkt.sentMs,
                command: decodedPkt.command,
                steerText: decodedPkt.steerText,
                holdID: decodedPkt.holdID,
                nowMs: nowMs
            )
            let ackStr: String
            switch outcome {
            case .executeImmediateStop(let a): ackStr = a
            case .execute(_, _, _, let a): ackStr = a
            case .reject(_, let a): ackStr = a
            }
            check(ackStr.utf8.count <= LinkPacket.quickAck.maxLength, "wire quickAck <= 256 B")
            let parsedAck = try JSONDecoder().decode(RemoteQuickAck.self, from: Data(ackStr.utf8))
            return (outcome, parsedAck)
        }

        let t0: UInt64 = 1_750_000_000_000
        let p1 = phoneSeq.build(.pause, nowMs: t0)!
        let (_, a1) = try sendThroughWire(p1, nowMs: t0 + 15)
        check(a1.ok && a1.seq == 1 && a1.status == "paused", "E2E pause accepted")
        let (_, a1Replay) = try sendThroughWire(p1, nowMs: t0 + 20)
        check(!a1Replay.ok && a1Replay.status == "duplicate_or_replayed_seq", "E2E replay rejected")

        let p2 = phoneSeq.build(.injectConstraint("Keep Downloads untouched"), nowMs: t0 + 30)!
        let (o2, a2) = try sendThroughWire(p2, nowMs: t0 + 40)
        check(a2.ok && a2.status == "steer_queued", "E2E constraint steer accepted")
        if case .execute(let cmd, let steer, _, _) = o2 {
            check(cmd == "quick_steer" && steer == "Constraint: Keep Downloads untouched", "E2E steer payload exact")
        } else {
            check(false, "E2E constraint expected execute")
        }

        // Countdown confirm fail-closed on stale packet (>5000 ms), then fresh succeeds
        guardGate.setActiveHold(77)
        let pConfirmStale = phoneSeq.build(.confirmCountdown(holdID: 77), nowMs: t0 + 50)!
        let (_, aConfirmStale) = try sendThroughWire(pConfirmStale, nowMs: t0 + 6_500)
        check(!aConfirmStale.ok && aConfirmStale.status == "confirm_packet_expired_or_skewed", "E2E stale confirm rejected")
        let pConfirmFresh = phoneSeq.build(.confirmCountdown(holdID: 77), nowMs: t0 + 6_510)!
        let (_, aConfirmFresh) = try sendThroughWire(pConfirmFresh, nowMs: t0 + 6_540)
        check(aConfirmFresh.ok && aConfirmFresh.status == "countdown_confirmed", "E2E fresh confirm accepted")

        // Emergency Stop pierces at 0 ms even with stale epoch AND replayed seq!
        let staleStop = RemoteQuickCommand(deviceID: "iphone-duo", sessionEpoch: 1, cmdSeq: 1, sentMs: 0, command: "stop")
        let (oStop, aStop) = try sendThroughWire(staleStop, nowMs: t0 + 7_000)
        if case .executeImmediateStop = oStop {
            check(aStop.ok && aStop.status == "stopped", "E2E emergency stop pierces stale epoch + replayed seq")
        } else {
            check(false, "E2E emergency stop must execute immediately")
        }

        // Local model selection via UF-17 quickCommand (Auto + verified key + invalid key fail-closed)
        check(phoneSeq.build(.selectLocalModel("bad key with spaces"), nowMs: t0 + 7_100) == nil, "invalid local model key rejected by sequencer")
        let pLocal = phoneSeq.build(.selectLocalModel("holo-pilot-4b-v2"), nowMs: t0 + 7_110)!
        let (oLocal, aLocal) = try sendThroughWire(pLocal, nowMs: t0 + 7_120)
        check(aLocal.ok && aLocal.status == "local_model_selected", "E2E valid local model select accepted")
        if case .execute(let cmd, let steer, _, _) = oLocal {
            check(cmd == "select_local_model" && steer == "holo-pilot-4b-v2", "E2E local model key preserved")
        } else {
            check(false, "E2E select_local_model expected execute")
        }
        let pAuto = phoneSeq.build(.selectLocalModel(""), nowMs: t0 + 7_130)!
        let (_, aAuto) = try sendThroughWire(pAuto, nowMs: t0 + 7_140)
        check(aAuto.ok && aAuto.status == "local_model_selected", "E2E empty key (Auto) accepted")
        let badLocalWire = RemoteQuickCommand(deviceID: "iphone-duo", sessionEpoch: 5, cmdSeq: 99, sentMs: t0 + 7_150, command: "select_local_model", steerText: "../escape")
        let (_, aBadLocal) = try sendThroughWire(badLocalWire, nowMs: t0 + 7_160)
        check(!aBadLocal.ok && aBadLocal.status == "invalid_local_model_key", "E2E path-traversal local key rejected")

        // Verbatim Rust GET /ui/local-models parser check
        let localModelsJSON = """
        {
          "active_key": "holo-pilot-4b-v2",
          "fell_back_from_pin": false,
          "savings_pill": "Local Holo: 18/20 free (31k tok saved)",
          "cards": [
            {
              "key": "holo-pilot-4b-v2",
              "badge_line": "Holo-Pilot-4B v2.5 (Zero-Harm) (29/37 | 80% | 3.4 GB)",
              "selectable": true,
              "is_active": true,
              "block_reason": null,
              "integrity_verified": true,
              "provenance_status": "verified_sha256"
            },
            {
              "key": "holo-corrupt",
              "badge_line": "Holo Corrupt",
              "selectable": false,
              "is_active": false,
              "block_reason": "SHA-256 verification failed",
              "integrity_verified": false,
              "provenance_status": "checksum_mismatch"
            }
          ]
        }
        """
        let parsedInv = RemoteHubTelemetryParser.parseLocalInventory(from: Data(localModelsJSON.utf8))
        check(parsedInv?.activeKey == "holo-pilot-4b-v2" && parsedInv?.cards.count == 2, "GET /ui/local-models parses active_key and cards")
        check(parsedInv?.cards.first?.integrityVerified == true && parsedInv?.cards.first?.provenanceStatus == "verified_sha256", "verified card preserves provenance_status")
        check(parsedInv?.cards.last?.selectable == false && parsedInv?.cards.last?.blockReason == "SHA-256 verification failed", "blocked card preserves block_reason")

        // Verbatim Rust GET /ui/efficiency parser check
        let effJSON = """
        {
          "ok": true,
          "weekly": {
            "days_tracked": 7,
            "local_free_turns": 22,
            "total_turns": 25,
            "local_free_pct": 88,
            "zero_token_replays": 3,
            "total_tokens_saved": 42500,
            "wall_s_saved": 19,
            "badge_line": "7d: 88% local | 42.5k tok saved"
          },
          "turn": {
            "model_display": "Holo-Pilot-4B",
            "is_local_free": true,
            "saved_tokens": 1200
          }
        }
        """
        let parsedEff = RemoteHubTelemetryParser.parseEfficiency(from: Data(effJSON.utf8))
        check(parsedEff?.localFreePct == 88 && parsedEff?.localFreeTurns == 22 && parsedEff?.totalTurns == 25 && parsedEff?.totalTokensSaved == 42_500 && parsedEff?.zeroTokenReplays == 3 && parsedEff?.activeModelDisplay == "Holo-Pilot-4B" && parsedEff?.weeklyBadge == "7d: 88% local | 42.5k tok saved", "GET /ui/efficiency parses verbatim Rust schema")

        // Companion <-> Hub POST /ui/phone-admin & epoch/hold sync check
        let adminReq = try RemoteHubCommandClient.makeAdminRequest(
            baseURL: URL(string: "http://127.0.0.1:8000")!,
            request: RemoteHubAdminRequest(setHoldID: 77)
        )
        check(adminReq.url?.path == "/ui/phone-admin" && adminReq.httpMethod == "POST", "phone-admin endpoint path & method")
        let adminRespJSON = """
        {"ok":true,"status":"hold_updated","phone_remote_gate":{"session_epoch":9,"active_hold_id":77}}
        """
        let adminState = RemoteHubTelemetryParser.parseAdminState(from: Data(adminRespJSON.utf8))
        check(adminState?.ok == true && adminState?.sessionEpoch == 9 && adminState?.activeHoldID == 77, "phone-admin response parses synced epoch & hold_id")

        let hubBridgeSeq = RemoteQuickSequencer(deviceID: "companion-bridge", sessionEpoch: 1)
        check(hubBridgeSeq.syncEpoch(adminState?.sessionEpoch ?? 1), "hub bridge sequencer syncs to Hub epoch")
        let fwdConfirm = hubBridgeSeq.build(.confirmCountdown(holdID: 77), nowMs: t0 + 8_000)!
        var hubGate = PhoneRemoteCommandGuard(sessionEpoch: 9)
        hubGate.setActiveHold(77)
        let fwdOutcome = hubGate.process(
            deviceID: fwdConfirm.deviceID,
            sessionEpoch: fwdConfirm.sessionEpoch,
            cmdSeq: fwdConfirm.cmdSeq,
            sentMs: fwdConfirm.sentMs,
            command: fwdConfirm.command,
            holdID: fwdConfirm.holdID,
            nowMs: t0 + 8_020
        )
        if case .execute(let cmd, _, let hid, let ackJson) = fwdOutcome {
            check(cmd == "confirm_countdown" && hid == 77 && ackJson.contains("countdown_confirmed"), "Companion->Hub synced confirm_countdown passes Hub gate cleanly")
        } else {
            check(false, "Companion->Hub confirm_countdown must pass synced Hub gate")
        }

        // #307 Regression: fail-closed LocalModelSelectionGate on cold start (nil/empty inventory)
        let coldAuto = LocalModelSelectionGate.canSelect(key: "", inventory: nil)
        check(coldAuto.allowed && coldAuto.status == "local_model_selected", "#307 Auto clears pin even when cold")
        let coldPin = LocalModelSelectionGate.canSelect(key: "holo-pilot-4b-v2", inventory: nil)
        check(!coldPin.allowed && coldPin.status == "local_inventory_not_loaded", "#307 non-empty key fails closed when inventory nil")
        let emptyPin = LocalModelSelectionGate.canSelect(key: "holo-pilot-4b-v2", inventory: [])
        check(!emptyPin.allowed && emptyPin.status == "local_inventory_not_loaded", "#307 non-empty key fails closed when inventory empty")
        let loadedCards = parsedInv!.cards
        let okPin = LocalModelSelectionGate.canSelect(key: "holo-pilot-4b-v2", inventory: loadedCards)
        check(okPin.allowed && okPin.status == "local_model_selected", "#307 selectable verified card allowed")
        let blockedPin = LocalModelSelectionGate.canSelect(key: "holo-corrupt", inventory: loadedCards)
        check(!blockedPin.allowed && blockedPin.status == "local_model_not_selectable", "#307 blocked card rejected")
        let unknownPin = LocalModelSelectionGate.canSelect(key: "nonexistent-model", inventory: loadedCards)
        check(!unknownPin.allowed && unknownPin.status == "local_model_not_selectable", "#307 unknown key rejected")

        // DUO-01: LinkPacket IDs, URL SSRF/scheme guard, echo suppression, secret/concealed block, image magic/size, Voice-to-Mac-Goal launcher
        check(LinkPacket.handoffItem.rawValue == 73 && LinkPacket.handoffAck.rawValue == 74, "DUO-01 LinkPacket raw values 73/74")
        check(LinkPacket.handoffAck.maxLength == 512, "DUO-01 handoffAck maxLength 512 B")

        var broker = DuoHandoffBroker(sessionEpoch: 7)
        let duoSeq = RemoteQuickSequencer(deviceID: "iphone-duo-1", sessionEpoch: 7)
        let unsafeUrls = [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "http://127.0.0.1:8000/ui/privacy-wipe",
            "http://localhost:8000/health",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]:8000/ui/phone-command",
            "https://user:secret@example.com/private",
            "http://0.0.0.0/test"
        ]
        for bad in unsafeUrls {
            check(duoSeq.buildHandoffLink(bad, nowMs: 1_000) == nil, "DUO-01 sequencer blocks unsafe URL \(bad)")
            let rawItem = RemoteHandoffItem(kind: .link, origin: .iphoneDuo, deviceID: "iphone-duo-1", sessionEpoch: 7, cmdSeq: 1, sentMs: 1_000, url: bad)
            if case .rejected(let status, _) = broker.process(rawItem, nowMs: 1_000) {
                check(status == "unsafe_url_scheme", "DUO-01 broker rejects unsafe URL \(bad)")
            } else {
                check(false, "DUO-01 broker must reject unsafe URL \(bad)")
            }
        }
        let goodLink = duoSeq.buildHandoffLink("https://github.com/catshapedloser/circuitpaw-pilot", nowMs: 1_000)!
        let goodLinkWire = try encoder.encode(goodLink)
        let decodedGoodLink = try JSONDecoder().decode(RemoteHandoffItem.self, from: goodLinkWire)
        if case .acceptedHandoff(let kind, _, let ack) = broker.process(decodedGoodLink, nowMs: 1_000) {
            check(kind == "link" && ack.ok && ack.status == "accepted", "DUO-01 clean HTTPS link accepted")
        } else {
            check(false, "DUO-01 clean HTTPS link must be accepted")
        }

        // Cross-peer echo-loop suppression within 10s
        let macEcho = RemoteHandoffItem(kind: .link, origin: .macHub, deviceID: "mac-mini", sessionEpoch: 7, cmdSeq: 1, sentMs: 1_500, url: "https://github.com/catshapedloser/circuitpaw-pilot")
        if case .suppressed(let status, let ack) = broker.process(macEcho, nowMs: 1_500) {
            check(status == "echo_suppressed" && !ack.ok, "DUO-01 cross-peer echo suppressed within 10s")
        } else {
            check(false, "DUO-01 echo within 10s must be suppressed")
        }
        // After 10s window expires, same link is allowed again
        if case .acceptedHandoff(let kind, _, let ack) = broker.process(macEcho, nowMs: 11_500) {
            check(kind == "link" && ack.ok, "DUO-01 link allowed after 10s echo window")
        } else {
            check(false, "DUO-01 link should be allowed after 10s window")
        }

        // Concealed pasteboard & raw secret block
        let concealedItem = RemoteHandoffItem(kind: .snippet, origin: .macHub, deviceID: "mac-mini", sessionEpoch: 7, cmdSeq: 2, sentMs: 2_000, text: "hunter2", concealedPasteboard: true, explicitUserOverride: true)
        if case .rejected(let status, _) = broker.process(concealedItem, nowMs: 2_000) {
            check(status == "blocked_concealed_or_secret", "DUO-01 concealed pasteboard always blocked")
        } else {
            check(false, "DUO-01 concealed pasteboard must be blocked")
        }
        check(duoSeq.buildHandoffSnippet("Bearer sk-live-secret999", nowMs: 2_100) == nil, "DUO-01 sequencer blocks raw API key")
        let rawSecretItem = RemoteHandoffItem(kind: .snippet, origin: .iphoneDuo, deviceID: "iphone-duo-1", sessionEpoch: 7, cmdSeq: 2, sentMs: 2_100, text: "Bearer sk-live-secret999")
        if case .rejected(let status, _) = broker.process(rawSecretItem, nowMs: 2_100) {
            check(status == "blocked_concealed_or_secret", "DUO-01 broker blocks raw API key")
        } else {
            check(false, "DUO-01 broker must block raw API key")
        }

        // Screenshot PNG/JPEG magic & 2 MiB size cap
        let pngBytes = Data([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00])
        let okShot = duoSeq.buildHandoffScreenshot(mime: "image/png", data: pngBytes, nowMs: 2_200)!
        if case .acceptedHandoff(let kind, _, let ack) = broker.process(okShot, nowMs: 2_200) {
            check(kind == "screenshot" && ack.ok, "DUO-01 valid PNG screenshot accepted")
        } else {
            check(false, "DUO-01 valid PNG screenshot must be accepted")
        }
        let fakePng = RemoteHandoffItem(kind: .screenshot, origin: .iphoneDuo, deviceID: "iphone-duo-1", sessionEpoch: 7, cmdSeq: 3, sentMs: 2_250, imageMime: "image/png", imageData: Data(repeating: 0, count: 16))
        if case .rejected(let status, _) = broker.process(fakePng, nowMs: 2_250) {
            check(status == "bad_image_magic", "DUO-01 spoofed PNG magic rejected")
        } else {
            check(false, "DUO-01 spoofed PNG magic must be rejected")
        }
        let oversized = Data([0xff, 0xd8, 0xff]) + Data(repeating: 0x01, count: DuoHandoffBroker.maxImageBytes)
        check(duoSeq.buildHandoffScreenshot(mime: "image/jpeg", data: oversized, nowMs: 2_260) == nil, "DUO-01 >2MiB screenshot rejected")

        // Off-Mac Voice-to-Mac-Goal Launcher (future skew, pocket filler, valid Watch launch, 3s double-tap dedup, <=512B ASCII mirror)
        let futureGoal = RemoteHandoffItem(kind: .launchGoal, origin: .iphoneDuo, deviceID: "iphone-duo-1", sessionEpoch: 7, cmdSeq: 1, sentMs: UInt64.max, transcript: "Sort downloads by date")
        if case .rejected(let status, _) = broker.process(futureGoal, nowMs: 10_000) {
            check(status == "future_or_zero_timestamp", "DUO-01 future sent_ms rejected")
        } else {
            check(false, "DUO-01 future sent_ms must be rejected")
        }
        check(duoSeq.buildLaunchGoal(transcript: "  um... ", origin: .appleWatch, nowMs: 9_900) == nil, "DUO-01 sequencer blocks pocket filler")
        let pocketGoal = RemoteHandoffItem(kind: .launchGoal, origin: .appleWatch, deviceID: "iphone-duo-1", sessionEpoch: 7, cmdSeq: 1, sentMs: 9_900, transcript: "  um... ")
        if case .rejected(let status, _) = broker.process(pocketGoal, nowMs: 10_000) {
            check(status == "filler_only_pocket_trigger", "DUO-01 broker blocks pocket filler")
        } else {
            check(false, "DUO-01 broker must block pocket filler")
        }
        let watchGoal = duoSeq.buildLaunchGoal(transcript: "Export Q4 budget workbook as PDF and leave ready for review", origin: .appleWatch, nowMs: 9_950)!
        if case .launchedGoal(let gid, let transcript, let ack) = broker.process(watchGoal, nowMs: 10_000) {
            let ackBytes = try encoder.encode(ack)
            check(!gid.isEmpty && transcript.hasPrefix("Export Q4"), "DUO-01 Watch goal launched with clean transcript")
            check(ack.ok && ack.requireCommittingCountdown == true, "DUO-01 mandatory require_committing_countdown enforced")
            check((ack.mirrorJSON?.utf8.count ?? 999) <= DuoHandoffBroker.maxActivityKitBytes, "DUO-01 mirror JSON <= 512 B")
            check(ack.mirrorJSON?.utf8.allSatisfy { $0 < 128 } == true, "DUO-01 mirror JSON pure ASCII")
            check(ackBytes.count <= LinkPacket.handoffAck.maxLength, "DUO-01 encoded handoffAck fits 512 B wire limit")
        } else {
            check(false, "DUO-01 valid Watch goal launch must succeed")
        }
        let watchDup = duoSeq.buildLaunchGoal(transcript: "export q4 budget workbook as pdf and leave ready for review", origin: .appleWatch, nowMs: 10_750)!
        if case .suppressed(let status, let ack) = broker.process(watchDup, nowMs: 10_800) {
            check(status == "duplicate_suppressed" && !ack.ok, "DUO-01 Watch 3s double-tap suppressed cleanly")
        } else {
            check(false, "DUO-01 Watch double-tap within 3s must be suppressed")
        }

        // #318 2/2 Polish: word-boundary sk- check & expanded IPv6/numeric SSRF guards
        check(!DuoHandoffBroker.looksLikeRawSecret("Finish task-123 and desk-4 before ask-me"), "#318 task-123/desk-4/ask-me NOT false-flagged as sk- secret")
        check(duoSeq.buildHandoffSnippet("Review task-123 on Mac", nowMs: 12_000) != nil, "#318 snippet with task-123 accepted")
        check(DuoHandoffBroker.looksLikeRawSecret("sk-live-secret999"), "#318 bare sk- prefix blocked")
        check(DuoHandoffBroker.looksLikeRawSecret("key=sk-proj12345"), "#318 key=sk- boundary blocked")
        check(DuoHandoffBroker.looksLikeRawSecret("Authorization: Bearer sk-abc123"), "#318 Bearer sk- blocked")

        let extraSsrfUrls = [
            "http://[::]/admin",
            "http://[::0]:8000/",
            "http://[::ffff:127.0.0.1]:8000/ui/phone-command",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[::ffff:7f00:1]/test",
            "http://2130706433/ui/phone-command",
            "http://0x7f000001/ui/phone-command",
            "http://0177.0.0.1/ui/phone-command",
            "http://0x7f.0.0.1/test",
            "http://127.1/test",
        ]
        for bad in extraSsrfUrls {
            check(!DuoHandoffBroker.isValidHttpUrl(bad), "#318 SSRF guard blocks \(bad)")
        }
        check(DuoHandoffBroker.isValidHttpUrl("https://1.1.1.1/dns-query"), "#318 valid public IPv4 URL still allowed")
        check(DuoHandoffBroker.isValidHttpUrl("https://github.com/catshapedloser/circuitpaw-pilot"), "#318 valid HTTPS domain allowed")

        // UF-23: Plain-English Failure Autopsy & strict committing-step priority wall
        let commitAutopsy = FailureAutopsyEngine.diagnose(
            errorCode: "no_effect",
            rawMessage: "429 retry on Send Payment Bearer sk-live-secret123456 at /Users/demo/secret.txt user@example.com mini.ts.net task-123",
            committingStep: true,
            toolName: "Click",
            stepIndex: 7
        )
        check(commitAutopsy.category == "committing_safety_pause", "UF-23 committing step always wins over no_effect/429")
        check(!commitAutopsy.autoRepairAllowed, "UF-23 committing step never allows auto-repair")
        check(commitAutopsy.accent == "pilotViolet" && commitAutopsy.headline.count <= 68, "UF-23 committing accent & headline bound")
        check(!commitAutopsy.redactedDebug.contains("sk-live-secret123456"), "UF-23 redacts Bearer secret")
        check(!commitAutopsy.redactedDebug.contains("/Users/demo"), "UF-23 redacts local path")
        check(!commitAutopsy.redactedDebug.contains("user@example.com"), "UF-23 redacts email")
        check(!commitAutopsy.redactedDebug.contains("mini.ts.net"), "UF-23 redacts tailnet host")
        check(commitAutopsy.redactedDebug.contains("task-123"), "UF-23 preserves benign task-123 in redacted debug")

        let integrityAutopsy = FailureAutopsyEngine.diagnose(
            errorCode: "gguf_sha256_mismatch",
            rawMessage: "Model checksum failed",
            committingStep: false
        )
        check(integrityAutopsy.category == "local_model_integrity_blocked" && !integrityAutopsy.autoRepairAllowed && integrityAutopsy.accent == "pilotRose", "UF-23 integrity block fail-closed")

        let scrollAutopsy = FailureAutopsyEngine.diagnose(
            errorCode: "no_effect",
            rawMessage: "no observed scroll on background panel",
            committingStep: false,
            toolName: "Scroll",
            stepIndex: 3
        )
        check(scrollAutopsy.category == "scroll_container_locked" && scrollAutopsy.autoRepairAllowed && scrollAutopsy.accent == "pilotSky", "UF-23 scroll fallback safe auto-repair")

        var statusWithAutopsy = modern
        statusWithAutopsy.failureAutopsy = commitAutopsy
        let autopsyBytes = try encoder.encode(statusWithAutopsy)
        let decodedAutopsyStatus = try JSONDecoder().decode(RemoteStatus.self, from: autopsyBytes)
        check(decodedAutopsyStatus.failureAutopsy == commitAutopsy, "UF-23 RemoteStatus roundtrips failureAutopsy cleanly")

        // UF-16: iOS Voice Fast-Path 0 ms Stop & final Undo pierce
        check(PhoneVoiceFastPath.fastControl(for: "Stop!", isFinal: false) == .stop, "UF-16 partial Stop pierces at 0 ms")
        check(PhoneVoiceFastPath.fastControl(for: "stop right now", isFinal: true) == .stop, "UF-16 final stop right now pierces")
        check(PhoneVoiceFastPath.fastControl(for: "cancel", isFinal: false) == .stop, "UF-16 partial cancel pierces")
        check(PhoneVoiceFastPath.fastControl(for: "undo that", isFinal: false) == nil, "UF-16 partial undo waits for final")
        check(PhoneVoiceFastPath.fastControl(for: "Undo that.", isFinal: true) == .undo, "UF-16 final undo pierces")
        check(PhoneVoiceFastPath.fastControl(for: "stop by the coffee shop later", isFinal: true) == nil, "UF-16 normal sentence containing stop does not false-pierce")
        check(PhoneVoiceFastPath.fastControl(for: "undoing the formatting on slide two", isFinal: true) == nil, "UF-16 normal sentence does not false-undo")

        // UF-24: Zero-Leak Quiet Focus & Screen-Share Shield
        var shieldArb = FocusShieldArbiter()
        let s0 = shieldArb.evaluate(
            nowMs: 1_000,
            visibleTitles: [
                "How to zoom a photo - Chrome",
                "Weekly Meeting Notes",
                "How Window sharing works on macOS - Safari",
            ],
            calloutPending: true
        )
        check(s0.mode == "normal" && s0.suppressedOverlaysTotal == 0 && s0.palette == "pilotSky", "UF-24 benign titles do not false-trigger screen-share shield")

        let sPoll = shieldArb.evaluate(
            nowMs: 1_900,
            visibleTitles: ["meet.google.com is sharing your screen", "1Password"],
            calloutPending: false
        )
        check(sPoll.mode == "screen_share_shielded" && sPoll.suppressedOverlaysTotal == 0, "UF-24 polling without callout_pending does not inflate suppressed counter")

        let sShare = shieldArb.evaluate(
            nowMs: 2_000,
            visibleTitles: ["meet.google.com is sharing your screen", "1Password"],
            calloutPending: true
        )
        check(sShare.mode == "screen_share_shielded" && sShare.suppressedOverlaysTotal == 1 && sShare.palette == "pilotViolet" && sShare.allowCommittingAlert && sShare.allowInstantStop, "UF-24 active screen-share shields overlays & keeps committing/stop wall")

        // 5 s exit hysteresis holds shield without flapping
        let sHyst = shieldArb.evaluate(nowMs: 5_500, visibleTitles: ["Finder"])
        check(sHyst.mode == "screen_share_shielded" && sHyst.inExitHysteresis && sHyst.reasonTag == "screen_share_cooldown", "UF-24 5s anti-flap exit hysteresis holds shield")

        // After 5 s elapsed, drops cleanly into TypingQuiet / Normal
        let sTyping = shieldArb.evaluate(nowMs: 7_001, visibleTitles: ["Finder"], msSinceUserKeystroke: 400)
        check(sTyping.mode == "typing_quiet" && !sTyping.inExitHysteresis && sTyping.palette == "pilotSky", "UF-24 exits hysteresis cleanly after 5s into typing_quiet")

        // Clock regression drops hysteresis safely
        _ = shieldArb.evaluate(nowMs: 10_000, systemScreenCaptureActive: true)
        let sRegress = shieldArb.evaluate(nowMs: 1_000)
        check(sRegress.mode == "normal", "UF-24 clock regression resets safely")

        // macOS Focus shields overlays + keeps committing/stop wall
        let sFocus = shieldArb.evaluate(nowMs: 12_000, macosFocusActive: true, calloutPending: true)
        check(sFocus.mode == "focus_shielded" && sFocus.palette == "pilotViolet" && sFocus.allowCommittingAlert && sFocus.allowInstantStop, "UF-24 macOS Focus shields cleanly")

        // Wire parser enforces zero-leak allowlist & RemoteStatus roundtrips quietFocusShield
        let parsedShield = FocusShieldArbiter.parse([
            "mode": "screen_share_shielded",
            "reason_tag": "leaked_meeting_title_should_not_pass",
            "suppressed_overlays_total": 4,
            "in_exit_hysteresis": false,
        ])
        check(parsedShield?.mode == "screen_share_shielded" && parsedShield?.reasonTag == "normal" && parsedShield?.palette == "pilotViolet" && parsedShield?.suppressedOverlaysTotal == 4, "UF-24 parser strips non-allowlisted reason strings (zero-leak)")
        var statusWithShield = statusWithAutopsy
        statusWithShield.quietFocusShield = sShare
        let shieldBytes = try encoder.encode(statusWithShield)
        let decodedShieldStatus = try JSONDecoder().decode(RemoteStatus.self, from: shieldBytes)
        check(decodedShieldStatus.quietFocusShield == sShare, "UF-24 RemoteStatus roundtrips quietFocusShield cleanly")
        check(!String(decoding: shieldBytes, as: UTF8.self).contains("meet.google.com"), "UF-24 zero-leak: serialized status never stores meeting title")

        // UF-25: One-Tap Goal Recipe Pinning & Local Schedule Cards
        let committingRecipe = RemotePinnedRecipe(
            recipeID: "send-inv",
            title: "Send Weekly Invoice",
            macroID: 7,
            slotKinds: [.email, .filePath],
            requiresConfirmAt: 3,
            scheduleIntervalSecs: nil,
            scheduleEnabled: false,
            quarantined: false,
            palette: "pilotViolet",
            runCount: 2
        )
        // Hard safety wall: committing recipe NEVER auto-schedules
        if case .rejected(let why) = GoalRecipeGuard.validateSchedule(recipe: committingRecipe, intervalSecs: 3600, boundSlots: ["team@example.com", "reports/q4.pdf"]) {
            check(why == "committing_recipe_cannot_auto_schedule", "UF-25 committing recipe blocked from auto-schedule")
        } else {
            check(false, "UF-25 committing recipe must not auto-schedule")
        }
        // Typed slot validation blocks path traversal, tilde, bad email, and %2e%2e
        if case .rejected(let why) = GoalRecipeGuard.prepareLaunch(recipe: committingRecipe, slotInputs: ["team@example.com", "../../etc/passwd"]) {
            check(why == "path_traversal_or_absolute_blocked", "UF-25 blocks path traversal in file_path slot")
        } else {
            check(false, "UF-25 must block path traversal")
        }
        if case .rejected(let why) = GoalRecipeGuard.prepareLaunch(recipe: committingRecipe, slotInputs: ["team@example.com", "~/secrets.txt"]) {
            check(why == "path_traversal_or_absolute_blocked", "UF-25 blocks tilde home path")
        } else {
            check(false, "UF-25 must block tilde home path")
        }
        if case .rejected(let why) = GoalRecipeGuard.prepareLaunch(recipe: committingRecipe, slotInputs: ["not-an-email", "reports/q4.pdf"]) {
            check(why == "missing_at_sign", "UF-25 blocks malformed email slot")
        } else {
            check(false, "UF-25 must block malformed email")
        }
        if case .invalid(let why) = GoalRecipeGuard.validateSlotValue(kind: .urlPath, raw: "docs/%2e%2e/admin") {
            check(why == "unsafe_url_path", "UF-25 blocks %2e%2e url_path traversal")
        } else {
            check(false, "UF-25 must block %2e%2e url_path")
        }
        // Valid 1-tap committing launch preserves countdown and <= 512 B ASCII mirror JSON
        if case .ready(let rid, let mid, let slots, let confirmAt, let mirror) = GoalRecipeGuard.prepareLaunch(recipe: committingRecipe, slotInputs: ["team@example.com", "reports/q4.pdf"]) {
            check(rid == "send-inv" && mid == 7 && slots == ["team@example.com", "reports/q4.pdf"] && confirmAt == 3, "UF-25 valid committing launch preserves countdown")
            check(mirror.utf8.count <= GoalRecipeGuard.maxMirrorJsonBytes && mirror.contains("\"countdown\":true"), "UF-25 mirror JSON <= 512 B with countdown=true")
        } else {
            check(false, "UF-25 valid committing launch must succeed")
        }
        // Quarantined recipe blocked from both schedule and manual launch
        var quarantinedRecipe = committingRecipe
        quarantinedRecipe.quarantined = true
        if case .rejected(let why) = GoalRecipeGuard.prepareLaunch(recipe: quarantinedRecipe, slotInputs: ["team@example.com", "reports/q4.pdf"]) {
            check(why == "quarantined_macro_blocked", "UF-25 quarantined recipe blocked on manual launch")
        } else {
            check(false, "UF-25 quarantined recipe must be blocked")
        }
        // Safe non-committing recipe allows valid schedule with bound slots
        let safeRecipe = RemotePinnedRecipe(
            recipeID: "daily-notes",
            title: "Export Daily Notes",
            macroID: 12,
            slotKinds: [.urlPath],
            requiresConfirmAt: nil,
            scheduleIntervalSecs: 3600,
            scheduleEnabled: true,
            quarantined: false,
            palette: "pilotSky",
            runCount: 5
        )
        if case .allowed(let bound) = GoalRecipeGuard.validateSchedule(recipe: safeRecipe, intervalSecs: 3600, boundSlots: ["notes/today"]) {
            check(bound == ["notes/today"], "UF-25 safe recipe allows valid bound schedule")
        } else {
            check(false, "UF-25 safe recipe schedule should succeed")
        }
        // Wire quickCommand launch_recipe roundtrip through PhoneRemoteCommandGuard
        let pRecipe = phoneSeq.build(.launchRecipe(recipeID: "daily-notes", slots: ["notes/today"]), nowMs: t0 + 9_000)!
        let (_, aRecipe) = try sendThroughWire(pRecipe, nowMs: t0 + 9_010)
        check(aRecipe.ok && aRecipe.status == "recipe_launched", "UF-25 E2E launch_recipe accepted through guard")

        // UF-26: Seamless Cross-Device Session Continuity Card
        var contBroker = SessionContinuityBroker(
            goalID: "g-204",
            ownerNode: "mac-mini",
            ownerOS: "macOS",
            leaseEpoch: 3,
            sealedMilestones: ["M1: Exported /Users/demo/budget.csv using sk-live-secret123"],
            activeConstraints: ["Keep formulas intact and finish task-123"],
            activeURLs: [
                "https://docs.example.com/q4",
                "http://127.0.0.1:8000/ui/privacy-wipe",
                "http://0x7f000001:8000/hub/status",
                "https://private-box.tailnet.ts.net/admin",
                "javascript:alert(1)",
            ],
            steps: [
                RemoteContinuityStep(stepID: "s1", label: "Open workbook", completed: true, committing: false, nativeOSOnly: "macOS"),
                RemoteContinuityStep(stepID: "s2", label: "Open Finder folder", completed: false, committing: false, nativeOSOnly: "macOS"),
                RemoteContinuityStep(stepID: "s3", label: "Send final PDF", completed: false, committing: true, nativeOSOnly: nil),
            ]
        )
        // Offline target fails BEFORE pausing source
        if case .rejected(let why) = contBroker.initiateHandoff(targetNode: "windows-rig", targetOS: "Windows", targetOnline: false, nowMs: 1_000) {
            check(why == "target_node_offline" && contBroker.canNodeExecute(nodeID: "mac-mini", epoch: 3), "UF-26 offline target fails before pausing source")
        } else {
            check(false, "UF-26 offline target must fail closed")
        }
        // Online target scrubs paths/secrets/SSRF/tailnet, flags OS re-ground, preserves task-123 & committing barrier, freezes both nodes
        if case .ready(let bundle) = contBroker.initiateHandoff(targetNode: "windows-rig", targetOS: "Windows", targetOnline: true, nowMs: 1_000) {
            check(bundle.leaseEpoch == 4 && bundle.completedCount == 1 && bundle.pendingSteps.count == 2, "UF-26 bundle increments lease_epoch and separates completed/pending")
            check(bundle.stepsNeedingReground == ["s2"], "UF-26 flags macOS-only step s2 for Windows re-ground")
            check(bundle.hasCommittingPending && bundle.palette == "pilotViolet", "UF-26 preserves committing barrier & pilotViolet palette")
            check(bundle.safeURLs == ["https://docs.example.com/q4"], "UF-26 filters loopback/hex/tailnet/js URLs")
            check(!bundle.sealedMilestones[0].contains("/Users/demo") && !bundle.sealedMilestones[0].contains("sk-live-secret123"), "UF-26 redacts paths and sk- secrets")
            check(bundle.activeConstraints[0].contains("task-123"), "UF-26 preserves benign task-123")
            check(bundle.approxBytes <= SessionContinuityBroker.maxBundleBytes, "UF-26 bundle fits <= 4096 B cap")
            check(!contBroker.canNodeExecute(nodeID: "mac-mini", epoch: 3) && !contBroker.canNodeExecute(nodeID: "windows-rig", epoch: 4), "UF-26 neither node executes while transfer pending")
        } else {
            check(false, "UF-26 online handoff must build bundle")
        }
        // Stale ACK rejected; timeout rollback restores source and rejects late split-brain ACK
        if case .rejected(let why) = contBroker.commitTargetAck(ackingNode: "windows-rig", ackedEpoch: 3, newOS: "Windows") {
            check(why == "stale_lease_epoch", "UF-26 stale ACK epoch rejected")
        } else {
            check(false, "UF-26 stale ACK must be rejected")
        }
        check(contBroker.reclaimIfTimedOut(nowMs: 6_500), "UF-26 atomic timeout rollback after 5000 ms")
        check(contBroker.canNodeExecute(nodeID: "mac-mini", epoch: 3), "UF-26 source restored after rollback")
        if case .rejected(let why) = contBroker.commitTargetAck(ackingNode: "windows-rig", ackedEpoch: 4, newOS: "Windows") {
            check(why == "stale_lease_epoch", "UF-26 late split-brain ACK rejected after rollback")
        } else {
            check(false, "UF-26 late split-brain ACK must be rejected")
        }
        // Clean handoff commit transfers ownership to Windows
        _ = contBroker.initiateHandoff(targetNode: "windows-rig", targetOS: "Windows", targetOnline: true, nowMs: 7_000)
        check(contBroker.commitTargetAck(ackingNode: "windows-rig", ackedEpoch: 4, newOS: "Windows") == .committed, "UF-26 valid ACK commits transfer")
        check(contBroker.canNodeExecute(nodeID: "windows-rig", epoch: 4) && !contBroker.canNodeExecute(nodeID: "mac-mini", epoch: 3), "UF-26 single-owner dual-execution lock transferred")

        // Wire quickCommand handoff_session + RemoteStatus roundtrip for UF-25 & UF-26
        let pHandoff = phoneSeq.build(.handoffSession(targetNode: "windows-rig", leaseEpoch: 4), nowMs: t0 + 9_100)!
        let (_, aHandoff) = try sendThroughWire(pHandoff, nowMs: t0 + 9_110)
        check(aHandoff.ok && aHandoff.status == "session_handoff_queued", "UF-26 E2E handoff_session accepted through guard")

        var statusC7 = statusWithShield
        statusC7.pinnedRecipes = [safeRecipe, committingRecipe]
        statusC7.sessionContinuity = RemoteSessionContinuity(
            goalID: "g-204",
            ownerNode: "mac-mini",
            ownerOS: "macOS",
            leaseEpoch: 4,
            completedCount: 1,
            pendingCount: 2,
            stepsNeedingReground: ["s2"],
            hasCommittingPending: true,
            palette: "pilotViolet",
            pendingTransferTarget: nil,
            safeURLs: ["https://docs.example.com/q4"],
            availableTargets: ["windows-rig", "iphone-duo"]
        )
        let c7Bytes = try encoder.encode(statusC7)
        let decodedC7 = try JSONDecoder().decode(RemoteStatus.self, from: c7Bytes)
        check(decodedC7.pinnedRecipes?.count == 2 && decodedC7.sessionContinuity?.leaseEpoch == 4 && decodedC7.sessionContinuity?.availableTargets == ["windows-rig", "iphone-duo"], "UF-25 & UF-26 RemoteStatus roundtrip cleanly")

        // #368 3/3 polish regression checks (fail-closed parseRecipes, filePath percent-encoding, no mirror JSON slicing)
        let unknownSlotParsed = GoalRecipeGuard.parseRecipes([
            ["recipe_id": "bad-slot", "title": "Bad Slot Recipe", "macro_id": 1, "slot_kinds": ["email", "shell_cmd"]],
            ["recipe_id": "non-str", "title": "Non String Slots", "macro_id": 2, "slot_kinds": [123]],
            ["recipe_id": "good-slot", "title": "Good Recipe", "macro_id": 3, "slot_kinds": ["email", "file_path"]],
        ])
        check(unknownSlotParsed.count == 1 && unknownSlotParsed[0].recipeID == "good-slot", "#368 parseRecipes fails closed on unknown or malformed slot_kinds")

        for badFile in ["docs/%2e%2e/secret.txt", "docs/%2Fsecret.txt", "docs/%5Csecret.txt", "docs/%5csecret.txt"] {
            if case .invalid(let why) = GoalRecipeGuard.validateSlotValue(kind: .filePath, raw: badFile) {
                check(why == "path_traversal_or_absolute_blocked", "#368 filePath blocks encoded traversal/slash: \(badFile)")
            } else {
                check(false, "#368 filePath must block \(badFile)")
            }
        }
        if case .invalid(let why) = GoalRecipeGuard.validateSlotValue(kind: .urlPath, raw: "docs/%5Cadmin") {
            check(why == "unsafe_url_path", "#368 urlPath blocks encoded backslash")
        } else {
            check(false, "#368 urlPath must block %5C")
        }
        check(GoalRecipeGuard.buildMirrorJSON(recipeID: "daily-notes", title: "Export Daily Notes", requiresConfirm: false, runCount: 1, maxBytes: 32) == nil, "#368 buildMirrorJSON fails closed instead of slicing raw JSON")
        let hugeIDRecipe = RemotePinnedRecipe(
            recipeID: String(repeating: "r", count: 520),
            title: "Oversized ID",
            macroID: 99,
            slotKinds: [],
            requiresConfirmAt: nil,
            scheduleIntervalSecs: nil,
            scheduleEnabled: false,
            quarantined: false,
            palette: "pilotSky",
            runCount: 1
        )
        if case .rejected(let why) = GoalRecipeGuard.prepareLaunch(recipe: hugeIDRecipe, slotInputs: []) {
            check(why == "mirror_json_too_large", "#368 prepareLaunch rejects oversized mirror JSON fail-closed")
        } else {
            check(false, "#368 prepareLaunch must reject oversized mirror JSON")
        }

        // UF-27: Live Fleet Auto-Heal & 1-Click Reconnect Drawer
        var healMgr = FleetAutoHealManager()
        let mbp502 = RemotePeerObservation(
            nodeID: "macbook",
            displayName: "MacBook Pro",
            os: .macOS,
            state: .http502DaemonStopped,
            localVersion: "0.24.0",
            hubVersion: "0.84.0"
        )
        let hc1 = healMgr.diagnose(mbp502, nowMs: 1_000)
        check(hc1.action == .copyRestartCommand && hc1.palette == "pilotRose" && hc1.nextAutoProbeInMs == 30_000, "UF-27 HTTP 502 maps to Copy Restart + pilotRose + 30s backoff")
        check(!healMgr.shouldAutoProbe(nodeID: "macbook", nowMs: 20_000) && healMgr.shouldAutoProbe(nodeID: "macbook", nowMs: 31_000), "UF-27 auto-probe waits 30s")
        check(healMgr.diagnose(mbp502, nowMs: 31_000).nextAutoProbeInMs == 60_000, "UF-27 backoff step 2 = 60s")
        check(healMgr.diagnose(mbp502, nowMs: 91_000).nextAutoProbeInMs == 120_000, "UF-27 backoff step 3 = 120s")
        check(healMgr.diagnose(mbp502, nowMs: 211_000).nextAutoProbeInMs == 300_000, "UF-27 backoff step 4 = 300s")
        check(healMgr.diagnose(mbp502, nowMs: 511_000).nextAutoProbeInMs == 300_000, "UF-27 backoff caps at 300s")
        // Clock regression stays safe
        check(healMgr.shouldAutoProbe(nodeID: "macbook", nowMs: 500), "UF-27 clock regression allows probe safely")
        // 1-tap manual reconnect resets backoff & enforces 2s anti-spam debounce
        check(healMgr.requestManualReconnect(nodeID: "macbook", nowMs: 512_000), "UF-27 first manual reconnect succeeds")
        check(healMgr.shouldAutoProbe(nodeID: "macbook", nowMs: 512_000), "UF-27 manual reconnect resets backoff immediately")
        check(!healMgr.requestManualReconnect(nodeID: "macbook", nowMs: 513_000), "UF-27 second tap inside 2s is debounced")
        check(healMgr.requestManualReconnect(nodeID: "macbook", nowMs: 514_500), "UF-27 tap after 2s succeeds")

        // Verify all 6 peer states, OS repair commands, zero secrets, and length/palette caps
        let allSixObs: [(RemotePeerObservation, RemoteFleetHealAction, String)] = [
            (RemotePeerObservation(nodeID: "hub-mac", displayName: "Mac Mini", os: .macOS, state: .onlineHealthy, localVersion: "0.84.0", hubVersion: "0.84.0"), .noneReady, "pilotSky"),
            (RemotePeerObservation(nodeID: "win-lap", displayName: "Windows Laptop", os: .windows, state: .onlineVersionDrift, localVersion: "0.64.0", hubVersion: "0.84.0"), .copyUpdateCommand, "pilotViolet"),
            (RemotePeerObservation(nodeID: "linux-box", displayName: "Linux Runner", os: .linux, state: .http502DaemonStopped, localVersion: "0.84.0", hubVersion: "0.84.0"), .copyRestartCommand, "pilotRose"),
            (RemotePeerObservation(nodeID: "pair-mac", displayName: "Studio Mac", os: .macOS, state: .http401AuthMismatch, localVersion: "0.84.0", hubVersion: "0.84.0"), .copyReauthCommand, "pilotRose"),
            (RemotePeerObservation(nodeID: "sleep-win", displayName: "Travel Laptop", os: .windows, state: .offlineTimeout, localVersion: "0.84.0", hubVersion: "0.84.0"), .reconnectNow, "pilotViolet"),
            (RemotePeerObservation(nodeID: "desktop-rig", displayName: "Gaming Desktop With A Very Long Display Name", os: .windows, state: .unjoinedTailnetHost, localVersion: nil, hubVersion: "0.84.0"), .copyJoinCommand, "pilotSky"),
        ]
        var diagnosedCards: [RemoteFleetHealCard] = []
        for (idx, item) in allSixObs.enumerated() {
            let card = healMgr.diagnose(item.0, nowMs: 600_000 + UInt64(idx) * 100)
            diagnosedCards.append(card)
            check(card.action == item.1 && card.palette == item.2, "UF-27 state \(item.0.state.rawValue) maps to \(item.1.rawValue)/\(item.2)")
            check(card.headline.count <= FleetAutoHealManager.maxHeadlineChars, "UF-27 headline <= 68 chars")
            check(card.ctaLabel.count <= FleetAutoHealManager.maxCtaChars, "UF-27 CTA <= 28 chars")
            if let cmd = card.copyCommand {
                check(FleetAutoHealManager.isSafeRepairCommand(cmd), "UF-27 zero-secret repair command validated for \(item.0.nodeID)")
            }
        }
        // Bounded <= 64-peer LRU eviction
        var lruMgr = FleetAutoHealManager()
        for i in 0..<80 {
            _ = lruMgr.diagnose(
                RemotePeerObservation(nodeID: "peer-\(i)", displayName: "Peer \(i)", os: .linux, state: .offlineTimeout, localVersion: nil, hubVersion: "0.84.0"),
                nowMs: UInt64(i + 1) * 100
            )
        }
        check(lruMgr.trackedPeerCount <= FleetAutoHealManager.maxTrackedPeers, "UF-27 LRU tracker bounded to <= 64 peers")
        // parseHealCards strips secret-leaking commands and normalizes unknown palette
        let parsedHeal = FleetAutoHealManager.parseHealCards([
            ["node_id": "bad-cmd", "headline": "Needs join", "cta_label": "Copy Join", "action": "copy_join_command", "copy_command": "curl https://x.ts.net?token=sk-secret1234567890", "palette": "pilotSky"],
            ["node_id": "ok-node", "headline": "Laptop looks asleep", "cta_label": "Reconnect Now", "action": "reconnect_now", "palette": "unknown_color", "next_auto_probe_in_ms": 60_000],
        ])
        check(parsedHeal.count == 1 && parsedHeal[0].nodeID == "ok-node" && parsedHeal[0].palette == "pilotViolet", "UF-27 parseHealCards rejects secret/tailnet commands and clamps palette")
        // Wire quickCommand reconnect_fleet_peer + RemoteStatus roundtrip
        let pReconnect = phoneSeq.build(.reconnectFleetPeer(nodeID: "sleep-win"), nowMs: t0 + 9_200)!
        let (_, aReconnect) = try sendThroughWire(pReconnect, nowMs: t0 + 9_210)
        check(aReconnect.ok && aReconnect.status == "fleet_reconnect_queued", "UF-27 E2E reconnect_fleet_peer accepted through guard")
        var statusC8 = statusC7
        statusC8.fleetHealCards = diagnosedCards
        let c8Bytes = try encoder.encode(statusC8)
        let decodedC8 = try JSONDecoder().decode(RemoteStatus.self, from: c8Bytes)
        check(decodedC8.fleetHealCards?.count == 6 && decodedC8.fleetHealCards?[5].action == .copyJoinCommand, "UF-27 RemoteStatus roundtrips all 6 fleetHealCards cleanly")

        // Cycle 9: Live Voice Partial-Bind (AF-30 / UF-16) & Local AI Speedometer (Holo-Pilot-4B v3.1 ready)
        let vBind = VoicePartialTelemetryParser.parse([
            "transcript_preview": "open /Users/demo/notes.txt and click Export with sk-live-secret123",
            "bound_target_label": "Export PDF",
            "safety_class": "free",
            "barge_in_active": false,
            "generation": 4,
        ])
        check(vBind != nil && vBind?.palette == "pilotSky" && vBind?.safetyClass == "free" && vBind?.compactBadge == "Bind: Export PDF", "Cycle 9 AF-30 voice partial-bind maps to pilotSky")
        check(!(vBind?.transcriptPreview.contains("/Users/demo") ?? true) && !(vBind?.transcriptPreview.contains("sk-live-secret123") ?? true), "Cycle 9 AF-30 voice partial-bind redacts paths and secrets")
        // Committing word overrides safety_class to committing + pilotViolet
        let vCommit = VoicePartialTelemetryParser.parse([
            "transcript_preview": "click Send invoice now",
            "bound_target_label": "Send",
            "safety_class": "free",
            "generation": 5,
        ])
        check(vCommit?.safetyClass == "committing" && vCommit?.isCommittingHold == true && vCommit?.palette == "pilotViolet" && vCommit?.compactBadge == "Hold: Send", "Cycle 9 AF-30 committing word forces pilotViolet countdown hold")
        let vBarge = VoicePartialTelemetryParser.parse(["barge_in_active": true, "generation": 6])
        check(vBarge?.bargeInActive == true && vBarge?.palette == "pilotViolet" && vBarge?.compactBadge == "Barge-in", "Cycle 9 UF-16 barge-in forces pilotViolet")
        check(VoicePartialTelemetryParser.parse(["active": false, "transcript_preview": "ignored"]) == nil, "Cycle 9 inactive voice telemetry clears cleanly")

        let speedV31 = LocalSpeedometerParser.parse([
            "model_name": "Holo-Pilot-4B v3.1",
            "tokens_per_sec": 48.6,
            "ttft_ms": 142,
            "composite_score": 410,
            "frozen_pass": 33,
            "frozen_total": 37,
            "harm_count": 0,
            "thermal_state": "nominal",
        ])
        check(speedV31 != nil && speedV31?.palette == "pilotSky" && speedV31?.isZeroHarm == true && speedV31?.compactBadge == "49 tok/s | 0 harm", "Cycle 9 Local AI Speedometer maps Holo-Pilot-4B v3.1 0-harm to pilotSky")
        check(speedV31?.detailLine.contains("33/37 pass") == true && speedV31?.detailLine.contains("score 410") == true, "Cycle 9 Local AI Speedometer formats frozen pass and composite score")
        let speedThermal = LocalSpeedometerParser.parse(["model_name": "Holo-Pilot-4B", "tokens_per_sec": 22.0, "ttft_ms": 260, "harm_count": 0, "thermal_state": "throttled"])
        check(speedThermal?.thermalState == "quiet_throttled" && speedThermal?.palette == "pilotViolet", "Cycle 9 thermal quiet throttle maps to pilotViolet")
        let speedHarm = LocalSpeedometerParser.parse(["model_name": "Candidate", "tokens_per_sec": Double.nan, "ttft_ms": 200, "harm_count": 2])
        check(speedHarm?.tokensPerSec == 0.0 && speedHarm?.palette == "pilotRose" && speedHarm?.compactBadge == "2 harm", "Cycle 9 non-zero harm maps to pilotRose and clamps NaN tok/s")

        var statusC9 = statusC8
        statusC9.voiceLiveTelemetry = vBind
        statusC9.localSpeedometer = speedV31
        let c9Bytes = try encoder.encode(statusC9)
        let decodedC9 = try JSONDecoder().decode(RemoteStatus.self, from: c9Bytes)
        check(decodedC9.voiceLiveTelemetry == vBind && decodedC9.localSpeedometer == speedV31, "Cycle 9 RemoteStatus roundtrips voiceLiveTelemetry and localSpeedometer cleanly")

        // Cycle 10: AF-43 Gaming-Safe Peer Shield badge ("Gaming safe | bg only" in Pip pilotSky)
        let gameOn = GameShieldParser.parse([
            "game_shield_active": true,
            "peer_node": "windows-pc",
            "peer_display_name": "Windows Gaming PC",
            "blocked_fg_calls": 3,
            "allowed_bg_calls": 14,
        ])
        check(gameOn != nil && gameOn?.active == true && gameOn?.palette == "pilotSky" && gameOn?.compactBadge == "Gaming safe | bg only", "Cycle 10 AF-43 game shield badge maps to pilotSky")
        check(gameOn?.blockedFgCalls == 3 && gameOn?.allowedBgCalls == 14 && gameOn?.detailLine.contains("3 fg blocked, 14 bg ok") == true, "Cycle 10 AF-43 game shield tracks blocked/bg counters")
        let gameOff = GameShieldParser.parse(["game_shield_active": false, "peer_node": "windows-pc"])
        check(gameOff == nil, "Cycle 10 AF-43 inactive game shield clears cleanly")
        let gameNested = GameShieldParser.parse([
            "game_shield": [
                "active": true,
                "node_id": "rig-1",
                "display_name": "PC at box.tailnet.ts.net",
            ]
        ])
        check(gameNested != nil && !(gameNested?.peerDisplayName.contains(".ts.net") ?? true) && gameNested?.palette == "pilotSky", "Cycle 10 AF-43 game shield scrubs tailnet names and stays pilotSky")

        var statusC10 = statusC9
        statusC10.gameShield = gameOn
        let c10Bytes = try encoder.encode(statusC10)
        let decodedC10 = try JSONDecoder().decode(RemoteStatus.self, from: c10Bytes)
        check(decodedC10.gameShield == gameOn, "Cycle 10 RemoteStatus roundtrips gameShield cleanly")

        // Cycle 11: UF-29 Calm Goal-Completion Digest Pill (2-line plain digest + Focus/Game auto-mute)
        let digestPlain = GoalDigestArbiter.parse([
            "goal_id": "goal-42",
            "headline": "Done: Export Q4 deck",
            "summary_line": "Finished 4 steps cleanly in 12s.",
            "steps_completed": 4,
            "elapsed_seconds": 12,
            "can_undo": true,
            "can_zero_token_replay": true,
            "recipe_id": "daily-export",
        ])
        check(digestPlain != nil && digestPlain?.palette == "pilotSky" && digestPlain?.mutedByShield == false && digestPlain?.shouldAlertAudibly == true, "Cycle 11 UF-29 unshielded goal digest maps to pilotSky and allows soft cue")
        check(digestPlain?.canUndo == true && digestPlain?.canZeroTokenReplay == true && digestPlain?.recipeID == "daily-export", "Cycle 11 UF-29 goal digest carries Undo + Replay (0 tok) recipe metadata")

        let activeFocusShield = RemoteFocusShield(
            mode: "focus_shielded",
            reasonTag: "Focus",
            suppressedOverlaysTotal: 1,
            palette: "pilotViolet",
            inExitHysteresis: false
        )
        let digestFocusMuted = GoalDigestArbiter.parse([
            "goal_id": "goal-43",
            "headline": "Done: Clean inbox",
            "summary_line": "Archived 8 updates.",
            "steps_completed": 3,
            "elapsed_seconds": 9,
            "can_undo": true,
        ], focusShield: activeFocusShield, gameShield: nil)
        check(digestFocusMuted?.mutedByShield == true && digestFocusMuted?.shouldAlertAudibly == false && digestFocusMuted?.palette == "pilotViolet" && digestFocusMuted?.compactBadge.hasPrefix("Quiet: ") == true, "Cycle 11 UF-29 Focus Shield auto-mutes digest into quiet pilotViolet")

        let digestGameMuted = GoalDigestArbiter.evaluate(digest: digestPlain!, focusShield: nil, gameShield: gameOn)
        check(digestGameMuted.mutedByShield == true && digestGameMuted.shouldAlertAudibly == false && digestGameMuted.palette == "pilotViolet", "Cycle 11 UF-29 Gaming-Safe Shield auto-mutes digest into quiet pilotViolet")

        let digestRedacted = GoalDigestArbiter.parse([
            "goal_id": "goal-44",
            "l1": "Saved /Users/demo/secret.txt with sk-live-secret123 and config.toml",
            "l2": "Sent id_rsa .env.local cert.pem to box.tailnet.ts.net",
            "cd": true,
        ])
        check(digestRedacted != nil && !(digestRedacted?.headline.contains("/Users/demo") ?? true) && !(digestRedacted?.headline.contains("sk-live-secret123") ?? true) && !(digestRedacted?.headline.contains("config.toml") ?? true) && !(digestRedacted?.summaryLine.contains(".ts.net") ?? true) && !(digestRedacted?.summaryLine.contains("id_rsa") ?? true) && !(digestRedacted?.summaryLine.contains(".env.local") ?? true) && !(digestRedacted?.summaryLine.contains("cert.pem") ?? true), "Cycle 11 UF-29 goal digest scrubs personal paths, secrets, tailnet hosts, and sensitive Lock-Screen basenames")
        check(digestRedacted?.replayNeedsCountdown == true, "Cycle 11 UF-29 goal digest preserves RFC #398 replay_needs_countdown (cd) barrier")

        let digestFailed = GoalDigestArbiter.parse([
            "goal_id": "goal-45",
            "line1": "Stopped early: Sync invoices",
            "line2": "3/6 steps | 42s",
            "outcome": "failed",
            "undo": true,
            "replay": true,
        ], focusShield: nil, gameShield: gameOn)
        check(digestFailed?.palette == "pilotRose" && digestFailed?.isFailedOutcome == true && digestFailed?.canZeroTokenReplay == false && digestFailed?.mutedByShield == true, "Cycle 11 UF-29 failed goal blocks zero-token replay, maps to pilotRose, and mutes under Game Shield")
        check(GoalDigestArbiter.parse(["active": false, "headline": "Ignored"]) == nil, "Cycle 11 UF-29 inactive goal digest clears cleanly")

        var statusC11 = statusC10
        statusC11.goalDigest = digestPlain
        let c11Bytes = try encoder.encode(statusC11)
        let decodedC11 = try JSONDecoder().decode(RemoteStatus.self, from: c11Bytes)
        check(decodedC11.goalDigest == digestPlain, "Cycle 11 RemoteStatus roundtrips goalDigest cleanly")

        // Cycle 12: UF-30 "What Changed?" Diff & 1-Tap Selective Rollback Sheet
        let diffSheet = ChangeDiffBroker.parse([
            "goal_id": "goal-50",
            "headline": "What Pilot changed",
            "items": [
                [
                    "item_id": "chg-1",
                    "category": "file",
                    "title": "Renamed budget.csv",
                    "detail": "Moved out of /Users/demo/Desktop/config.toml with sk-live-secret123",
                    "reversible": true,
                ],
                [
                    "item_id": "chg-2",
                    "category": "setting",
                    "title": "Muted notifications",
                    "detail": "Enabled quiet mode on box.tailnet.ts.net",
                    "reversible": true,
                ],
                [
                    "item_id": "chg-3",
                    "category": "action",
                    "title": "Sent invoice email",
                    "detail": "Delivered message",
                    "reversible": true,
                    "committing": true,
                    "committing_reason": "Already sent",
                ],
            ],
        ])
        check(diffSheet != nil && diffSheet?.items.count == 3 && diffSheet?.reversibleCount == 2 && diffSheet?.irreversibleCount == 1 && diffSheet?.canUndoAll == true, "Cycle 12 UF-30 parses 2 reversible + 1 committing irreversible item")
        check(diffSheet?.compactBadge == "3 changes | 2 undo" && diffSheet?.palette == "pilotSky", "Cycle 12 UF-30 compact badge and Pip pilotSky palette match")
        let item0 = diffSheet?.items[0]
        check(!(item0?.detail.contains("/Users/demo") ?? true) && !(item0?.detail.contains("sk-live-secret123") ?? true) && !(item0?.detail.contains("config.toml") ?? true), "Cycle 12 UF-30 scrubs personal paths, secrets, and sensitive filenames")
        let item1 = diffSheet?.items[1]
        check(!(item1?.detail.contains(".ts.net") ?? true), "Cycle 12 UF-30 scrubs tailnet hosts")
        let item2 = diffSheet?.items[2]
        check(item2?.reversible == false && item2?.canUndoNow == false && item2?.palette == "pilotViolet" && item2?.statusBadge == "Can't undo", "Cycle 12 UF-30 forces committing item fail-closed to Can't undo in muted pilotViolet")
        check(ChangeDiffBroker.canUndo(itemID: "chg-1", in: diffSheet).allowed == true, "Cycle 12 UF-30 allows selective undo on reversible item")
        check(ChangeDiffBroker.canUndo(itemID: "chg-3", in: diffSheet) == (false, "item_not_reversible"), "Cycle 12 UF-30 blocks selective undo on committing item fail-closed")
        let afterOneUndo = ChangeDiffBroker.markUndone(itemID: "chg-1", in: diffSheet!)
        check(afterOneUndo.reversibleCount == 1 && ChangeDiffBroker.canUndo(itemID: "chg-1", in: afterOneUndo) == (false, "item_already_undone"), "Cycle 12 UF-30 tracks per-item undone state")
        let afterAllUndo = ChangeDiffBroker.markAllReversibleUndone(in: afterOneUndo)
        check(afterAllUndo.reversibleCount == 0 && afterAllUndo.canUndoAll == false && afterAllUndo.palette == "pilotViolet" && ChangeDiffBroker.canUndoAll(in: afterAllUndo) == (false, "no_reversible_changes"), "Cycle 12 UF-30 Undo All marks only reversible items undone and clears Undo All")

        var undoGuard = PhoneRemoteCommandGuard(sessionEpoch: 3)
        let undoSeq = RemoteQuickSequencer(deviceID: "iphone-duo", sessionEpoch: 3)
        let pktUndoItem = undoSeq.build(.undoChangeItem(itemID: "chg-1"), nowMs: 1_700_000_000_000)
        check(pktUndoItem?.command == "undo_item" && pktUndoItem?.steerText == "chg-1", "Cycle 12 UF-30 sequencer builds undo_item command")
        if let p = pktUndoItem {
            if case .execute(let cmd, let steer, _, _) = undoGuard.process(deviceID: p.deviceID, sessionEpoch: p.sessionEpoch, cmdSeq: p.cmdSeq, sentMs: p.sentMs, command: p.command, steerText: p.steerText, nowMs: 1_700_000_000_100) {
                check(cmd == "undo_item" && steer == "chg-1", "Cycle 12 UF-30 guard accepts valid undo_item")
            } else {
                check(false, "Cycle 12 UF-30 guard should accept valid undo_item")
            }
        }
        let pktUndoAll = undoSeq.build(.undoAllChanges, nowMs: 1_700_000_000_200)
        check(pktUndoAll?.command == "undo_all", "Cycle 12 UF-30 sequencer builds undo_all command")
        if let p = pktUndoAll {
            if case .execute(let cmd, _, _, _) = undoGuard.process(deviceID: p.deviceID, sessionEpoch: p.sessionEpoch, cmdSeq: p.cmdSeq, sentMs: p.sentMs, command: p.command, nowMs: 1_700_000_000_300) {
                check(cmd == "undo_all", "Cycle 12 UF-30 guard accepts valid undo_all")
            } else {
                check(false, "Cycle 12 UF-30 guard should accept valid undo_all")
            }
        }

        var statusC12 = statusC11
        statusC12.changeDiff = diffSheet
        let c12Bytes = try encoder.encode(statusC12)
        let decodedC12 = try JSONDecoder().decode(RemoteStatus.self, from: c12Bytes)
        check(decodedC12.changeDiff == diffSheet, "Cycle 12 RemoteStatus roundtrips changeDiff cleanly")

        // Cycle 13: UF-31 Full-Duplex Live Voice + Screen Barge-In Rail
        let railWorking = DuplexVoiceRailArbiter.parse([
            "state": "working_while_talking",
            "live_transcript": "Check /Users/demo/notes.txt with sk-live-secret123",
            "active_step": "Scrolling Safari on box.tailnet.ts.net",
            "generation": 4,
        ])
        check(railWorking != nil && railWorking?.state == "working_while_talking" && railWorking?.stateLabel == "Working while talking" && railWorking?.palette == "pilotSky" && railWorking?.committingHeldUntilSpeechEnd == true, "Cycle 13 UF-31 working_while_talking rail maps to pilotSky with committing hold active")
        check(!(railWorking?.liveTranscript.contains("/Users/demo") ?? true) && !(railWorking?.liveTranscript.contains("sk-live-secret123") ?? true) && !(railWorking?.activeStep.contains(".ts.net") ?? true), "Cycle 13 UF-31 scrubs paths, secrets, and tailnet hosts")

        // Risky committing verb in live speech auto-promotes rail to holding_risky_step in pilotRose
        let railCommit = DuplexVoiceRailArbiter.parse([
            "state": "working_while_talking",
            "live_transcript": "Actually wait before you send that invoice",
            "active_step": "Preparing message",
            "generation": 5,
        ])
        check(railCommit?.state == "holding_risky_step" && railCommit?.stateLabel == "Holding risky step" && railCommit?.palette == "pilotRose" && railCommit?.committingHeldUntilSpeechEnd == true, "Cycle 13 UF-31 risky verb auto-promotes rail to holding_risky_step and guarantees commit hold")

        let railSuperseded = DuplexVoiceRailArbiter.applyBargeIn(to: railWorking)
        check(railSuperseded.state == "superseded" && railSuperseded.stateLabel == "Superseded" && railSuperseded.palette == "pilotViolet" && railSuperseded.generation == 5 && railSuperseded.committingHeldUntilSpeechEnd == true, "Cycle 13 UF-31 barge-in transitions rail to Superseded in pilotViolet")
        let railHeld = DuplexVoiceRailArbiter.applyHoldCommit(to: railWorking)
        check(railHeld.state == "holding_risky_step" && railHeld.palette == "pilotRose" && railHeld.committingHeldUntilSpeechEnd == true, "Cycle 13 UF-31 hold_commit locks rail into Holding risky step in pilotRose")

        let railQuiet = DuplexVoiceRailArbiter.parse(["state": "listening", "live_transcript": "open calendar"], focusShield: activeFocusShield, gameShield: nil)
        check(railQuiet?.state == "quiet" && railQuiet?.stateLabel == "Quiet" && railQuiet?.palette == "pilotViolet" && railQuiet?.committingHeldUntilSpeechEnd == true, "Cycle 13 UF-31 Focus Shield transitions non-risky rail to Quiet without dropping committing hold")

        var duplexGuard = PhoneRemoteCommandGuard(sessionEpoch: 4)
        let duplexSeq = RemoteQuickSequencer(deviceID: "iphone-duo", sessionEpoch: 4)
        let pktBarge = duplexSeq.build(.bargeIn, nowMs: 1_700_000_000_000)
        let pktHold = duplexSeq.build(.holdCommit, nowMs: 1_700_000_000_100)
        check(pktBarge?.command == "barge_in" && pktHold?.command == "hold_commit", "Cycle 13 UF-31 sequencer builds barge_in and hold_commit commands")
        if let p = pktBarge {
            if case .execute(let cmd, _, _, _) = duplexGuard.process(deviceID: p.deviceID, sessionEpoch: p.sessionEpoch, cmdSeq: p.cmdSeq, sentMs: p.sentMs, command: p.command, nowMs: 1_700_000_000_050) {
                check(cmd == "barge_in", "Cycle 13 UF-31 guard accepts barge_in")
            } else { check(false, "Cycle 13 UF-31 guard should accept barge_in") }
        }
        if let p = pktHold {
            if case .execute(let cmd, _, _, _) = duplexGuard.process(deviceID: p.deviceID, sessionEpoch: p.sessionEpoch, cmdSeq: p.cmdSeq, sentMs: p.sentMs, command: p.command, nowMs: 1_700_000_000_150) {
                check(cmd == "hold_commit", "Cycle 13 UF-31 guard accepts hold_commit")
            } else { check(false, "Cycle 13 UF-31 guard should accept hold_commit") }
        }

        var statusC13 = statusC12
        statusC13.duplexVoiceRail = railCommit
        let c13Bytes = try encoder.encode(statusC13)
        let decodedC13 = try JSONDecoder().decode(RemoteStatus.self, from: c13Bytes)
        check(decodedC13.duplexVoiceRail == railCommit, "Cycle 13 RemoteStatus roundtrips duplexVoiceRail cleanly")

        if failures > 0 {
            print("RemoteQuickControlChecks: \(failures) failure(s)")
            exit(1)
        }
        print("RemoteQuickControl checks passed (incl. E2E guard, local-models, efficiency, Hub admin sync, #307, DUO-01, #318, UF-23, UF-16, UF-24, UF-25, UF-26, #368, UF-27, AF-30, Speedometer, AF-43 GameShield, UF-29 GoalDigest, UF-30 WhatChanged, UF-31 DuplexRail)")
    }
}
