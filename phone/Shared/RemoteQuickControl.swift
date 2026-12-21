import Foundation

/// Authenticated iPhone / Apple Watch quick-control packet (`UF-17`).
/// Wire-identical between `PilotLink` (`.quickCommand`) and `POST /ui/phone-command`.
struct RemoteQuickCommand: Codable, Equatable, Sendable {
    let deviceID: String
    let sessionEpoch: UInt64
    let cmdSeq: UInt64
    let sentMs: UInt64
    let command: String
    var steerText: String? = nil
    var holdID: UInt64? = nil

    enum CodingKeys: String, CodingKey {
        case deviceID = "device_id"
        case sessionEpoch = "session_epoch"
        case cmdSeq = "cmd_seq"
        case sentMs = "sent_ms"
        case command
        case steerText = "steer_text"
        case holdID = "hold_id"
    }
}

/// Compact `<= 256 B` acknowledgement returned by `POST /ui/phone-command` and `PhoneBridge`.
struct RemoteQuickAck: Codable, Equatable, Sendable {
    let ok: Bool
    let seq: UInt64
    let status: String
}

/// Compact per-device Fleet Health card mirrored to iPhone Duo (`UF-18`).
struct RemoteFleetNode: Codable, Equatable, Sendable, Identifiable {
    let name: String
    let os: String
    let grade: String
    var version: String? = nil
    var latencyMs: Int? = nil
    var fixHint: String? = nil

    var id: String { "\(name)|\(os)" }
}

/// Compact recent completed goal receipt mirrored to iPhone Duo (`UF-13`).
struct RemoteGoalReceipt: Codable, Equatable, Sendable, Identifiable {
    let goalID: String
    let label: String
    let badge: String
    var canZeroTokenReplay: Bool = false

    var id: String { goalID }
}

/// Compact verified local AI model card mirrored from Hub `GET /ui/local-models` (`UF-15`).
struct RemoteLocalModel: Codable, Equatable, Sendable, Identifiable {
    let key: String
    let badgeLine: String
    let selectable: Bool
    let isActive: Bool
    var blockReason: String? = nil
    var integrityVerified: Bool = false
    var provenanceStatus: String? = nil

    var id: String { key }
}

/// Snapshot of verified local models and active pin mirrored to iPhone Duo.
struct RemoteLocalInventory: Codable, Equatable, Sendable {
    var activeKey: String? = nil
    var fellBackFromPin: Bool = false
    var savingsPill: String = ""
    var cards: [RemoteLocalModel] = []
}

/// Compact 7-day local-vs-cloud efficiency ledger summary mirrored from `GET /ui/efficiency` (`UF-19`).
struct RemoteEfficiencySummary: Codable, Equatable, Sendable {
    var savingsPill: String = ""
    var weeklyBadge: String = ""
    var localFreeTurns: Int = 0
    var totalTurns: Int = 0
    var localFreePct: Int = 0
    var totalTokensSaved: UInt64 = 0
    var zeroTokenReplays: Int = 0
    var activeModelDisplay: String? = nil
}

/// Loopback-only host administration request for `POST /ui/phone-admin`.
struct RemoteHubAdminRequest: Codable, Equatable, Sendable {
    var advanceEpoch: UInt64? = nil
    var setHoldID: UInt64? = nil

    enum CodingKeys: String, CodingKey {
        case advanceEpoch = "advance_epoch"
        case setHoldID = "set_hold_id"
    }
}

/// Parsed response from `POST /ui/phone-admin` keeping Companion and Hub gates synchronized.
struct RemoteHubAdminState: Equatable, Sendable {
    let ok: Bool
    let status: String
    let sessionEpoch: UInt64?
    let activeHoldID: UInt64?
}

/// Pure-Foundation JSON parsers matching Rust Hub `GET /ui/local-models`,
/// `GET /ui/efficiency`, `goal_progress.efficiency`, and `POST /ui/phone-admin`.
enum RemoteHubTelemetryParser {
    static func parseLocalInventory(from data: Data) -> RemoteLocalInventory? {
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        return parseLocalInventory(root)
    }

    static func parseLocalInventory(_ root: [String: Any]) -> RemoteLocalInventory? {
        guard let rawCards = root["cards"] as? [[String: Any]] else {
            return nil
        }
        let cards: [RemoteLocalModel] = rawCards.prefix(8).compactMap { item in
            guard let key = item["key"] as? String, !key.isEmpty,
                  let badge = item["badge_line"] as? String else {
                return nil
            }
            let prov = item["provenance_status"] as? String
            let verified = (item["integrity_verified"] as? Bool) ?? (prov == "verified_sha256")
            return RemoteLocalModel(
                key: String(key.prefix(64)),
                badgeLine: String(badge.prefix(72)),
                selectable: item["selectable"] as? Bool ?? false,
                isActive: item["is_active"] as? Bool ?? false,
                blockReason: (item["block_reason"] as? String).map { String($0.prefix(96)) },
                integrityVerified: verified,
                provenanceStatus: prov.map { String($0.prefix(32)) }
            )
        }
        let activeKey = (root["active_key"] as? String).flatMap { $0.isEmpty ? nil : String($0.prefix(64)) }
        let fellBack = root["fell_back_from_pin"] as? Bool ?? false
        let pill = String((root["savings_pill"] as? String ?? "").prefix(72))
        return RemoteLocalInventory(
            activeKey: activeKey,
            fellBackFromPin: fellBack,
            savingsPill: pill,
            cards: cards
        )
    }

    static func parseEfficiency(from data: Data) -> RemoteEfficiencySummary? {
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        return parseEfficiency(root)
    }

    static func parseEfficiency(_ root: [String: Any]) -> RemoteEfficiencySummary? {
        let weekly = root["weekly"] as? [String: Any]
        let turn = root["turn"] as? [String: Any]
        guard weekly != nil || turn != nil else { return nil }
        let weeklyBadge = String(((weekly?["badge_line"] as? String)
            ?? (turn?["weekly_badge"] as? String) ?? "").prefix(72))
        let localFree = (weekly?["local_free_turns"] as? NSNumber)?.intValue
            ?? (turn?["local_free_turns"] as? NSNumber)?.intValue ?? 0
        let total = (weekly?["total_turns"] as? NSNumber)?.intValue
            ?? (turn?["total_turns"] as? NSNumber)?.intValue ?? 0
        let pct = (weekly?["local_free_pct"] as? NSNumber)?.intValue
            ?? (turn?["weekly_local_free_pct"] as? NSNumber)?.intValue
            ?? (total > 0 ? min(100, (localFree * 100) / total) : 0)
        let saved = (weekly?["total_tokens_saved"] as? NSNumber)?.uint64Value
            ?? (turn?["weekly_tokens_saved"] as? NSNumber)?.uint64Value
            ?? (turn?["saved_tokens"] as? NSNumber)?.uint64Value ?? 0
        let replays = (weekly?["zero_token_replays"] as? NSNumber)?.intValue ?? 0
        let model = (turn?["model_display"] as? String).flatMap { $0.isEmpty ? nil : String($0.prefix(48)) }
        let pill = !weeklyBadge.isEmpty
            ? weeklyBadge
            : (total > 0 ? "Local \(localFree)/\(total) free" : "")
        return RemoteEfficiencySummary(
            savingsPill: pill,
            weeklyBadge: weeklyBadge,
            localFreeTurns: max(0, localFree),
            totalTurns: max(0, total),
            localFreePct: max(0, min(100, pct)),
            totalTokensSaved: saved,
            zeroTokenReplays: max(0, replays),
            activeModelDisplay: model
        )
    }

    static func parseGoalEfficiency(_ eff: [String: Any]) -> RemoteEfficiencySummary? {
        let weeklyBadge = String((eff["weekly_badge"] as? String ?? "").prefix(72))
        let footer = String((eff["footer"] as? String ?? "").prefix(72))
        let localFree = (eff["local_free_turns"] as? NSNumber)?.intValue ?? 0
        let total = (eff["total_turns"] as? NSNumber)?.intValue ?? 0
        let pct = (eff["weekly_local_free_pct"] as? NSNumber)?.intValue
            ?? (total > 0 ? min(100, (localFree * 100) / total) : 0)
        let saved = (eff["weekly_tokens_saved"] as? NSNumber)?.uint64Value
            ?? (eff["saved_tokens"] as? NSNumber)?.uint64Value ?? 0
        let model = (eff["model_display"] as? String).flatMap { $0.isEmpty ? nil : String($0.prefix(48)) }
        let pill = !weeklyBadge.isEmpty ? weeklyBadge : footer
        guard !pill.isEmpty || total > 0 || saved > 0 || model != nil else { return nil }
        return RemoteEfficiencySummary(
            savingsPill: pill,
            weeklyBadge: weeklyBadge,
            localFreeTurns: max(0, localFree),
            totalTurns: max(0, total),
            localFreePct: max(0, min(100, pct)),
            totalTokensSaved: saved,
            zeroTokenReplays: 0,
            activeModelDisplay: model
        )
    }

    static func parseAdminState(from data: Data) -> RemoteHubAdminState? {
        guard let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        let ok = root["ok"] as? Bool ?? false
        let status = root["status"] as? String ?? ""
        let gate = root["phone_remote_gate"] as? [String: Any]
        let epoch = (gate?["session_epoch"] as? NSNumber)?.uint64Value
        let holdID = (gate?["active_hold_id"] as? NSNumber)?.uint64Value
        return RemoteHubAdminState(ok: ok, status: status, sessionEpoch: epoch, activeHoldID: holdID)
    }
}

/// Thread-safe monotonic command sequencer for `UF-17` bi-directional control.
/// Enforces:
/// - `stop` always builds at 0 ms (never blocked by stale epoch or validation).
/// - Strictly increasing `cmd_seq` per `session_epoch`.
/// - `quick_steer` strips control bytes, collapses whitespace, and caps at 160 chars.
/// - `confirm_countdown` fails closed unless `hold_id > 0` and `sent_ms > 0`.
final class RemoteQuickSequencer: @unchecked Sendable {
    enum Action: Equatable, Sendable {
        case stop
        case pause
        case resume
        case undo
        case quickSteer(String)
        case confirmCountdown(holdID: UInt64)
        case injectConstraint(String)
        case selectLocalModel(String)
        case launchRecipe(recipeID: String, slots: [String] = [])
        case handoffSession(targetNode: String, leaseEpoch: UInt64)
        case reconnectFleetPeer(nodeID: String)
        case undoChangeItem(itemID: String)
        case undoAllChanges
        case bargeIn
        case holdCommit
        case privacyWipe
        case toggleZeroRetention(enabled: Bool)
        case selectModelRoute(String)
        case setEffortTier(String)
        case setStreamQuality(String)
        case pauseScreenStream(paused: Bool)
        case retryLastStep(stepID: String)
        case skipBlockedStep(stepID: String)
        case approveCommitGate(gateID: String, holdMs: Int)
        case denyCommitGate(gateID: String)
        case setLocalFirstMode(enabled: Bool)
    }

    static let maxSteerChars = 160
    static let maxDeviceIDChars = 64
    static let maxLocalKeyChars = 64

    private let lock = NSLock()
    private let deviceID: String
    private var sessionEpoch: UInt64
    private var nextSeq: UInt64 = 1

    init(deviceID: String, sessionEpoch: UInt64 = 1) {
        self.deviceID = Self.sanitizeDeviceID(deviceID)
        self.sessionEpoch = max(1, sessionEpoch)
    }

    static func sanitizeDeviceID(_ raw: String) -> String {
        let cleaned = raw.unicodeScalars.filter { scalar in
            scalar.isASCII && scalar.value >= 0x21 && scalar.value <= 0x7e
        }
        let text = String(String.UnicodeScalarView(cleaned).prefix(maxDeviceIDChars))
        return text.isEmpty ? "iphone-duo" : text
    }

    static func sanitizeSteer(_ raw: String) -> String? {
        if raw.utf8.contains(where: { $0 < 0x20 || $0 == 0x7f }) {
            return nil
        }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard !collapsed.isEmpty else { return nil }
        if collapsed.count <= maxSteerChars {
            return collapsed
        }
        return String(collapsed.prefix(maxSteerChars))
    }

    /// Validates a local model key (`""` means Auto best verified local; otherwise ASCII `[A-Za-z0-9._-]`).
    static func sanitizeLocalModelKey(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return "" }
        guard trimmed.count <= maxLocalKeyChars else { return nil }
        let valid = trimmed.unicodeScalars.allSatisfy { scalar in
            (scalar.value >= 0x30 && scalar.value <= 0x39)
                || (scalar.value >= 0x41 && scalar.value <= 0x5a)
                || (scalar.value >= 0x61 && scalar.value <= 0x7a)
                || scalar == "-" || scalar == "_" || scalar == "."
        }
        return valid ? trimmed : nil
    }

    /// Validates a universal model route ID (`auto_smart`, `local_holo4`, or Hub-advertised route ID).
    static func sanitizeModelRouteID(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= maxLocalKeyChars, !trimmed.contains("..") else { return nil }
        if DuoHandoffBroker.looksLikeRawSecret(trimmed) { return nil }
        let valid = trimmed.unicodeScalars.allSatisfy { scalar in
            scalar.isASCII && (
                (scalar.value >= 0x30 && scalar.value <= 0x39)
                || (scalar.value >= 0x41 && scalar.value <= 0x5a)
                || (scalar.value >= 0x61 && scalar.value <= 0x7a)
                || scalar == "-" || scalar == "_" || scalar == "." || scalar == ":" || scalar == "/"
            )
        }
        return valid ? trimmed : nil
    }

    /// Validates effort tier strictly (`fast`, `balanced`, `deep`).
    static func sanitizeEffortTier(_ raw: String) -> String? {
        let norm = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch norm {
        case "fast", "balanced", "deep":
            return norm
        default:
            return nil
        }
    }

    /// Validates stream quality tier strictly (`auto`, `saver`, `crisp`).
    static func sanitizeStreamQuality(_ raw: String) -> String? {
        let norm = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch norm {
        case "auto", "saver", "crisp":
            return norm
        default:
            return nil
        }
    }

    static func currentEpochMs() -> UInt64 {
        let ms = Date().timeIntervalSince1970 * 1000.0
        return ms > 0 ? UInt64(ms) : 0
    }

    var currentEpoch: UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return sessionEpoch
    }

    /// Synchronizes to a higher `session_epoch` advertised by the Mac Hub/Companion.
    /// Resets `nextSeq` back to 1 when the epoch advances.
    @discardableResult
    func syncEpoch(_ epoch: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard epoch > sessionEpoch else { return false }
        sessionEpoch = epoch
        nextSeq = 1
        return true
    }

    /// Resets monotonic state on a fresh connection when starting a new session.
    func reset(sessionEpoch: UInt64 = 1) {
        lock.lock()
        defer { lock.unlock() }
        self.sessionEpoch = max(1, sessionEpoch)
        self.nextSeq = 1
    }

    func build(_ action: Action, nowMs: UInt64? = nil) -> RemoteQuickCommand? {
        let sent = nowMs ?? Self.currentEpochMs()
        lock.lock()
        defer { lock.unlock() }

        switch action {
        case .stop:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "stop"
            )
        case .pause:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "pause"
            )
        case .resume:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "resume"
            )
        case .undo:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "undo"
            )
        case .quickSteer(let raw):
            guard let clean = Self.sanitizeSteer(raw) else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "quick_steer",
                steerText: clean
            )
        case .injectConstraint(let raw):
            guard let clean = Self.sanitizeSteer(raw) else { return nil }
            let prefixed = clean.lowercased().hasPrefix("constraint:") ? clean : "Constraint: \(clean)"
            let clipped = prefixed.count <= Self.maxSteerChars ? prefixed : String(prefixed.prefix(Self.maxSteerChars))
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "quick_steer",
                steerText: clipped
            )
        case .confirmCountdown(let holdID):
            guard holdID > 0, sent > 0 else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "confirm_countdown",
                holdID: holdID
            )
        case .selectLocalModel(let rawKey):
            guard let cleanKey = Self.sanitizeLocalModelKey(rawKey) else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "select_local_model",
                steerText: cleanKey
            )
        case .launchRecipe(let rawID, let rawSlots):
            let cleanID = GoalRecipeGuard.sanitizeID(rawID)
            guard !cleanID.isEmpty else { return nil }
            let joinedSlots = rawSlots.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.joined(separator: "\u{1f}")
            let payload = rawSlots.isEmpty ? cleanID : "\(cleanID)|\(joinedSlots)"
            guard payload.count <= Self.maxSteerChars,
                  !payload.utf8.contains(where: { ($0 < 0x20 && $0 != 0x1f) || $0 == 0x7f }) else {
                return nil
            }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "launch_recipe",
                steerText: payload
            )
        case .handoffSession(let rawTarget, let leaseEpoch):
            let cleanTarget = GoalRecipeGuard.sanitizeID(rawTarget)
            guard !cleanTarget.isEmpty, leaseEpoch > 0 else { return nil }
            let payload = "\(cleanTarget)@\(leaseEpoch)"
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "handoff_session",
                steerText: payload
            )
        case .reconnectFleetPeer(let rawNodeID):
            let cleanNode = GoalRecipeGuard.sanitizeID(rawNodeID)
            guard !cleanNode.isEmpty else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "reconnect_fleet_peer",
                steerText: cleanNode
            )
        case .undoChangeItem(let rawItemID):
            let cleanItem = GoalRecipeGuard.sanitizeID(rawItemID)
            guard !cleanItem.isEmpty else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "undo_item",
                steerText: cleanItem
            )
        case .undoAllChanges:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "undo_all"
            )
        case .bargeIn:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "barge_in"
            )
        case .holdCommit:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "hold_commit"
            )
        case .privacyWipe:
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "privacy_wipe"
            )
        case .toggleZeroRetention(let enabled):
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "toggle_zero_retention",
                steerText: enabled ? "on" : "off"
            )
        case .selectModelRoute(let rawRoute):
            guard let cleanRoute = Self.sanitizeModelRouteID(rawRoute) else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "select_model_route",
                steerText: cleanRoute
            )
        case .setEffortTier(let rawTier):
            guard let cleanTier = Self.sanitizeEffortTier(rawTier) else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "set_effort_tier",
                steerText: cleanTier
            )
        case .setStreamQuality(let rawTier):
            guard let cleanTier = Self.sanitizeStreamQuality(rawTier) else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "set_stream_quality",
                steerText: cleanTier
            )
        case .pauseScreenStream(let paused):
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "pause_screen_stream",
                steerText: paused ? "pause" : "resume"
            )
        case .retryLastStep(let rawStepID):
            let cleanID = GoalRecipeGuard.sanitizeID(rawStepID)
            guard !cleanID.isEmpty else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "retry_last_step",
                steerText: cleanID
            )
        case .skipBlockedStep(let rawStepID):
            let cleanID = GoalRecipeGuard.sanitizeID(rawStepID)
            guard !cleanID.isEmpty else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "skip_blocked_step",
                steerText: cleanID
            )
        case .approveCommitGate(let rawGateID, let holdMs):
            let cleanID = GoalRecipeGuard.sanitizeID(rawGateID)
            guard !cleanID.isEmpty,
                  sent > 0,
                  holdMs >= CommitGatePreviewArbiter.minHoldMs,
                  holdMs <= 30_000 else {
                return nil
            }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "approve_commit_gate",
                steerText: "\(cleanID)@\(holdMs)"
            )
        case .denyCommitGate(let rawGateID):
            let cleanID = GoalRecipeGuard.sanitizeID(rawGateID)
            guard !cleanID.isEmpty else { return nil }
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "deny_commit_gate",
                steerText: cleanID
            )
        case .setLocalFirstMode(let enabled):
            let seq = nextSeq
            nextSeq &+= 1
            return RemoteQuickCommand(
                deviceID: deviceID,
                sessionEpoch: sessionEpoch,
                cmdSeq: seq,
                sentMs: sent,
                command: "set_local_first_mode",
                steerText: enabled ? "on" : "off"
            )
        }
    }

    func buildHandoffLink(_ url: String, origin: RemoteDeviceOrigin = .iphoneDuo, nowMs: UInt64? = nil) -> RemoteHandoffItem? {
        let trimmed = url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard DuoHandoffBroker.isValidHttpUrl(trimmed) else { return nil }
        let sent = nowMs ?? Self.currentEpochMs()
        lock.lock()
        let seq = nextSeq
        nextSeq &+= 1
        let epoch = sessionEpoch
        let dev = deviceID
        lock.unlock()
        return RemoteHandoffItem(
            kind: .link,
            origin: origin,
            deviceID: dev,
            sessionEpoch: epoch,
            cmdSeq: seq,
            sentMs: sent,
            url: trimmed
        )
    }

    func buildHandoffSnippet(
        _ text: String,
        concealedPasteboard: Bool = false,
        explicitUserOverride: Bool = false,
        origin: RemoteDeviceOrigin = .iphoneDuo,
        nowMs: UInt64? = nil
    ) -> RemoteHandoffItem? {
        guard !concealedPasteboard else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, text.utf8.count <= DuoHandoffBroker.maxSnippetBytes else { return nil }
        if text.utf8.contains(where: { $0 < 0x20 && $0 != 0x0a && $0 != 0x0d && $0 != 0x09 }) { return nil }
        if !explicitUserOverride && DuoHandoffBroker.looksLikeRawSecret(text) { return nil }
        let sent = nowMs ?? Self.currentEpochMs()
        lock.lock()
        let seq = nextSeq
        nextSeq &+= 1
        let epoch = sessionEpoch
        let dev = deviceID
        lock.unlock()
        return RemoteHandoffItem(
            kind: .snippet,
            origin: origin,
            deviceID: dev,
            sessionEpoch: epoch,
            cmdSeq: seq,
            sentMs: sent,
            text: text,
            concealedPasteboard: concealedPasteboard,
            explicitUserOverride: explicitUserOverride
        )
    }

    func buildHandoffScreenshot(
        mime: String,
        data: Data,
        origin: RemoteDeviceOrigin = .iphoneDuo,
        nowMs: UInt64? = nil
    ) -> RemoteHandoffItem? {
        guard !data.isEmpty, data.count <= DuoHandoffBroker.maxImageBytes,
              DuoHandoffBroker.magicMatches(mime: mime, data: data) else { return nil }
        let sent = nowMs ?? Self.currentEpochMs()
        lock.lock()
        let seq = nextSeq
        nextSeq &+= 1
        let epoch = sessionEpoch
        let dev = deviceID
        lock.unlock()
        return RemoteHandoffItem(
            kind: .screenshot,
            origin: origin,
            deviceID: dev,
            sessionEpoch: epoch,
            cmdSeq: seq,
            sentMs: sent,
            imageMime: mime,
            imageData: data
        )
    }

    func buildLaunchGoal(
        transcript: String,
        origin: RemoteDeviceOrigin = .iphoneDuo,
        nowMs: UInt64? = nil
    ) -> RemoteHandoffItem? {
        guard origin != .macHub else { return nil }
        guard case .valid(let normalized) = DuoHandoffBroker.normalizeVoiceTranscript(transcript) else {
            return nil
        }
        let sent = nowMs ?? Self.currentEpochMs()
        guard sent > 0 else { return nil }
        lock.lock()
        let seq = nextSeq
        nextSeq &+= 1
        let epoch = sessionEpoch
        let dev = deviceID
        lock.unlock()
        return RemoteHandoffItem(
            kind: .launchGoal,
            origin: origin,
            deviceID: dev,
            sessionEpoch: epoch,
            cmdSeq: seq,
            sentMs: sent,
            transcript: normalized
        )
    }
}

/// Optional direct HTTP sender for `POST /ui/phone-command` (`UF-17`),
/// loopback host sync (`POST /ui/phone-admin`), and telemetry (`GET /ui/local-models`, `GET /ui/efficiency`).
enum RemoteHubCommandClient {
    static func makeRequest(baseURL: URL, bearerToken: String?, packet: RemoteQuickCommand) throws -> URLRequest {
        let endpoint = baseURL.appendingPathComponent("ui").appendingPathComponent("phone-command")
        var req = URLRequest(url: endpoint)
        req.httpMethod = "POST"
        req.timeoutInterval = 4.0
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let token = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        req.httpBody = try encoder.encode(packet)
        return req
    }

    static func makeAdminRequest(baseURL: URL, bearerToken: String? = nil, request: RemoteHubAdminRequest) throws -> URLRequest {
        let endpoint = baseURL.appendingPathComponent("ui").appendingPathComponent("phone-admin")
        var req = URLRequest(url: endpoint)
        req.httpMethod = "POST"
        req.timeoutInterval = 2.5
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let token = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        req.httpBody = try encoder.encode(request)
        return req
    }

    static func makeLocalModelsRequest(baseURL: URL, bearerToken: String? = nil) -> URLRequest {
        let endpoint = baseURL.appendingPathComponent("ui").appendingPathComponent("local-models")
        var req = URLRequest(url: endpoint)
        req.httpMethod = "GET"
        req.timeoutInterval = 3.0
        req.cachePolicy = .reloadIgnoringLocalCacheData
        if let token = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        return req
    }

    static func makeEfficiencyRequest(baseURL: URL, bearerToken: String? = nil) -> URLRequest {
        let endpoint = baseURL.appendingPathComponent("ui").appendingPathComponent("efficiency")
        var req = URLRequest(url: endpoint)
        req.httpMethod = "GET"
        req.timeoutInterval = 3.0
        req.cachePolicy = .reloadIgnoringLocalCacheData
        if let token = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        return req
    }

    static func makeFleetReconnectRequest(baseURL: URL, bearerToken: String? = nil, nodeID: String) throws -> URLRequest {
        let cleanID = GoalRecipeGuard.sanitizeID(nodeID)
        let endpoint = baseURL.appendingPathComponent("ui").appendingPathComponent("fleet-reconnect")
        var req = URLRequest(url: endpoint)
        req.httpMethod = "POST"
        req.timeoutInterval = 3.0
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let token = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        req.httpBody = try JSONSerialization.data(withJSONObject: ["node_id": cleanID], options: [.sortedKeys])
        return req
    }

    static func reconnectFleetPeer(baseURL: URL, bearerToken: String? = nil, nodeID: String, session: URLSession = .shared) async throws -> Bool {
        let req = try makeFleetReconnectRequest(baseURL: baseURL, bearerToken: bearerToken, nodeID: nodeID)
        let (_, resp) = try await session.data(for: req)
        return (resp as? HTTPURLResponse)?.statusCode == 200
    }

    static func send(baseURL: URL, bearerToken: String?, packet: RemoteQuickCommand, session: URLSession = .shared) async throws -> RemoteQuickAck {
        let req = try makeRequest(baseURL: baseURL, bearerToken: bearerToken, packet: packet)
        let (data, _) = try await session.data(for: req)
        return try JSONDecoder().decode(RemoteQuickAck.self, from: data)
    }

    static func syncAdmin(baseURL: URL, bearerToken: String? = nil, request: RemoteHubAdminRequest, session: URLSession = .shared) async throws -> RemoteHubAdminState? {
        let req = try makeAdminRequest(baseURL: baseURL, bearerToken: bearerToken, request: request)
        let (data, _) = try await session.data(for: req)
        return RemoteHubTelemetryParser.parseAdminState(from: data)
    }

    static func fetchLocalInventory(baseURL: URL, bearerToken: String? = nil, session: URLSession = .shared) async throws -> RemoteLocalInventory? {
        let req = makeLocalModelsRequest(baseURL: baseURL, bearerToken: bearerToken)
        let (data, _) = try await session.data(for: req)
        return RemoteHubTelemetryParser.parseLocalInventory(from: data)
    }

    static func fetchEfficiency(baseURL: URL, bearerToken: String? = nil, session: URLSession = .shared) async throws -> RemoteEfficiencySummary? {
        let req = makeEfficiencyRequest(baseURL: baseURL, bearerToken: bearerToken)
        let (data, _) = try await session.data(for: req)
        return RemoteHubTelemetryParser.parseEfficiency(from: data)
    }
}

/// Monotonic, replay-safe iPhone/Watch remote quick-control gate (`UF-17`),
/// mirroring Rust `phone_mirror::RemoteControlGate` on both Companion and shared Swift checks.
struct PhoneRemoteCommandGuard: Sendable {
    enum Outcome: Equatable, Sendable {
        case executeImmediateStop(ack: String)
        case execute(command: String, steer: String?, holdID: UInt64?, ack: String)
        case reject(reason: String, ack: String)
    }
    private(set) var sessionEpoch: UInt64
    private(set) var activeHoldID: UInt64?
    private var lastSeqByDevice: [String: (seq: UInt64, seenMs: UInt64)] = [:]
    private let maxDevices = 16
    private let maxConfirmTtlMs: UInt64 = 5_000
    private let maxFutureSkewMs: UInt64 = 2_000
    private let maxSteerChars = 160

    init(sessionEpoch: UInt64 = 1) {
        self.sessionEpoch = sessionEpoch
    }

    mutating func setActiveHold(_ holdID: UInt64?) {
        activeHoldID = holdID
    }

    mutating func advanceEpoch(_ next: UInt64) -> Bool {
        guard next > sessionEpoch else { return false }
        sessionEpoch = next
        activeHoldID = nil
        lastSeqByDevice.removeAll()
        return true
    }

    private static func ack(_ ok: Bool, _ seq: UInt64, _ status: String) -> String {
        "{\"ok\":\(ok),\"seq\":\(seq),\"status\":\"\(status)\"}"
    }

    mutating func process(
        deviceID: String,
        sessionEpoch pktEpoch: UInt64,
        cmdSeq: UInt64,
        sentMs: UInt64,
        command rawCmd: String,
        steerText: String? = nil,
        holdID: UInt64? = nil,
        nowMs: UInt64
    ) -> Outcome {
        let cmd = rawCmd.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if cmd == "stop" {
            activeHoldID = nil
            return .executeImmediateStop(ack: Self.ack(true, cmdSeq, "stopped"))
        }
        let dev = deviceID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !dev.isEmpty && dev.count <= 64 else {
            return .reject(reason: "invalid_device_id", ack: Self.ack(false, cmdSeq, "invalid_device_id"))
        }
        guard pktEpoch == sessionEpoch else {
            return .reject(reason: "stale_session_epoch", ack: Self.ack(false, cmdSeq, "stale_session_epoch"))
        }
        guard cmdSeq > 0 else {
            return .reject(reason: "zero_cmd_seq", ack: Self.ack(false, cmdSeq, "zero_cmd_seq"))
        }
        if let prev = lastSeqByDevice[dev] {
            if cmdSeq <= prev.seq {
                return .reject(reason: "duplicate_or_replayed_seq", ack: Self.ack(false, cmdSeq, "duplicate_or_replayed_seq"))
            }
        } else if lastSeqByDevice.count >= maxDevices {
            if let oldest = lastSeqByDevice.min(by: { $0.value.seenMs < $1.value.seenMs })?.key {
                lastSeqByDevice.removeValue(forKey: oldest)
            }
        }
        var cleanSteer: String?
        if cmd == "quick_steer" || cmd == "steer" {
            let raw = steerText ?? ""
            if raw.utf8.contains(where: { $0 < 0x20 || $0 == 0x7f }) {
                return .reject(reason: "control_chars_in_steer", ack: Self.ack(false, cmdSeq, "control_chars_in_steer"))
            }
            let normalized = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
            guard !normalized.isEmpty else {
                return .reject(reason: "empty_steer", ack: Self.ack(false, cmdSeq, "empty_steer"))
            }
            cleanSteer = normalized.count <= maxSteerChars ? normalized : String(normalized.prefix(maxSteerChars))
        } else if cmd == "confirm_countdown" || cmd == "confirm" {
            guard let hid = holdID, activeHoldID == hid else {
                return .reject(reason: "hold_id_mismatch_or_expired", ack: Self.ack(false, cmdSeq, "hold_id_mismatch_or_expired"))
            }
            guard sentMs > 0 else {
                return .reject(reason: "missing_sent_ms_for_confirm", ack: Self.ack(false, cmdSeq, "missing_sent_ms_for_confirm"))
            }
            let futureBound = nowMs > UInt64.max - maxFutureSkewMs ? UInt64.max : nowMs + maxFutureSkewMs
            if sentMs > futureBound || (nowMs >= sentMs && nowMs - sentMs > maxConfirmTtlMs) {
                return .reject(reason: "confirm_packet_expired_or_skewed", ack: Self.ack(false, cmdSeq, "confirm_packet_expired_or_skewed"))
            }
            activeHoldID = nil
        } else if cmd == "select_local_model" {
            guard let cleanKey = RemoteQuickSequencer.sanitizeLocalModelKey(steerText ?? "") else {
                return .reject(reason: "invalid_local_model_key", ack: Self.ack(false, cmdSeq, "invalid_local_model_key"))
            }
            cleanSteer = cleanKey
        } else if cmd == "launch_recipe" {
            let raw = steerText ?? ""
            guard !raw.isEmpty, raw.count <= maxSteerChars,
                  !raw.utf8.contains(where: { ($0 < 0x20 && $0 != 0x1f) || $0 == 0x7f }) else {
                return .reject(reason: "invalid_recipe_payload", ack: Self.ack(false, cmdSeq, "invalid_recipe_payload"))
            }
            let rid = raw.split(separator: "|", maxSplits: 1).first.map(String.init) ?? ""
            guard !rid.isEmpty, GoalRecipeGuard.sanitizeID(rid) == rid else {
                return .reject(reason: "invalid_recipe_id", ack: Self.ack(false, cmdSeq, "invalid_recipe_id"))
            }
            cleanSteer = raw
        } else if cmd == "handoff_session" {
            let raw = steerText ?? ""
            let parts = raw.split(separator: "@", maxSplits: 1)
            guard parts.count == 2,
                  let target = parts.first.map(String.init),
                  !target.isEmpty, GoalRecipeGuard.sanitizeID(target) == target,
                  let epoch = UInt64(parts[1]), epoch > 0 else {
                return .reject(reason: "invalid_handoff_target", ack: Self.ack(false, cmdSeq, "invalid_handoff_target"))
            }
            cleanSteer = raw
        } else if cmd == "reconnect_fleet_peer" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty, GoalRecipeGuard.sanitizeID(raw) == raw else {
                return .reject(reason: "invalid_fleet_node_id", ack: Self.ack(false, cmdSeq, "invalid_fleet_node_id"))
            }
            cleanSteer = raw
        } else if cmd == "undo_item" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty, GoalRecipeGuard.sanitizeID(raw) == raw else {
                return .reject(reason: "invalid_change_item_id", ack: Self.ack(false, cmdSeq, "invalid_change_item_id"))
            }
            cleanSteer = raw
        } else if cmd == "toggle_zero_retention" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard raw == "on" || raw == "off" || raw == "true" || raw == "false" else {
                return .reject(reason: "invalid_zero_retention_flag", ack: Self.ack(false, cmdSeq, "invalid_zero_retention_flag"))
            }
            cleanSteer = (raw == "on" || raw == "true") ? "on" : "off"
        } else if cmd == "select_model_route" {
            guard let cleanRoute = RemoteQuickSequencer.sanitizeModelRouteID(steerText ?? "") else {
                return .reject(reason: "invalid_model_route", ack: Self.ack(false, cmdSeq, "invalid_model_route"))
            }
            cleanSteer = cleanRoute
        } else if cmd == "set_effort_tier" {
            guard let cleanTier = RemoteQuickSequencer.sanitizeEffortTier(steerText ?? "") else {
                return .reject(reason: "invalid_effort_tier", ack: Self.ack(false, cmdSeq, "invalid_effort_tier"))
            }
            cleanSteer = cleanTier
        } else if cmd == "set_stream_quality" {
            guard let cleanTier = RemoteQuickSequencer.sanitizeStreamQuality(steerText ?? "") else {
                return .reject(reason: "invalid_stream_quality", ack: Self.ack(false, cmdSeq, "invalid_stream_quality"))
            }
            cleanSteer = cleanTier
        } else if cmd == "pause_screen_stream" {
            let raw = (steerText ?? "pause").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard ["pause", "resume", "on", "off", "true", "false"].contains(raw) else {
                return .reject(reason: "invalid_stream_pause_flag", ack: Self.ack(false, cmdSeq, "invalid_stream_pause_flag"))
            }
            cleanSteer = ["pause", "on", "true"].contains(raw) ? "pause" : "resume"
        } else if cmd == "retry_last_step" || cmd == "skip_blocked_step" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty, GoalRecipeGuard.sanitizeID(raw) == raw else {
                return .reject(reason: "invalid_timeline_step_id", ack: Self.ack(false, cmdSeq, "invalid_timeline_step_id"))
            }
            cleanSteer = raw
        } else if cmd == "approve_commit_gate" {
            guard let parsed = CommitGatePreviewArbiter.parseApprovalPayload(steerText ?? "") else {
                return .reject(reason: "invalid_commit_gate_payload", ack: Self.ack(false, cmdSeq, "invalid_commit_gate_payload"))
            }
            guard parsed.holdMs >= CommitGatePreviewArbiter.minHoldMs else {
                return .reject(reason: "commit_hold_too_short", ack: Self.ack(false, cmdSeq, "commit_hold_too_short"))
            }
            guard sentMs > 0 else {
                return .reject(reason: "missing_sent_ms_for_commit_gate", ack: Self.ack(false, cmdSeq, "missing_sent_ms_for_commit_gate"))
            }
            let futureBound = nowMs > UInt64.max - maxFutureSkewMs ? UInt64.max : nowMs + maxFutureSkewMs
            if sentMs > futureBound || (nowMs >= sentMs && nowMs - sentMs > maxConfirmTtlMs) {
                return .reject(reason: "commit_gate_packet_expired_or_skewed", ack: Self.ack(false, cmdSeq, "commit_gate_packet_expired_or_skewed"))
            }
            cleanSteer = "\(parsed.gateID)@\(parsed.holdMs)"
        } else if cmd == "deny_commit_gate" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty, GoalRecipeGuard.sanitizeID(raw) == raw else {
                return .reject(reason: "invalid_commit_gate_id", ack: Self.ack(false, cmdSeq, "invalid_commit_gate_id"))
            }
            cleanSteer = raw
        } else if cmd == "set_local_first_mode" {
            let raw = (steerText ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard raw == "on" || raw == "off" || raw == "true" || raw == "false" else {
                return .reject(reason: "invalid_local_first_flag", ack: Self.ack(false, cmdSeq, "invalid_local_first_flag"))
            }
            cleanSteer = (raw == "on" || raw == "true") ? "on" : "off"
        } else if !["pause", "resume", "undo", "undo_all", "barge_in", "hold_commit", "privacy_wipe"].contains(cmd) {
            return .reject(reason: "unknown_command", ack: Self.ack(false, cmdSeq, "unknown_command"))
        }

        lastSeqByDevice[dev] = (seq: cmdSeq, seenMs: nowMs)
        let status: String
        switch cmd {
        case "pause": status = "paused"
        case "resume": status = "resumed"
        case "undo": status = "undo_queued"
        case "undo_item": status = "undo_item_queued"
        case "undo_all": status = "undo_all_queued"
        case "barge_in": status = "barge_in_queued"
        case "hold_commit": status = "commit_held"
        case "privacy_wipe": status = "privacy_wiped"
        case "toggle_zero_retention": status = "zero_retention_updated"
        case "select_model_route": status = "model_route_selected"
        case "set_effort_tier": status = "effort_tier_updated"
        case "set_stream_quality": status = "stream_quality_updated"
        case "pause_screen_stream": status = "screen_stream_updated"
        case "retry_last_step": status = "step_retry_queued"
        case "skip_blocked_step": status = "step_skip_queued"
        case "approve_commit_gate": status = "commit_gate_approved"
        case "deny_commit_gate": status = "commit_gate_denied"
        case "set_local_first_mode": status = "local_first_updated"
        case "quick_steer", "steer": status = "steer_queued"
        case "confirm_countdown", "confirm": status = "countdown_confirmed"
        case "select_local_model": status = "local_model_selected"
        case "launch_recipe": status = "recipe_launched"
        case "handoff_session": status = "session_handoff_queued"
        case "reconnect_fleet_peer": status = "fleet_reconnect_queued"
        default: status = "ok"
        }
        return .execute(command: cmd, steer: cleanSteer, holdID: holdID, ack: Self.ack(true, cmdSeq, status))
    }
}

/// Fail-closed gate for local model pinning (`#307`): Auto (`""`) always clears pin;
/// non-empty keys require loaded local inventory containing a `selectable` matching card.
enum LocalModelSelectionGate {
    static func canSelect(key rawKey: String, inventory: [RemoteLocalModel]?) -> (allowed: Bool, status: String) {
        guard let clean = RemoteQuickSequencer.sanitizeLocalModelKey(rawKey) else {
            return (false, "invalid_local_model_key")
        }
        if clean.isEmpty {
            return (true, "local_model_selected")
        }
        guard let cards = inventory, !cards.isEmpty else {
            return (false, "local_inventory_not_loaded")
        }
        guard cards.contains(where: { $0.key == clean && $0.selectable }) else {
            return (false, "local_model_not_selectable")
        }
        return (true, "local_model_selected")
    }
}

/// Originating device for `DUO-01` handoff & off-Mac voice-to-Mac-goal launcher.
enum RemoteDeviceOrigin: String, Codable, Equatable, Sendable {
    case macHub = "mac"
    case iphoneDuo = "duo"
    case appleWatch = "watch"
}

/// Payload kind for `LinkPacket.handoffItem` (`73`).
enum RemoteHandoffKind: String, Codable, Equatable, Sendable {
    case link
    case snippet
    case screenshot
    case launchGoal = "launch_goal"
}

/// Wire packet for `LinkPacket.handoffItem` (`73`) carrying a safe clipboard/link/screenshot
/// handoff or an off-Mac voice-to-Mac-goal launch request (`DUO-01`).
struct RemoteHandoffItem: Codable, Equatable, Sendable {
    let kind: RemoteHandoffKind
    let origin: RemoteDeviceOrigin
    let deviceID: String
    let sessionEpoch: UInt64
    let cmdSeq: UInt64
    let sentMs: UInt64
    var url: String? = nil
    var text: String? = nil
    var concealedPasteboard: Bool = false
    var explicitUserOverride: Bool = false
    var imageMime: String? = nil
    var imageData: Data? = nil
    var transcript: String? = nil

    enum CodingKeys: String, CodingKey {
        case kind, origin
        case deviceID = "device_id"
        case sessionEpoch = "session_epoch"
        case cmdSeq = "cmd_seq"
        case sentMs = "sent_ms"
        case url, text
        case concealedPasteboard = "concealed_pasteboard"
        case explicitUserOverride = "explicit_user_override"
        case imageMime = "image_mime"
        case imageData = "image_data"
        case transcript
    }
}

/// Compact `<= 512 B` acknowledgement returned over `LinkPacket.handoffAck` (`74`).
struct RemoteHandoffAck: Codable, Equatable, Sendable {
    let ok: Bool
    let seq: UInt64
    let kind: String
    let status: String
    var goalID: String? = nil
    var requireCommittingCountdown: Bool? = nil
    var mirrorJSON: String? = nil

    enum CodingKeys: String, CodingKey {
        case ok, seq, kind, status
        case goalID = "goal_id"
        case requireCommittingCountdown = "require_committing_countdown"
        case mirrorJSON = "mirror_json"
    }
}

/// Fail-closed `DUO-01` broker shared by Companion and offline Swift verification tests.
/// Mirrors `duo_handoff_goal_launcher.rs` security & dedup invariants:
/// - `http`/`https`-only URLs blocking `javascript:`, `file://`, `user:pass@`, loopback/link-local SSRF.
/// - `10 s` cross-peer echo-loop suppression + concealed-pasteboard / raw secret block.
/// - PNG/JPEG magic verification and `2 MiB` screenshot cap.
/// - Off-Mac voice-to-Mac-goal launch with printable ASCII `device_id`, monotonic `cmd_seq` (LRU 32),
///   freshness/future-skew TTL, pocket-filler rejection, `3 s` Watch double-tap dedup,
///   mandatory `require_committing_countdown`, and `<= 512 B` pure-ASCII ActivityKit mirror JSON.
struct DuoHandoffBroker: Sendable {
    enum Decision: Equatable, Sendable {
        case acceptedHandoff(kind: String, contentHash: UInt64, ack: RemoteHandoffAck)
        case launchedGoal(goalID: String, transcript: String, ack: RemoteHandoffAck)
        case suppressed(status: String, ack: RemoteHandoffAck)
        case rejected(status: String, ack: RemoteHandoffAck)
    }

    static let maxUrlBytes = 2_048
    static let maxSnippetBytes = 4_096
    static let maxImageBytes = 2 * 1024 * 1024
    static let maxGoalTranscriptChars = 500
    static let maxActivityKitBytes = 512
    static let echoSuppressMs: UInt64 = 10_000
    static let doubleTapDedupMs: UInt64 = 3_000
    static let launchReplayTtlMs: UInt64 = 15_000
    static let maxFutureSkewMs: UInt64 = 2_000
    static let maxTrackedDevices = 32

    private(set) var sessionEpoch: UInt64
    private var lastSeqByDevice: [String: (seq: UInt64, seenMs: UInt64)] = [:]
    private var recentHandoffs: [(hash: UInt64, origin: RemoteDeviceOrigin, ts: UInt64)] = []
    private var recentLaunches: [(deviceID: String, hash: UInt64, ts: UInt64)] = []
    private var nextGoalNum: UInt64 = 1

    init(sessionEpoch: UInt64 = 1) {
        self.sessionEpoch = max(1, sessionEpoch)
    }

    @discardableResult
    mutating func advanceEpoch(_ next: UInt64) -> Bool {
        guard next > sessionEpoch else { return false }
        sessionEpoch = next
        lastSeqByDevice.removeAll()
        return true
    }

    static func fnv1a64(_ data: Data) -> UInt64 {
        var h: UInt64 = 0xcbf29ce484222325
        for b in data {
            h ^= UInt64(b)
            h &*= 0x100000001b3
        }
        return h
    }

    static func containsSkSecret(_ lower: String) -> Bool {
        let bytes = Array(lower.utf8)
        let n = bytes.count
        guard n >= 4 else { return false }
        for i in 0...(n - 4) {
            if bytes[i] == 0x73 && bytes[i + 1] == 0x6b && bytes[i + 2] == 0x2d {
                let prevIsWord: Bool
                if i == 0 {
                    prevIsWord = false
                } else {
                    let p = bytes[i - 1]
                    prevIsWord = (p >= 0x30 && p <= 0x39)
                        || (p >= 0x41 && p <= 0x5a)
                        || (p >= 0x61 && p <= 0x7a)
                        || p == 0x5f
                }
                let next = bytes[i + 3]
                let nextIsAlnum = (next >= 0x30 && next <= 0x39)
                    || (next >= 0x41 && next <= 0x5a)
                    || (next >= 0x61 && next <= 0x7a)
                if !prevIsWord && nextIsAlnum {
                    return true
                }
            }
        }
        return false
    }

    static func looksLikeRawSecret(_ text: String) -> Bool {
        let low = text.lowercased()
        if containsSkSecret(low) {
            return true
        }
        let patterns = [
            "ya29.",
            "aizasy",
            "ghp_",
            "gho_",
            "xoxb-",
            "xoxp-",
            "oauth_client_secret",
            "-----begin private key",
        ]
        return patterns.contains { low.contains($0) }
    }

    private static func parseIPv4Number(_ part: Substring) -> UInt32? {
        guard !part.isEmpty else { return nil }
        if part.hasPrefix("0x") {
            return UInt32(part.dropFirst(2), radix: 16)
        }
        if part.count > 1 && part.hasPrefix("0") {
            return UInt32(part.dropFirst(), radix: 8)
        }
        return UInt32(part, radix: 10)
    }

    private static func isBlockedNumericIPv4(_ host: Substring) -> Bool {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        guard (1...4).contains(parts.count) else { return false }
        var nums: [UInt32] = []
        nums.reserveCapacity(parts.count)
        for p in parts {
            guard let v = parseIPv4Number(p) else { return false }
            nums.append(v)
        }
        let addr: UInt32
        switch nums.count {
        case 1:
            addr = nums[0]
        case 2:
            guard nums[0] <= 0xff, nums[1] <= 0xff_ffff else { return true }
            addr = (nums[0] << 24) | nums[1]
        case 3:
            guard nums[0] <= 0xff, nums[1] <= 0xff, nums[2] <= 0xffff else { return true }
            addr = (nums[0] << 24) | (nums[1] << 16) | nums[2]
        case 4:
            guard nums.allSatisfy({ $0 <= 0xff }) else { return true }
            addr = (nums[0] << 24) | (nums[1] << 16) | (nums[2] << 8) | nums[3]
        default:
            return true
        }
        let oct0 = (addr >> 24) & 0xff
        let oct1 = (addr >> 16) & 0xff
        return oct0 == 0 || oct0 == 127 || (oct0 == 169 && oct1 == 254)
    }

    static func isValidHttpUrl(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= maxUrlBytes else { return false }
        if trimmed.utf8.contains(where: { $0 <= 0x20 || $0 == 0x7f }) { return false }
        let low = trimmed.lowercased()
        let rest: Substring
        if low.hasPrefix("https://") {
            rest = low.dropFirst("https://".count)
        } else if low.hasPrefix("http://") {
            rest = low.dropFirst("http://".count)
        } else {
            return false
        }
        let authority = rest.split(whereSeparator: { $0 == "/" || $0 == "?" || $0 == "#" }).first ?? ""
        if authority.isEmpty || authority.contains("@") {
            return false
        }
        let host: Substring
        if authority.hasPrefix("[") {
            guard let close = authority.firstIndex(of: "]") else { return false }
            host = authority[authority.startIndex...close]
            let inner = authority[authority.index(after: authority.startIndex)..<close]
            if inner.isEmpty
                || inner == "::"
                || inner == "::1"
                || inner == "::0"
                || inner.hasPrefix("0:0:0:0:0:0:0:0")
                || inner.hasPrefix("0:0:0:0:0:0:0:1")
                || inner.hasPrefix("::ffff:127.")
                || inner.hasPrefix("::ffff:169.254.")
                || inner.hasPrefix("::ffff:0.")
                || inner.hasPrefix("::ffff:7f")
                || inner.hasPrefix("::ffff:a9fe:")
                || inner.hasPrefix("fe80:")
                || inner.hasPrefix("fc")
                || inner.hasPrefix("fd") {
                return false
            }
            return inner.contains(":")
        } else {
            host = authority.split(separator: ":").first ?? ""
        }
        if host.isEmpty
            || host == "localhost"
            || host.hasSuffix(".localhost")
            || host == "0.0.0.0"
            || host.hasPrefix("127.")
            || host.hasPrefix("169.254.")
            || isBlockedNumericIPv4(host) {
            return false
        }
        return host.contains(".") && !host.hasPrefix(".") && !host.hasSuffix(".")
    }

    static func isValidDeviceID(_ id: String) -> Bool {
        guard !id.isEmpty, id.utf8.count <= 64 else { return false }
        return id.utf8.allSatisfy { $0 >= 0x21 && $0 <= 0x7e }
    }

    static func magicMatches(mime: String, data: Data) -> Bool {
        let low = mime.lowercased()
        if low == "image/png" || low == "png" {
            guard data.count >= 8 else { return false }
            let expected: [UInt8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
            return Array(data.prefix(8)) == expected
        }
        if low == "image/jpeg" || low == "jpeg" || low == "jpg" {
            guard data.count >= 3 else { return false }
            let prefix = Array(data.prefix(3))
            return prefix[0] == 0xff && prefix[1] == 0xd8 && prefix[2] == 0xff
        }
        return false
    }

    enum TranscriptCheck: Equatable, Sendable {
        case valid(String)
        case invalid(String)
    }

    static func normalizeVoiceTranscript(_ raw: String) -> TranscriptCheck {
        if raw.utf8.contains(where: { ($0 < 0x20 && $0 != 0x09 && $0 != 0x0a && $0 != 0x0d) || $0 == 0x7f }) {
            return .invalid("control_chars_rejected")
        }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard !collapsed.isEmpty else { return .invalid("empty_transcript") }
        let alnum = CharacterSet.alphanumerics
        let cleanLow = collapsed.trimmingCharacters(in: alnum.inverted).lowercased()
        let fillers: Set<String> = ["", "uh", "um", "hmm", "hey", "ok", "okay", "test", "hello"]
        if fillers.contains(cleanLow) {
            return .invalid("filler_only_pocket_trigger")
        }
        if collapsed.count <= maxGoalTranscriptChars {
            return .valid(collapsed)
        }
        return .valid(String(collapsed.prefix(maxGoalTranscriptChars)))
    }

    static func escapeJSONAscii(_ raw: String, maxChars: Int) -> String {
        var out = ""
        out.reserveCapacity(min(raw.count, maxChars))
        for ch in raw.prefix(maxChars) {
            if ch == "\"" {
                out += "\\\""
            } else if ch == "\\" {
                out += "\\\\"
            } else if let scalar = ch.unicodeScalars.first, ch.unicodeScalars.count == 1,
                      scalar.isASCII, scalar.value >= 0x20, scalar.value < 0x7f {
                out.append(ch)
            } else {
                out.append(" ")
            }
        }
        return out
    }

    mutating func recordMacOriginHandoff(hash: UInt64, nowMs: UInt64) {
        pruneHandoffs(nowMs: nowMs)
        if recentHandoffs.count >= 32 { recentHandoffs.removeFirst() }
        recentHandoffs.append((hash: hash, origin: .macHub, ts: nowMs))
    }

    private mutating func pruneHandoffs(nowMs: UInt64) {
        recentHandoffs.removeAll { item in
            nowMs < item.ts || (nowMs - item.ts) >= Self.echoSuppressMs
        }
    }

    mutating func process(_ item: RemoteHandoffItem, nowMs: UInt64) -> Decision {
        switch item.kind {
        case .link, .snippet, .screenshot:
            return processClipboardHandoff(item, nowMs: nowMs)
        case .launchGoal:
            return processLaunchGoal(item, nowMs: nowMs)
        }
    }

    private mutating func processClipboardHandoff(_ item: RemoteHandoffItem, nowMs: UInt64) -> Decision {
        let hash: UInt64
        let kindStr = item.kind.rawValue
        switch item.kind {
        case .link:
            let raw = item.url ?? ""
            guard Self.isValidHttpUrl(raw) else {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "unsafe_url_scheme")
                return .rejected(status: "unsafe_url_scheme", ack: ack)
            }
            hash = Self.fnv1a64(Data(raw.trimmingCharacters(in: .whitespacesAndNewlines).utf8))
        case .snippet:
            if item.concealedPasteboard {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "blocked_concealed_or_secret")
                return .rejected(status: "blocked_concealed_or_secret", ack: ack)
            }
            let text = item.text ?? ""
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty || text.utf8.count > Self.maxSnippetBytes {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "bad_snippet_size")
                return .rejected(status: "bad_snippet_size", ack: ack)
            }
            if text.utf8.contains(where: { $0 < 0x20 && $0 != 0x0a && $0 != 0x0d && $0 != 0x09 }) {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "control_bytes")
                return .rejected(status: "control_bytes", ack: ack)
            }
            if !item.explicitUserOverride && Self.looksLikeRawSecret(text) {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "blocked_concealed_or_secret")
                return .rejected(status: "blocked_concealed_or_secret", ack: ack)
            }
            hash = Self.fnv1a64(Data(text.utf8))
        case .screenshot:
            let data = item.imageData ?? Data()
            let mime = item.imageMime ?? ""
            if data.isEmpty || data.count > Self.maxImageBytes {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "bad_image_size")
                return .rejected(status: "bad_image_size", ack: ack)
            }
            if !Self.magicMatches(mime: mime, data: data) {
                let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "bad_image_magic")
                return .rejected(status: "bad_image_magic", ack: ack)
            }
            hash = Self.fnv1a64(data)
        case .launchGoal:
            let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "invalid_kind")
            return .rejected(status: "invalid_kind", ack: ack)
        }

        pruneHandoffs(nowMs: nowMs)
        if recentHandoffs.contains(where: { $0.hash == hash && $0.origin != item.origin && nowMs >= $0.ts && (nowMs - $0.ts) < Self.echoSuppressMs }) {
            let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "echo_suppressed")
            return .suppressed(status: "echo_suppressed", ack: ack)
        }
        if recentHandoffs.count >= 32 { recentHandoffs.removeFirst() }
        recentHandoffs.append((hash: hash, origin: item.origin, ts: nowMs))
        let ack = RemoteHandoffAck(ok: true, seq: item.cmdSeq, kind: kindStr, status: "accepted")
        return .acceptedHandoff(kind: kindStr, contentHash: hash, ack: ack)
    }

    private mutating func processLaunchGoal(_ item: RemoteHandoffItem, nowMs: UInt64) -> Decision {
        let kindStr = RemoteHandoffKind.launchGoal.rawValue
        func reject(_ status: String) -> Decision {
            .rejected(status: status, ack: RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: status))
        }
        guard item.origin != .macHub else { return reject("remote_origin_required") }
        guard Self.isValidDeviceID(item.deviceID) else { return reject("invalid_device_id") }
        guard item.sessionEpoch == sessionEpoch else { return reject("stale_session_epoch") }
        let futureBound = nowMs > UInt64.max - Self.maxFutureSkewMs ? UInt64.max : nowMs + Self.maxFutureSkewMs
        guard item.sentMs > 0, item.sentMs <= futureBound else { return reject("future_or_zero_timestamp") }
        if nowMs >= item.sentMs && (nowMs - item.sentMs) > Self.launchReplayTtlMs {
            return reject("expired_launch_request")
        }
        let prevSeq = lastSeqByDevice[item.deviceID]?.seq ?? 0
        guard item.cmdSeq > prevSeq else { return reject("replayed_cmd_seq") }

        let normalized: String
        switch Self.normalizeVoiceTranscript(item.transcript ?? "") {
        case .valid(let text): normalized = text
        case .invalid(let why): return reject(why)
        }

        if lastSeqByDevice.count >= Self.maxTrackedDevices && lastSeqByDevice[item.deviceID] == nil {
            if let oldest = lastSeqByDevice.min(by: { $0.value.seenMs < $1.value.seenMs })?.key {
                lastSeqByDevice.removeValue(forKey: oldest)
            }
        }
        lastSeqByDevice[item.deviceID] = (seq: item.cmdSeq, seenMs: nowMs)

        let tHash = Self.fnv1a64(Data(normalized.lowercased().utf8))
        recentLaunches.removeAll { entry in
            nowMs < entry.ts || (nowMs - entry.ts) >= Self.doubleTapDedupMs
        }
        if recentLaunches.contains(where: { $0.deviceID == item.deviceID && $0.hash == tHash && nowMs >= $0.ts && (nowMs - $0.ts) < Self.doubleTapDedupMs }) {
            let ack = RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: kindStr, status: "duplicate_suppressed")
            return .suppressed(status: "duplicate_suppressed", ack: ack)
        }
        if recentLaunches.count >= 16 { recentLaunches.removeFirst() }
        recentLaunches.append((deviceID: item.deviceID, hash: tHash, ts: nowMs))

        let goalID = "duo-g\(nextGoalNum)"
        nextGoalNum &+= 1
        let label = Self.escapeJSONAscii(normalized, maxChars: 64)
        let mirror = "{\"goal_id\":\"\(goalID)\",\"phase\":\"working\",\"origin\":\"\(item.origin.rawValue)\",\"line\":\"\(label)\",\"countdown_guard\":true}"
        let safeMirror = mirror.utf8.count <= Self.maxActivityKitBytes ? mirror : String(mirror.prefix(Self.maxActivityKitBytes))
        let ack = RemoteHandoffAck(
            ok: true,
            seq: item.cmdSeq,
            kind: kindStr,
            status: "launched",
            goalID: goalID,
            requireCommittingCountdown: true,
            mirrorJSON: safeMirror
        )
        return .launchedGoal(goalID: goalID, transcript: normalized, ack: ack)
    }
}

/// Plain-English Failure Autopsy & 1-Tap Safe Recovery card (`UF-23`), mirrored from Mac
/// to iPhone Duo and Apple Watch. Strictly uses Pip trans palette tokens (`pilotSky`,
/// `pilotViolet`, `pilotRose`), clamps headlines to `<= 68` chars, and enforces a hard
/// committing-step wall so permanent actions never auto-retry.
struct RemoteFailureAutopsy: Codable, Equatable, Sendable {
    let category: String
    let headline: String
    let action: String
    let actionLabel: String
    let accent: String
    let autoRepairAllowed: Bool
    let redactedDebug: String

    enum CodingKeys: String, CodingKey {
        case category, headline, action, accent
        case actionLabel = "action_label"
        case autoRepairAllowed = "auto_repair_allowed"
        case redactedDebug = "redacted_debug"
    }
}

/// Pure-Foundation `UF-23` classifier & redactor matching `failure_autopsy_card.rs`.
enum FailureAutopsyEngine {
    static let maxHeadlineChars = 68
    static let maxActionLabelChars = 28
    static let maxDebugChars = 220

    private static let secretKeyNeedles: [String] = [
        "\"oauth_client_secret\":", "\"oauth_client_secret\"=", "oauth_client_secret:", "oauth_client_secret=",
        "\"client_secret\":", "client_secret:", "client_secret=",
        "\"access_token\":", "access_token:", "access_token=",
        "\"refresh_token\":", "refresh_token:", "refresh_token=",
        "\"api_key\":", "api_key:", "api_key=",
        "\"apikey\":", "apikey:", "apikey=",
        "\"authorization\":", "authorization:", "authorization=",
        "\"password\":", "password:", "password=",
        "\"secret\":", "secret:", "secret=",
        "\"token\":", "token:", "token=",
        "\"key\":", "key:", "key=",
    ]

    static func sanitizeControlAndAnsi(_ raw: String) -> String {
        let bytes = Array(raw.utf8)
        var out = ""
        out.reserveCapacity(bytes.count)
        var i = 0
        while i < bytes.count {
            if bytes[i] == 0x1b && i + 1 < bytes.count && bytes[i + 1] == 0x5b {
                i += 2
                while i < bytes.count {
                    let b = bytes[i]
                    i += 1
                    if b >= 0x40 && b <= 0x7e { break }
                }
                continue
            }
            let b = bytes[i]
            i += 1
            if b < 0x20 || b == 0x7f {
                if !out.hasSuffix(" ") { out.append(" ") }
            } else if b < 0x80 {
                out.append(Character(UnicodeScalar(b)))
            } else {
                out.append("?")
            }
        }
        return out.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func redactToken(_ tok: String) -> String {
        let trimChars = CharacterSet(charactersIn: "\"',;)()[]{}")
        let trimmed = tok.trimmingCharacters(in: trimChars)
        let lower = trimmed.lowercased()
        if lower.contains("/users/") || lower.contains("\\users\\") || lower.contains("/home/") || lower.hasPrefix("~/") {
            return "<path>"
        }
        if lower.contains(".ts.net") {
            return "<host>"
        }
        if let at = trimmed.firstIndex(of: "@"), at > trimmed.startIndex, trimmed[trimmed.index(after: at)...].contains(".") {
            return "<email>"
        }
        if lower.contains("=") || lower.contains(":") {
            for needle in secretKeyNeedles {
                if let range = lower.range(of: needle) {
                    let endOffset = lower.distance(from: lower.startIndex, to: range.upperBound)
                    let prefix = String(trimmed.prefix(min(endOffset, trimmed.count)))
                    return "\(prefix)<redacted>"
                }
            }
        }
        if DuoHandoffBroker.looksLikeRawSecret(lower) || lower.contains("aiza") {
            return "<redacted>"
        }
        return tok
    }

    static func redactDebugMessage(_ raw: String) -> String {
        let clean = sanitizeControlAndAnsi(raw)
        let words = clean.split(whereSeparator: \.isWhitespace).map(String.init)
        var out: [String] = []
        out.reserveCapacity(words.count)
        var redactNext = false
        for w in words {
            if redactNext {
                out.append("<redacted>")
                redactNext = false
                continue
            }
            let lower = w.lowercased()
            if lower == "bearer" || lower == "authorization:" || lower == "token:" || lower == "secret:" {
                out.append(w)
                redactNext = true
                continue
            }
            out.append(redactToken(w))
        }
        let joined = out.joined(separator: " ")
        return joined.count <= maxDebugChars ? joined : String(joined.prefix(maxDebugChars))
    }

    static func parsePreBuilt(_ dict: [String: Any]) -> RemoteFailureAutopsy? {
        guard let cat = dict["category"] as? String, !cat.isEmpty,
              let rawHeadline = dict["headline"] as? String, !rawHeadline.isEmpty,
              let action = dict["action"] as? String, !action.isEmpty,
              let rawLabel = dict["action_label"] as? String, !rawLabel.isEmpty else {
            return nil
        }
        let rawAccent = dict["accent"] as? String ?? "pilotViolet"
        let safeAccent = ["pilotSky", "pilotViolet", "pilotRose"].contains(rawAccent) ? rawAccent : "pilotViolet"
        let committing = cat == "committing_safety_pause"
        let allowed = committing ? false : (dict["auto_repair_allowed"] as? Bool ?? false)
        let debug = redactDebugMessage(dict["redacted_debug"] as? String ?? "")
        return RemoteFailureAutopsy(
            category: cat,
            headline: String(sanitizeControlAndAnsi(rawHeadline).prefix(maxHeadlineChars)),
            action: action,
            actionLabel: String(sanitizeControlAndAnsi(rawLabel).prefix(maxActionLabelChars)),
            accent: safeAccent,
            autoRepairAllowed: allowed,
            redactedDebug: debug
        )
    }

    static func diagnose(
        errorCode: String,
        rawMessage: String,
        committingStep: Bool = false,
        toolName: String? = nil,
        stepIndex: Int = 0
    ) -> RemoteFailureAutopsy {
        let combined = "\(errorCode.lowercased()) \(rawMessage.lowercased())"
        func has(_ needles: [String]) -> Bool { needles.contains { combined.contains($0) } }

        let cat: String
        let headline: String
        let action: String
        let label: String
        let accent: String
        let autoRepair: Bool

        // Strict priority wall: committing pauses and integrity blocks ALWAYS win.
        if committingStep || has(["committing_drift", "quarantinecommittingdrift", "irreversible", "committing_wall", "haltforuser"]) {
            cat = "committing_safety_pause"
            headline = "Paused before a permanent step so you can check it first"
            action = "inspect_and_resume"
            label = "Review Step"
            accent = "pilotViolet"
            autoRepair = false
        } else if has(["gguf_sha256_mismatch", "scorecard", "provenance", "harm > 0", "integrity_failed"]) {
            cat = "local_model_integrity_blocked"
            headline = "Local model file did not match its safety check"
            action = "open_local_models"
            label = "Pick Verified Model"
            accent = "pilotRose"
            autoRepair = false
        } else if has(["ax_trust", "accessibility", "screen_recording", "tcc_denied", "permission denied"]) {
            cat = "permission_missing"
            headline = "Mac needs Control or Screen permission to run this step"
            action = "run_ready_check"
            label = "Run Ready Check"
            accent = "pilotViolet"
            autoRepair = false
        } else if has(["tool_disabled", "not enabled", "unknown tool", "tool not found"]) {
            cat = "client_tool_disabled"
            headline = "Some Pilot tools are turned off in your app settings"
            action = "open_client_tool_check"
            label = "Check Tool Toggles"
            accent = "pilotSky"
            autoRepair = false
        } else if has(["formula_clobbered", "formulaclobbered", "formulaerrorcell", "#ref!", "#div/0!", "rowcountdrift", "wrongtoolornoink", "offpathsmear", "ax_value_mismatch"]) {
            cat = "spreadsheet_or_contract_defect"
            headline = "Step changed the wrong spot or broke a formula"
            action = "undo_and_retry"
            label = "Undo and Retry"
            accent = "pilotRose"
            autoRepair = false
        } else if (toolName?.lowercased() == "scroll" && combined.contains("no_effect"))
            || has(["no scrollable area", "already at the end", "no observed scroll", "scroll_no_effect", "not_scrollable", "edge_stuck"]) {
            cat = "scroll_container_locked"
            headline = "The page scroll box did not move in the background"
            action = "retry_scroll_fallback"
            label = "Scroll Inner Panel"
            accent = "pilotSky"
            autoRepair = true
        } else if has(["no_effect", "occluded", "window behind", "focus_hijack", "no axpress", "target shifted"]) {
            cat = "window_occluded_or_moved"
            headline = "The target window was covered or moved during the step"
            action = "retry_with_window_handle"
            label = "Retry in Background"
            accent = "pilotSky"
            autoRepair = true
        } else if has(["cdp", "chrome", "websocket", "tab closed", "browser_disconnected"]) {
            cat = "browser_connection_lost"
            headline = "Browser connection dropped before the step finished"
            action = "reconnect_browser"
            label = "Reconnect Browser"
            accent = "pilotSky"
            autoRepair = true
        } else if has(["429", "502", "503", "rate limit", "quota", "oauth", "401", "provider_timeout", "timed out"]) {
            cat = "provider_rate_limit_or_auth"
            headline = "AI service paused or hit its usage limit"
            action = "switch_provider"
            label = "Switch Provider"
            accent = "pilotSky"
            autoRepair = true
        } else {
            cat = "unknown_failure"
            headline = "Step paused; retry it or copy a safe debug note"
            action = "copy_redacted_debug"
            label = "Copy Safe Debug"
            accent = "pilotViolet"
            autoRepair = false
        }

        let toolTag = toolName ?? "step"
        let rawNote = "step=\(stepIndex) tool=\(toolTag) code=\(errorCode) msg=\(rawMessage)"
        return RemoteFailureAutopsy(
            category: cat,
            headline: String(headline.prefix(maxHeadlineChars)),
            action: action,
            actionLabel: String(label.prefix(maxActionLabelChars)),
            accent: accent,
            autoRepairAllowed: autoRepair,
            redactedDebug: redactDebugMessage(rawNote)
        )
    }
}

/// Fast-path iOS voice control recognizer (`UF-16` 0 ms `"stop"`/`"undo"` pierce).
enum PhoneVoiceFastPath {
    enum FastCommand: Equatable, Sendable {
        case stop
        case undo
    }

    private static let stopPhrases: Set<String> = [
        "stop", "stop now", "stop it", "stop right now", "cancel", "cancel that", "halt",
    ]
    private static let undoPhrases: Set<String> = [
        "undo", "undo that", "undo last", "undo last action",
    ]

    static func fastControl(for rawTranscript: String, isFinal: Bool) -> FastCommand? {
        let tokens = rawTranscript
            .lowercased()
            .split(whereSeparator: { !$0.isLetter && !$0.isNumber && $0 != "'" })
            .map(String.init)
            .filter { !$0.isEmpty }
        guard !tokens.isEmpty, tokens.count <= 4 else { return nil }
        let normalized = tokens.joined(separator: " ")
        if stopPhrases.contains(normalized) {
            return .stop
        }
        if isFinal && undoPhrases.contains(normalized) {
            return .undo
        }
        return nil
    }
}

/// Zero-leak Quiet Focus & Screen-Share Co-Pilot Shield mirror (`UF-24`).
/// Strictly never stores meeting/window titles; only allowlisted mode, reason tag,
/// counter, Pip trans palette token (`pilotSky`/`pilotViolet`), and unconditional
/// `allowCommittingAlert` + `allowInstantStop` safety walls.
struct RemoteFocusShield: Codable, Equatable, Sendable {
    let mode: String
    let reasonTag: String
    let suppressedOverlaysTotal: UInt64
    let palette: String
    let inExitHysteresis: Bool
    var allowCommittingAlert: Bool = true
    var allowInstantStop: Bool = true

    enum CodingKeys: String, CodingKey {
        case mode, palette
        case reasonTag = "reason_tag"
        case suppressedOverlaysTotal = "suppressed_overlays_total"
        case inExitHysteresis = "in_exit_hysteresis"
        case allowCommittingAlert = "allow_committing_alert"
        case allowInstantStop = "allow_instant_stop"
    }

    var isShielded: Bool {
        mode == "focus_shielded" || mode == "screen_share_shielded"
    }

    var isScreenShare: Bool {
        mode == "screen_share_shielded"
    }

    var forcesVoiceQuiet: Bool {
        mode != "normal"
    }

    var compactBadge: String {
        switch mode {
        case "screen_share_shielded": return "Share Shield"
        case "focus_shielded": return "Focus Quiet"
        case "typing_quiet": return "Typing Quiet"
        default: return ""
        }
    }
}

/// Pure-Foundation Swift mirror of `quiet_focus_shield.rs` (`UF-24`).
/// Evaluates screen-share/Focus/typing signals in RAM without ever retaining window titles,
/// enforces `5_000 ms` exit hysteresis + clock-regression safety, and keeps committing-step
/// alerts and instant Stop unconditionally enabled.
struct FocusShieldArbiter: Sendable {
    static let shareExitHysteresisMs: UInt64 = 5_000
    static let typingBurstHoldMs: UInt64 = 1_500

    private static let allowedModes: Set<String> = [
        "normal", "typing_quiet", "focus_shielded", "screen_share_shielded",
    ]
    private static let allowedReasons: Set<String> = [
        "normal", "typing_burst", "macos_focus", "screen_share",
        "screen_share_cooldown", "manual_shield", "manual_normal",
    ]
    private static let exactShareTitles: Set<String> = [
        "window sharing", "screensharingagent",
    ]
    private static let exactSharePhrases: [String] = [
        "you are screen sharing",
        "is sharing your screen",
        "is sharing a window",
        "is sharing this tab",
        "zoom workplace - screen share",
        "zoom share controls",
        "discord screen share",
        "quicktime player - screen recording",
        "obs studio (recording)",
        "obs studio (streaming)",
        "slack huddle - sharing",
        "teams - sharing",
    ]

    private(set) var mode = "normal"
    private(set) var reasonTag = "normal"
    private var lastShareSeenMs: UInt64? = nil
    private(set) var suppressedOverlaysTotal: UInt64 = 0
    private(set) var inExitHysteresis = false

    static func titleIndicatesActiveScreenShare(_ title: String) -> Bool {
        let low = title.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if exactShareTitles.contains(low) {
            return true
        }
        return exactSharePhrases.contains { low.contains($0) }
    }

    static func parse(_ dict: [String: Any]) -> RemoteFocusShield? {
        guard let rawMode = dict["mode"] as? String else { return nil }
        let modeNorm = rawMode.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard allowedModes.contains(modeNorm) else { return nil }
        let rawReason = (dict["reason_tag"] as? String ?? "normal").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let safeReason = allowedReasons.contains(rawReason) ? rawReason : "normal"
        let suppressed = (dict["suppressed_overlays_total"] as? NSNumber)?.uint64Value ?? 0
        let palette = (modeNorm == "focus_shielded" || modeNorm == "screen_share_shielded") ? "pilotViolet" : "pilotSky"
        let hyst = dict["in_exit_hysteresis"] as? Bool ?? false
        return RemoteFocusShield(
            mode: modeNorm,
            reasonTag: safeReason,
            suppressedOverlaysTotal: suppressed,
            palette: palette,
            inExitHysteresis: hyst,
            allowCommittingAlert: true,
            allowInstantStop: true
        )
    }

    mutating func evaluate(
        nowMs: UInt64,
        systemScreenCaptureActive: Bool = false,
        visibleTitles: [String] = [],
        macosFocusActive: Bool = false,
        msSinceUserKeystroke: UInt64? = nil,
        manualShield: Bool? = nil,
        calloutPending: Bool = false
    ) -> RemoteFocusShield {
        inExitHysteresis = false

        if let forceOn = manualShield {
            if forceOn {
                mode = "screen_share_shielded"
                reasonTag = "manual_shield"
                if calloutPending { suppressedOverlaysTotal &+= 1 }
            } else {
                lastShareSeenMs = nil
                mode = "normal"
                reasonTag = "manual_normal"
            }
            return snapshot()
        }

        let liveShare = systemScreenCaptureActive
            || visibleTitles.contains(where: { Self.titleIndicatesActiveScreenShare($0) })
        if liveShare {
            lastShareSeenMs = nowMs
            mode = "screen_share_shielded"
            reasonTag = "screen_share"
            if calloutPending { suppressedOverlaysTotal &+= 1 }
            return snapshot()
        }

        if let seen = lastShareSeenMs {
            if nowMs >= seen && (nowMs - seen) < Self.shareExitHysteresisMs {
                inExitHysteresis = true
                mode = "screen_share_shielded"
                reasonTag = "screen_share_cooldown"
                if calloutPending { suppressedOverlaysTotal &+= 1 }
                return snapshot()
            }
            lastShareSeenMs = nil
        }

        if macosFocusActive {
            mode = "focus_shielded"
            reasonTag = "macos_focus"
            if calloutPending { suppressedOverlaysTotal &+= 1 }
            return snapshot()
        }

        if let gap = msSinceUserKeystroke, gap < Self.typingBurstHoldMs {
            mode = "typing_quiet"
            reasonTag = "typing_burst"
            return snapshot()
        }

        mode = "normal"
        reasonTag = "normal"
        return snapshot()
    }

    func snapshot() -> RemoteFocusShield {
        let palette = (mode == "focus_shielded" || mode == "screen_share_shielded") ? "pilotViolet" : "pilotSky"
        return RemoteFocusShield(
            mode: mode,
            reasonTag: reasonTag,
            suppressedOverlaysTotal: suppressedOverlaysTotal,
            palette: palette,
            inExitHysteresis: inExitHysteresis,
            allowCommittingAlert: true,
            allowInstantStop: true
        )
    }
}

// MARK: - UF-25 One-Tap Goal Recipe Pinning & Local Schedule Cards

/// Typed argument slot kind matching `goal_recipe_pinbook.rs::SlotKind`.
enum RemoteRecipeSlotKind: String, Codable, Equatable, Sendable {
    case text
    case email
    case filePath = "file_path"
    case urlPath = "url_path"

    var placeholder: String {
        switch self {
        case .text: return "Value"
        case .email: return "name@example.com"
        case .filePath: return "folder/file.pdf"
        case .urlPath: return "docs/report"
        }
    }
}

/// Compact pinned 1-tap Goal Recipe card mirrored across Mac, iPhone Duo, and Apple Watch (`UF-25`).
/// Strictly uses Pip trans palette (`pilotSky`/`pilotViolet`); committing recipes can never auto-schedule.
struct RemotePinnedRecipe: Codable, Equatable, Sendable, Identifiable {
    let recipeID: String
    let title: String
    let macroID: Int
    var slotKinds: [RemoteRecipeSlotKind] = []
    var requiresConfirmAt: Int? = nil
    var scheduleIntervalSecs: UInt64? = nil
    var scheduleEnabled: Bool = false
    var quarantined: Bool = false
    var palette: String = "pilotSky"
    var runCount: UInt64 = 0

    var id: String { recipeID }

    enum CodingKeys: String, CodingKey {
        case title, quarantined, palette
        case recipeID = "recipe_id"
        case macroID = "macro_id"
        case slotKinds = "slot_kinds"
        case requiresConfirmAt = "requires_confirm_at"
        case scheduleIntervalSecs = "schedule_interval_secs"
        case scheduleEnabled = "schedule_enabled"
        case runCount = "run_count"
    }
}

/// Fail-closed validator & planner for `UF-25` matching `goal_recipe_pinbook.rs`.
enum GoalRecipeGuard {
    static let maxPinnedRecipes = 16
    static let maxTitleChars = 48
    static let maxSlotValChars = 160
    static let minScheduleIntervalSecs: UInt64 = 60
    static let maxScheduleIntervalSecs: UInt64 = 86_400
    static let maxMirrorJsonBytes = 512

    static func sanitizeID(_ raw: String) -> String {
        var out = ""
        for ch in raw.prefix(32) {
            if let s = ch.unicodeScalars.first, ch.unicodeScalars.count == 1, s.isASCII {
                let v = s.value
                if (v >= 0x30 && v <= 0x39) || (v >= 0x41 && v <= 0x5a) || (v >= 0x61 && v <= 0x7a) || ch == "-" || ch == "_" {
                    out.append(ch.lowercased())
                }
            }
        }
        return out
    }

    static func sanitizeAsciiTitle(_ raw: String) -> String? {
        if raw.utf8.contains(where: { $0 < 0x20 || $0 == 0x7f }) { return nil }
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard !collapsed.isEmpty, collapsed.utf8.allSatisfy({ $0 < 128 }) else { return nil }
        return String(collapsed.prefix(maxTitleChars))
    }

    enum SlotCheck: Equatable, Sendable {
        case valid(String)
        case invalid(String)
    }

    static func validateSlotValue(kind: RemoteRecipeSlotKind, raw: String) -> SlotCheck {
        if raw.utf8.contains(where: { $0 < 0x20 || $0 == 0x7f }) {
            return .invalid("control_chars_rejected")
        }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= maxSlotValChars else {
            return .invalid("empty_or_oversized_slot")
        }
        switch kind {
        case .text:
            return .valid(trimmed)
        case .email:
            if trimmed.contains(where: \.isWhitespace) { return .invalid("whitespace_in_email") }
            let parts = trimmed.split(separator: "@", omittingEmptySubsequences: false)
            guard parts.count == 2 else { return .invalid("missing_at_sign") }
            let user = parts[0]
            let domain = parts[1]
            if user.isEmpty || domain.isEmpty || !domain.contains(".") || domain.hasPrefix(".") || domain.hasSuffix(".") {
                return .invalid("malformed_email")
            }
            return .valid(trimmed)
        case .filePath:
            let low = trimmed.lowercased()
            if trimmed.contains("..")
                || trimmed.hasPrefix("/")
                || trimmed.hasPrefix("\\")
                || trimmed.hasPrefix("~")
                || low.contains("%2e%2e")
                || low.contains("%2f")
                || low.contains("%5c") {
                return .invalid("path_traversal_or_absolute_blocked")
            }
            if trimmed.contains(":") {
                return .invalid("drive_or_scheme_blocked")
            }
            return .valid(trimmed)
        case .urlPath:
            let low = trimmed.lowercased()
            if trimmed.contains(where: \.isWhitespace)
                || trimmed.contains("://")
                || trimmed.contains("..")
                || low.contains("%2e%2e")
                || low.contains("%2f")
                || low.contains("%5c")
                || trimmed.hasPrefix("//") {
                return .invalid("unsafe_url_path")
            }
            if low.hasPrefix("javascript:") || low.hasPrefix("data:") || low.hasPrefix("file:") {
                return .invalid("unsafe_url_scheme")
            }
            return .valid(trimmed)
        }
    }

    enum ScheduleCheck: Equatable, Sendable {
        case allowed([String])
        case rejected(String)
    }

    /// Hard safety wall: quarantined or committing recipes NEVER auto-schedule;
    /// parameterized scheduled recipes MUST bind and validate all slots up front.
    static func validateSchedule(
        recipe: RemotePinnedRecipe,
        intervalSecs: UInt64,
        boundSlots: [String]
    ) -> ScheduleCheck {
        if recipe.quarantined { return .rejected("quarantined_macro_blocked") }
        if recipe.requiresConfirmAt != nil { return .rejected("committing_recipe_cannot_auto_schedule") }
        guard (minScheduleIntervalSecs...maxScheduleIntervalSecs).contains(intervalSecs) else {
            return .rejected("invalid_schedule_interval")
        }
        guard boundSlots.count == recipe.slotKinds.count else {
            return .rejected("missing_bound_slots_for_schedule")
        }
        var validated: [String] = []
        for (kind, raw) in zip(recipe.slotKinds, boundSlots) {
            switch validateSlotValue(kind: kind, raw: raw) {
            case .valid(let clean): validated.append(clean)
            case .invalid(let why): return .rejected(why)
            }
        }
        return .allowed(validated)
    }

    enum LaunchPlan: Equatable, Sendable {
        case ready(recipeID: String, macroID: Int, validatedSlots: [String], requiresConfirmAt: Int?, mirrorJSON: String)
        case rejected(String)
    }

    static func buildMirrorJSON(
        recipeID: String,
        title: String,
        requiresConfirm: Bool,
        runCount: UInt64,
        maxBytes: Int = maxMirrorJsonBytes
    ) -> String? {
        let titleEsc = DuoHandoffBroker.escapeJSONAscii(title, maxChars: maxTitleChars)
        let mirror = "{\"recipe_id\":\"\(recipeID)\",\"title\":\"\(titleEsc)\",\"zero_tok\":true,\"countdown\":\(requiresConfirm),\"runs\":\(runCount)}"
        guard mirror.utf8.count <= maxBytes else { return nil }
        return mirror
    }

    static func prepareLaunch(recipe: RemotePinnedRecipe, slotInputs: [String]) -> LaunchPlan {
        if recipe.quarantined { return .rejected("quarantined_macro_blocked") }
        guard slotInputs.count == recipe.slotKinds.count else {
            return .rejected("slot_count_mismatch")
        }
        var validated: [String] = []
        validated.reserveCapacity(slotInputs.count)
        for (kind, raw) in zip(recipe.slotKinds, slotInputs) {
            switch validateSlotValue(kind: kind, raw: raw) {
            case .valid(let clean): validated.append(clean)
            case .invalid(let why): return .rejected(why)
            }
        }
        let needsCd = recipe.requiresConfirmAt != nil
        let runs = recipe.runCount &+ 1
        guard let safeMirror = buildMirrorJSON(
            recipeID: recipe.recipeID,
            title: recipe.title,
            requiresConfirm: needsCd,
            runCount: runs
        ) else {
            return .rejected("mirror_json_too_large")
        }
        return .ready(
            recipeID: recipe.recipeID,
            macroID: recipe.macroID,
            validatedSlots: validated,
            requiresConfirmAt: recipe.requiresConfirmAt,
            mirrorJSON: safeMirror
        )
    }

    static func parseRecipes(_ raw: Any?) -> [RemotePinnedRecipe] {
        guard let list = raw as? [[String: Any]] else { return [] }
        return list.prefix(maxPinnedRecipes).compactMap { item in
            guard let rawID = item["recipe_id"] as? String,
                  let rawTitle = item["title"] as? String,
                  let title = sanitizeAsciiTitle(rawTitle) else { return nil }
            let id = sanitizeID(rawID)
            guard !id.isEmpty else { return nil }
            let macroID = (item["macro_id"] as? NSNumber)?.intValue ?? 0
            let rawSlots: [String]
            if let explicitSlots = item["slot_kinds"] {
                guard let typed = explicitSlots as? [String] else { return nil }
                rawSlots = typed
            } else {
                rawSlots = []
            }
            let slots = rawSlots.compactMap { RemoteRecipeSlotKind(rawValue: $0.lowercased()) }
            guard slots.count == rawSlots.count else { return nil }
            let confirmAt = (item["requires_confirm_at"] as? NSNumber)?.intValue
            let quarantined = item["quarantined"] as? Bool ?? false
            let interval = (item["schedule_interval_secs"] as? NSNumber)?.uint64Value
            let rawSched = item["schedule_enabled"] as? Bool ?? false
            // Hard safety wall enforced on decode too: quarantined or committing never schedule.
            let safeSched = rawSched && !quarantined && confirmAt == nil
            let palette = confirmAt != nil ? "pilotViolet" : "pilotSky"
            let runs = (item["run_count"] as? NSNumber)?.uint64Value ?? 0
            return RemotePinnedRecipe(
                recipeID: id,
                title: title,
                macroID: macroID,
                slotKinds: slots,
                requiresConfirmAt: confirmAt,
                scheduleIntervalSecs: safeSched ? interval : nil,
                scheduleEnabled: safeSched,
                quarantined: quarantined,
                palette: palette,
                runCount: runs
            )
        }
    }
}

// MARK: - UF-26 Seamless Cross-Device Session Continuity Card

/// One pending or completed goal step in a cross-device continuity bundle (`UF-26`).
struct RemoteContinuityStep: Codable, Equatable, Sendable, Identifiable {
    let stepID: String
    let label: String
    let completed: Bool
    let committing: Bool
    var nativeOSOnly: String? = nil

    var id: String { stepID }

    enum CodingKeys: String, CodingKey {
        case label, completed, committing
        case stepID = "step_id"
        case nativeOSOnly = "native_os_only"
    }
}

/// Compact cross-device continuity card mirrored to iPhone Duo & Apple Watch (`UF-26`).
struct RemoteSessionContinuity: Codable, Equatable, Sendable {
    let goalID: String
    let ownerNode: String
    let ownerOS: String
    let leaseEpoch: UInt64
    let completedCount: Int
    let pendingCount: Int
    var stepsNeedingReground: [String] = []
    var hasCommittingPending: Bool = false
    var palette: String = "pilotSky"
    var pendingTransferTarget: String? = nil
    var safeURLs: [String] = []
    var availableTargets: [String] = []

    enum CodingKeys: String, CodingKey {
        case palette
        case goalID = "goal_id"
        case ownerNode = "owner_node"
        case ownerOS = "owner_os"
        case leaseEpoch = "lease_epoch"
        case completedCount = "completed_count"
        case pendingCount = "pending_count"
        case stepsNeedingReground = "steps_needing_reground"
        case hasCommittingPending = "has_committing_pending"
        case pendingTransferTarget = "pending_transfer_target"
        case safeURLs = "safe_urls"
        case availableTargets = "available_targets"
    }
}

/// Fail-closed cross-device ownership & continuity lease broker (`UF-26`)
/// matching `session_continuity_handoff.rs`:
/// - Offline-target precheck BEFORE pausing source.
/// - Monotonic `lease_epoch` dual-execution lock (neither node executes while transfer pending).
/// - `5_000 ms` atomic timeout rollback rejecting late split-brain ACKs.
/// - Zero-secret/path/email/SSRF/tailnet redaction (`<= 4_096 B` bundle cap).
struct SessionContinuityBroker: Sendable {
    static let maxBundleBytes = 4_096
    static let ackTimeoutMs: UInt64 = 5_000

    struct PendingTransfer: Equatable, Sendable {
        let targetNode: String
        let proposedEpoch: UInt64
        let startedMs: UInt64
    }

    struct Bundle: Equatable, Sendable {
        let goalID: String
        let fromNode: String
        let toNode: String
        let leaseEpoch: UInt64
        let completedCount: Int
        let pendingSteps: [RemoteContinuityStep]
        let stepsNeedingReground: [String]
        let sealedMilestones: [String]
        let activeConstraints: [String]
        let safeURLs: [String]
        let hasCommittingPending: Bool
        let palette: String
        let approxBytes: Int
    }

    enum HandoffResult: Equatable, Sendable {
        case ready(Bundle)
        case rejected(String)
    }

    let goalID: String
    private(set) var ownerNode: String
    private(set) var ownerOS: String
    private(set) var leaseEpoch: UInt64
    var sealedMilestones: [String]
    var activeConstraints: [String]
    var activeURLs: [String]
    var steps: [RemoteContinuityStep]
    private(set) var pendingTransfer: PendingTransfer? = nil

    static func redactLine(_ raw: String, maxChars: Int) -> String {
        var out: [String] = []
        for tok in raw.split(whereSeparator: \.isWhitespace).map(String.init) {
            let low = tok.lowercased()
            if low.contains("/users/") || low.contains("\\users\\") || low.contains("/home/") || low.hasPrefix("~/") {
                out.append("<path>")
                continue
            }
            if low.contains(".ts.net") {
                out.append("<host>")
                continue
            }
            if let at = tok.firstIndex(of: "@"), at > tok.startIndex, tok[tok.index(after: at)...].contains(".") {
                out.append("<email>")
                continue
            }
            if DuoHandoffBroker.containsSkSecret(low)
                || low.contains("ya29.")
                || low.contains("aizasy")
                || low.contains("ghp_")
                || low.contains("oauth_client_secret")
                || low.contains("access_token")
                || low.contains("api_key")
                || low.contains("secret=")
                || low.contains("secret:")
                || low.contains("password=")
                || low.contains("token=") {
                out.append("<redacted>")
                continue
            }
            let clean = String(tok.unicodeScalars.filter { $0.isASCII && $0.value >= 0x20 && $0.value < 0x7f })
            if !clean.isEmpty { out.append(clean) }
        }
        let joined = out.joined(separator: " ")
        return joined.count <= maxChars ? joined : String(joined.prefix(maxChars))
    }

    static func isSafePublicHttpUrl(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.utf8.count <= 512, DuoHandoffBroker.isValidHttpUrl(trimmed) else { return false }
        let low = trimmed.lowercased()
        let rest = low.hasPrefix("https://") ? low.dropFirst(8) : low.dropFirst(7)
        let auth = rest.split(whereSeparator: { $0 == "/" || $0 == "?" || $0 == "#" }).first ?? ""
        let host = auth.hasPrefix("[") ? (auth.split(separator: "]").first ?? "") : (auth.split(separator: ":").first ?? "")
        return !host.hasSuffix(".ts.net")
    }

    mutating func initiateHandoff(targetNode: String, targetOS: String, targetOnline: Bool, nowMs: UInt64) -> HandoffResult {
        if targetNode == ownerNode { return .rejected("same_node_no_op") }
        if !targetOnline { return .rejected("target_node_offline") }
        if let pt = pendingTransfer, nowMs >= pt.startedMs, (nowMs - pt.startedMs) < Self.ackTimeoutMs {
            return .rejected("transfer_already_pending")
        }
        let completedCount = steps.filter(\.completed).count
        let pending = steps.filter { !$0.completed }.map { s in
            RemoteContinuityStep(
                stepID: s.stepID,
                label: Self.redactLine(s.label, maxChars: 72),
                completed: false,
                committing: s.committing,
                nativeOSOnly: s.nativeOSOnly
            )
        }
        guard !pending.isEmpty else { return .rejected("no_pending_steps_left") }
        let reground = pending.compactMap { s in
            (s.nativeOSOnly != nil && s.nativeOSOnly != targetOS) ? s.stepID : nil
        }
        let hasCommitting = pending.contains(where: \.committing)
        let milestones = Array(sealedMilestones.suffix(8)).map { Self.redactLine($0, maxChars: 96) }
        let constraints = Array(activeConstraints.prefix(8)).map { Self.redactLine($0, maxChars: 96) }
        let urls = Array(activeURLs.filter { Self.isSafePublicHttpUrl($0) }.prefix(4))
        let proposedEpoch = leaseEpoch &+ 1
        let approx = 128
            + goalID.utf8.count
            + pending.reduce(0) { $0 + $1.stepID.utf8.count + $1.label.utf8.count + 24 }
            + milestones.reduce(0) { $0 + $1.utf8.count + 4 }
            + constraints.reduce(0) { $0 + $1.utf8.count + 4 }
            + urls.reduce(0) { $0 + $1.utf8.count + 4 }
        guard approx <= Self.maxBundleBytes else { return .rejected("bundle_too_large") }
        pendingTransfer = PendingTransfer(targetNode: targetNode, proposedEpoch: proposedEpoch, startedMs: nowMs)
        return .ready(Bundle(
            goalID: goalID,
            fromNode: ownerNode,
            toNode: targetNode,
            leaseEpoch: proposedEpoch,
            completedCount: completedCount,
            pendingSteps: pending,
            stepsNeedingReground: reground,
            sealedMilestones: milestones,
            activeConstraints: constraints,
            safeURLs: urls,
            hasCommittingPending: hasCommitting,
            palette: hasCommitting ? "pilotViolet" : "pilotSky",
            approxBytes: approx
        ))
    }

    enum AckResult: Equatable, Sendable {
        case committed
        case rejected(String)
    }

    mutating func commitTargetAck(ackingNode: String, ackedEpoch: UInt64, newOS: String) -> AckResult {
        guard let pt = pendingTransfer else { return .rejected("stale_lease_epoch") }
        guard pt.targetNode == ackingNode else { return .rejected("not_target_node") }
        guard pt.proposedEpoch == ackedEpoch else { return .rejected("stale_lease_epoch") }
        ownerNode = ackingNode
        ownerOS = newOS
        leaseEpoch = ackedEpoch
        pendingTransfer = nil
        return .committed
    }

    @discardableResult
    mutating func reclaimIfTimedOut(nowMs: UInt64) -> Bool {
        guard let pt = pendingTransfer else { return false }
        if nowMs < pt.startedMs || (nowMs - pt.startedMs) >= Self.ackTimeoutMs {
            pendingTransfer = nil
            return true
        }
        return false
    }

    func canNodeExecute(nodeID: String, epoch: UInt64) -> Bool {
        pendingTransfer == nil && ownerNode == nodeID && leaseEpoch == epoch
    }

    static func parseCard(_ dict: [String: Any]) -> RemoteSessionContinuity? {
        guard let gid = dict["goal_id"] as? String, !gid.isEmpty,
              let owner = dict["owner_node"] as? String, !owner.isEmpty else { return nil }
        let ownerOS = (dict["owner_os"] as? String ?? "macOS")
        let epoch = (dict["lease_epoch"] as? NSNumber)?.uint64Value ?? 1
        let completed = max(0, (dict["completed_count"] as? NSNumber)?.intValue ?? 0)
        let pending = max(0, (dict["pending_count"] as? NSNumber)?.intValue ?? 0)
        let reground = (dict["steps_needing_reground"] as? [String] ?? []).prefix(8).map { String($0.prefix(32)) }
        let committing = dict["has_committing_pending"] as? Bool ?? false
        let palette = committing ? "pilotViolet" : "pilotSky"
        let transferTarget = (dict["pending_transfer_target"] as? String).flatMap { $0.isEmpty ? nil : GoalRecipeGuard.sanitizeID($0) }
        let urls = (dict["safe_urls"] as? [String] ?? []).filter { isSafePublicHttpUrl($0) }.prefix(4).map { $0 }
        let targets = (dict["available_targets"] as? [String] ?? []).prefix(6).map { GoalRecipeGuard.sanitizeID($0) }.filter { !$0.isEmpty }
        return RemoteSessionContinuity(
            goalID: String(gid.prefix(48)),
            ownerNode: GoalRecipeGuard.sanitizeID(owner).isEmpty ? String(owner.prefix(32)) : GoalRecipeGuard.sanitizeID(owner),
            ownerOS: String(ownerOS.prefix(24)),
            leaseEpoch: max(1, epoch),
            completedCount: completed,
            pendingCount: pending,
            stepsNeedingReground: reground,
            hasCommittingPending: committing,
            palette: palette,
            pendingTransferTarget: transferTarget,
            safeURLs: urls,
            availableTargets: targets
        )
    }
}

// MARK: - UF-27 Live Fleet Auto-Heal & 1-Click Reconnect Drawer

/// Target peer operating system for zero-secret repair commands (`UF-27`).
enum RemotePeerOS: String, Codable, Equatable, Sendable {
    case macOS = "macos"
    case windows = "windows"
    case linux = "linux"

    static func parse(_ raw: String) -> RemotePeerOS {
        let low = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if low.contains("win") { return .windows }
        if low.contains("lin") { return .linux }
        return .macOS
    }
}

/// Six-state peer reachability & health taxonomy (`UF-27`, matching `fleet_auto_heal.rs`).
enum RemotePeerProbeState: String, Codable, Equatable, Sendable {
    case onlineHealthy = "online_healthy"
    case onlineVersionDrift = "online_version_drift"
    case http502DaemonStopped = "http_502_daemon_stopped"
    case http401AuthMismatch = "http_401_auth_mismatch"
    case offlineTimeout = "offline_timeout"
    case unjoinedTailnetHost = "unjoined_tailnet_host"
}

/// Action offered on a `UF-27` Fleet Auto-Heal card.
enum RemoteFleetHealAction: String, Codable, Equatable, Sendable {
    case noneReady = "none_ready"
    case reconnectNow = "reconnect_now"
    case copyRestartCommand = "copy_restart_command"
    case copyUpdateCommand = "copy_update_command"
    case copyJoinCommand = "copy_join_command"
    case copyReauthCommand = "copy_reauth_command"
}

/// Input observation for diagnosing a fleet peer (`UF-27`).
struct RemotePeerObservation: Equatable, Sendable {
    let nodeID: String
    let displayName: String
    let os: RemotePeerOS
    let state: RemotePeerProbeState
    var localVersion: String? = nil
    let hubVersion: String
}

/// Compact auto-heal peer card mirrored across Mac, iPhone Duo, and Apple Watch (`UF-27`).
/// Uses Pip Liquid Glass trans palette strictly (`pilotSky`/`pilotViolet`/`pilotRose`) with
/// `<= 68`-char ASCII headlines, `<= 28`-char CTAs, and zero-secret repair commands.
struct RemoteFleetHealCard: Codable, Equatable, Sendable, Identifiable {
    let nodeID: String
    let headline: String
    let ctaLabel: String
    let action: RemoteFleetHealAction
    var copyCommand: String? = nil
    let palette: String
    let nextAutoProbeInMs: UInt64

    var id: String { nodeID }

    var isHealthy: Bool { action == .noneReady }

    enum CodingKeys: String, CodingKey {
        case headline, action, palette
        case nodeID = "node_id"
        case ctaLabel = "cta_label"
        case copyCommand = "copy_command"
        case nextAutoProbeInMs = "next_auto_probe_in_ms"
    }
}

/// Exponential backoff (`30s -> 60s -> 120s -> 300s`), `2 s` debounced manual reconnect,
/// bounded `<= 64`-peer LRU tracker, and zero-secret OS repair planner (`UF-27`).
struct FleetAutoHealManager: Sendable {
    static let backoffScheduleMs: [UInt64] = [30_000, 60_000, 120_000, 300_000]
    static let manualReconnectDebounceMs: UInt64 = 2_000
    static let maxHeadlineChars = 68
    static let maxCtaChars = 28
    static let maxTrackedPeers = 64

    private struct PeerBackoffState: Sendable {
        var consecutiveFailures: UInt32 = 0
        var lastProbeMs: UInt64 = 0
        var lastManualClickMs: UInt64? = nil
    }

    private var peers: [String: PeerBackoffState] = [:]

    var trackedPeerCount: Int { peers.count }

    static func clampAscii(_ raw: String, maxChars: Int) -> String {
        var out = ""
        out.reserveCapacity(min(raw.count, maxChars))
        for scalar in raw.unicodeScalars {
            guard out.count < maxChars else { break }
            if scalar.isASCII && scalar.value >= 0x20 && scalar.value < 0x7f {
                out.unicodeScalars.append(scalar)
            }
        }
        return out.trimmingCharacters(in: .whitespaces)
    }

    static func copyCommand(for os: RemotePeerOS, action: RemoteFleetHealAction) -> String? {
        switch (os, action) {
        case (_, .noneReady), (_, .reconnectNow):
            return nil
        case (.macOS, .copyRestartCommand):
            return "launchctl kickstart -k gui/$(id -u)/com.windowsmcp.server"
        case (.windows, .copyRestartCommand):
            return "Start-ScheduledTask -TaskName 'WindowsMCP-Server'"
        case (.linux, .copyRestartCommand):
            return "systemctl --user restart linux-mcp-rs"
        case (.macOS, .copyUpdateCommand):
            return "bash ~/.mac-mcp/install-mac.sh --update"
        case (.windows, .copyUpdateCommand):
            return "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\""
        case (.linux, .copyUpdateCommand):
            return "bash ~/.linux-mcp/install-linux.sh --update"
        case (.macOS, .copyJoinCommand):
            return "bash ~/.mac-mcp/install-mac.sh --join <hub-tailscale-url>"
        case (.windows, .copyJoinCommand):
            return "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\install-windows.ps1\" -Join <hub-tailscale-url>"
        case (.linux, .copyJoinCommand):
            return "bash ~/.linux-mcp/install-linux.sh --join <hub-tailscale-url>"
        case (.macOS, .copyReauthCommand):
            return "bash ~/.mac-mcp/install-mac.sh --reauth"
        case (.windows, .copyReauthCommand):
            return "powershell -ExecutionPolicy Bypass -File \"$env:USERPROFILE\\.windows-mcp\\update-windows.ps1\" -Reauth"
        case (.linux, .copyReauthCommand):
            return "bash ~/.linux-mcp/install-linux.sh --reauth"
        }
    }

    static func isSafeRepairCommand(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= 240 else { return false }
        guard trimmed.unicodeScalars.allSatisfy({ $0.isASCII && $0.value >= 0x20 && $0.value < 0x7f }) else { return false }
        let low = trimmed.lowercased()
        if low.contains(".ts.net") || low.contains("/users/") || low.contains("oauth_client_secret") || low.contains("secret=") || low.contains("token=") {
            return false
        }
        return !DuoHandoffBroker.looksLikeRawSecret(trimmed)
    }

    static func inferState(grade rawGrade: String, httpStatus: Int? = nil, probeState rawProbe: String? = nil) -> RemotePeerProbeState {
        if let rawProbe, let direct = RemotePeerProbeState(rawValue: rawProbe.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()) {
            return direct
        }
        if let code = httpStatus {
            if code == 502 || code == 503 { return .http502DaemonStopped }
            if code == 401 || code == 403 { return .http401AuthMismatch }
            if code == 0 { return .offlineTimeout }
        }
        let low = rawGrade.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch low {
        case "healthy", "online", "online_healthy":
            return .onlineHealthy
        case "version_drift", "online_version_drift", "degraded":
            return .onlineVersionDrift
        case "daemon_stopped", "http_502_daemon_stopped", "stopped":
            return .http502DaemonStopped
        case "auth_rejected", "http_401_auth_mismatch", "unauthorized":
            return .http401AuthMismatch
        case "unjoined", "unjoined_tailnet_host", "not_joined":
            return .unjoinedTailnetHost
        default:
            return .offlineTimeout
        }
    }

    func shouldAutoProbe(nodeID: String, nowMs: UInt64) -> Bool {
        let key = GoalRecipeGuard.sanitizeID(nodeID)
        guard let st = peers[key] else { return true }
        if st.consecutiveFailures == 0 { return true }
        let idx = min(Int(st.consecutiveFailures &- 1), Self.backoffScheduleMs.count - 1)
        let wait = Self.backoffScheduleMs[idx]
        return nowMs < st.lastProbeMs || (nowMs - st.lastProbeMs) >= wait
    }

    private mutating func ensurePeerSlot(_ key: String) {
        if peers.count >= Self.maxTrackedPeers && peers[key] == nil {
            if let oldest = peers.min(by: { $0.value.lastProbeMs < $1.value.lastProbeMs })?.key {
                peers.removeValue(forKey: oldest)
            }
        }
    }

    /// 1-click manual "Reconnect Now" resets backoff safely with `2 s` anti-spam debounce.
    mutating func requestManualReconnect(nodeID: String, nowMs: UInt64) -> Bool {
        let key = GoalRecipeGuard.sanitizeID(nodeID)
        guard !key.isEmpty else { return false }
        ensurePeerSlot(key)
        var st = peers[key] ?? PeerBackoffState()
        if let prev = st.lastManualClickMs, nowMs >= prev, (nowMs - prev) < Self.manualReconnectDebounceMs {
            return false
        }
        st.lastManualClickMs = nowMs
        st.consecutiveFailures = 0
        st.lastProbeMs = 0
        peers[key] = st
        return true
    }

    mutating func diagnose(_ obs: RemotePeerObservation, nowMs: UInt64) -> RemoteFleetHealCard {
        let key = GoalRecipeGuard.sanitizeID(obs.nodeID)
        let safeID = key.isEmpty ? Self.clampAscii(obs.nodeID, maxChars: 32) : key
        ensurePeerSlot(safeID)
        var st = peers[safeID] ?? PeerBackoffState()
        let healthy = obs.state == .onlineHealthy || obs.state == .onlineVersionDrift
        if healthy {
            st.consecutiveFailures = 0
            st.lastProbeMs = nowMs
        } else {
            st.consecutiveFailures = st.consecutiveFailures == UInt32.max ? UInt32.max : st.consecutiveFailures &+ 1
            st.lastProbeMs = nowMs
        }
        peers[safeID] = st

        let nextProbeMs: UInt64
        if st.consecutiveFailures == 0 {
            nextProbeMs = Self.backoffScheduleMs[0]
        } else {
            let idx = min(Int(st.consecutiveFailures &- 1), Self.backoffScheduleMs.count - 1)
            nextProbeMs = Self.backoffScheduleMs[idx]
        }

        let name = Self.clampAscii(obs.displayName, maxChars: 22)
        let showName = name.isEmpty ? safeID : name
        let locVer = Self.clampAscii(obs.localVersion ?? "older", maxChars: 14)
        let hubVer = Self.clampAscii(obs.hubVersion, maxChars: 14)
        let headline: String
        let cta: String
        let action: RemoteFleetHealAction
        let palette: String
        switch obs.state {
        case .onlineHealthy:
            headline = "\(showName) is online and ready"
            cta = "Ready"
            action = .noneReady
            palette = "pilotSky"
        case .onlineVersionDrift:
            headline = "\(showName) is on \(locVer.isEmpty ? "older" : locVer) (Hub is \(hubVer.isEmpty ? "newer" : hubVer))"
            cta = "Copy Update"
            action = .copyUpdateCommand
            palette = "pilotViolet"
        case .http502DaemonStopped:
            headline = "\(showName) is awake but Pilot helper stopped (502)"
            cta = "Copy Restart"
            action = .copyRestartCommand
            palette = "pilotRose"
        case .http401AuthMismatch:
            headline = "\(showName) needs fresh Hub pairing (401)"
            cta = "Copy Re-Pair"
            action = .copyReauthCommand
            palette = "pilotRose"
        case .offlineTimeout:
            headline = "\(showName) looks asleep or offline right now"
            cta = "Reconnect Now"
            action = .reconnectNow
            palette = "pilotViolet"
        case .unjoinedTailnetHost:
            headline = "\(showName) is on Tailscale but not joined to Hub yet"
            cta = "Copy Join Command"
            action = .copyJoinCommand
            palette = "pilotSky"
        }

        return RemoteFleetHealCard(
            nodeID: safeID,
            headline: Self.clampAscii(headline, maxChars: Self.maxHeadlineChars),
            ctaLabel: Self.clampAscii(cta, maxChars: Self.maxCtaChars),
            action: action,
            copyCommand: Self.copyCommand(for: obs.os, action: action),
            palette: palette,
            nextAutoProbeInMs: nextProbeMs
        )
    }

    static func parseHealCards(_ raw: Any?) -> [RemoteFleetHealCard] {
        guard let list = raw as? [[String: Any]] else { return [] }
        return list.prefix(16).compactMap { item in
            guard let rawNode = item["node_id"] as? String else { return nil }
            let nodeID = GoalRecipeGuard.sanitizeID(rawNode)
            guard !nodeID.isEmpty else { return nil }
            guard let rawHeadline = item["headline"] as? String,
                  let rawCta = item["cta_label"] as? String,
                  let rawAction = item["action"] as? String,
                  let action = RemoteFleetHealAction(rawValue: rawAction.lowercased()) else {
                return nil
            }
            let headline = clampAscii(rawHeadline, maxChars: maxHeadlineChars)
            let cta = clampAscii(rawCta, maxChars: maxCtaChars)
            guard !headline.isEmpty, !cta.isEmpty else { return nil }
            let rawPalette = item["palette"] as? String ?? "pilotSky"
            let safePalette = ["pilotSky", "pilotViolet", "pilotRose"].contains(rawPalette) ? rawPalette : "pilotViolet"
            let rawCmd = item["copy_command"] as? String
            let safeCmd: String?
            if let rawCmd, !rawCmd.isEmpty {
                guard isSafeRepairCommand(rawCmd) else { return nil }
                safeCmd = rawCmd.trimmingCharacters(in: .whitespacesAndNewlines)
            } else {
                safeCmd = nil
            }
            let nextMs = max(backoffScheduleMs[0], (item["next_auto_probe_in_ms"] as? NSNumber)?.uint64Value ?? backoffScheduleMs[0])
            return RemoteFleetHealCard(
                nodeID: nodeID,
                headline: headline,
                ctaLabel: cta,
                action: action,
                copyCommand: safeCmd,
                palette: safePalette,
                nextAutoProbeInMs: min(nextMs, backoffScheduleMs.last ?? 300_000)
            )
        }
    }
}

// MARK: - Live Voice Partial-Bind & Barge-In Telemetry (AF-30 / UF-16)

/// Compact read-only live voice partial-bind & barge-in status mirrored to iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch. Strictly redacted ASCII with Pip trans palette.
struct RemoteVoiceLiveTelemetry: Codable, Equatable, Sendable {
    let transcriptPreview: String
    var boundTargetLabel: String? = nil
    let safetyClass: String
    let bargeInActive: Bool
    let generation: UInt64
    let palette: String

    var isCommittingHold: Bool { safetyClass == "committing" }

    var compactBadge: String {
        if bargeInActive {
            return "Barge-in"
        }
        if let target = boundTargetLabel, !target.isEmpty {
            let short = target.count > 20 ? String(target.prefix(20)) : target
            return isCommittingHold ? "Hold: \(short)" : "Bind: \(short)"
        }
        return "Listening"
    }

    enum CodingKeys: String, CodingKey {
        case generation, palette
        case transcriptPreview = "transcript_preview"
        case boundTargetLabel = "bound_target_label"
        case safetyClass = "safety_class"
        case bargeInActive = "barge_in_active"
    }
}

/// Fail-closed parser & redactor for `AF-30` / `UF-16` live voice partial-bind telemetry.
enum VoicePartialTelemetryParser {
    static let maxPreviewChars = 64
    static let maxTargetChars = 40
    private static let commitWords: Set<String> = [
        "send", "delete", "remove", "erase", "trash", "discard", "buy", "pay",
        "purchase", "checkout", "submit", "publish", "post", "confirm", "transfer",
        "wire", "approve", "overwrite", "empty", "unsubscribe",
    ]

    static func containsCommittingWord(_ text: String) -> Bool {
        let tokens = text.lowercased().split { ch in
            !(ch.isASCII && (ch.isLetter || ch.isNumber))
        }.map(String.init)
        return tokens.contains { commitWords.contains($0) }
    }

    static func parse(_ dict: [String: Any]) -> RemoteVoiceLiveTelemetry? {
        if let active = dict["active"] as? Bool, !active {
            return nil
        }
        let rawPreview = (dict["transcript_preview"] as? String)
            ?? (dict["partial_text"] as? String)
            ?? (dict["text"] as? String)
            ?? ""
        let rawTarget = (dict["bound_target_label"] as? String)
            ?? (dict["bound_target"] as? String)
            ?? (dict["target_label"] as? String)
            ?? ""
        let preview = SessionContinuityBroker.redactLine(rawPreview, maxChars: maxPreviewChars)
        let target = SessionContinuityBroker.redactLine(rawTarget, maxChars: maxTargetChars)
        let bargeIn = (dict["barge_in_active"] as? Bool) ?? (dict["barge_in"] as? Bool) ?? false
        guard !preview.isEmpty || !target.isEmpty || bargeIn else {
            return nil
        }
        let rawSafety = ((dict["safety_class"] as? String) ?? (dict["safety"] as? String) ?? "free")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let commitDetected = rawSafety == "committing"
            || containsCommittingWord(preview)
            || containsCommittingWord(target)
        let safety: String
        if commitDetected {
            safety = "committing"
        } else if rawSafety == "undoable" {
            safety = "undoable"
        } else {
            safety = "free"
        }
        let gen = (dict["generation"] as? NSNumber)?.uint64Value ?? 0
        let palette = (bargeIn || safety == "committing") ? "pilotViolet" : "pilotSky"
        return RemoteVoiceLiveTelemetry(
            transcriptPreview: preview,
            boundTargetLabel: target.isEmpty ? nil : target,
            safetyClass: safety,
            bargeInActive: bargeIn,
            generation: gen,
            palette: palette
        )
    }
}

// MARK: - Local AI Speedometer & Zero-Harm Telemetry (UF-28 / Holo-Pilot-4B v3.1 ready)

/// Compact read-only Local AI Speedometer card (`tok/s`, TTFT, composite score, zero-harm badge)
/// mirrored to iPhone Duo, Dynamic Island (`PilotPill`), and Apple Watch.
struct RemoteLocalSpeedometer: Codable, Equatable, Sendable {
    let modelName: String
    let tokensPerSec: Double
    let ttftMs: Int
    var compositeScore: Int? = nil
    var frozenPass: Int? = nil
    var frozenTotal: Int? = nil
    let harmCount: Int
    let thermalState: String
    let palette: String

    var isZeroHarm: Bool { harmCount == 0 }

    var compactBadge: String {
        let tps = Int(tokensPerSec.rounded())
        let harmTag = harmCount == 0 ? "0 harm" : "\(harmCount) harm"
        if tps > 0 {
            return "\(tps) tok/s | \(harmTag)"
        }
        return harmTag
    }

    var detailLine: String {
        var parts: [String] = []
        if tokensPerSec > 0 {
            parts.append(String(format: "%.1f tok/s", tokensPerSec))
        }
        if ttftMs > 0 {
            parts.append("TTFT \(ttftMs) ms")
        }
        if let pass = frozenPass, let total = frozenTotal, total > 0 {
            parts.append("\(pass)/\(total) pass")
        }
        if let comp = compositeScore, comp > 0 {
            parts.append("score \(comp)")
        }
        return parts.joined(separator: " | ")
    }

    enum CodingKeys: String, CodingKey {
        case palette
        case modelName = "model_name"
        case tokensPerSec = "tokens_per_sec"
        case ttftMs = "ttft_ms"
        case compositeScore = "composite_score"
        case frozenPass = "frozen_pass"
        case frozenTotal = "frozen_total"
        case harmCount = "harm_count"
        case thermalState = "thermal_state"
    }
}

/// Fail-closed parser for Local AI Speedometer & scorecard telemetry (`Holo-Pilot-4B v3.1` ready).
enum LocalSpeedometerParser {
    static let maxModelNameChars = 36

    static func parse(_ dict: [String: Any]) -> RemoteLocalSpeedometer? {
        let rawName = (dict["model_name"] as? String)
            ?? (dict["model_display"] as? String)
            ?? (dict["model"] as? String)
            ?? ""
        let modelName = FleetAutoHealManager.clampAscii(rawName, maxChars: maxModelNameChars)
        let rawTps = (dict["tokens_per_sec"] as? NSNumber)?.doubleValue
            ?? (dict["tok_s"] as? NSNumber)?.doubleValue
            ?? 0.0
        let tps = rawTps.isFinite ? min(max(rawTps, 0.0), 999.9) : 0.0
        guard !modelName.isEmpty || tps > 0 else { return nil }
        let displayModel = modelName.isEmpty ? "Local AI" : modelName
        let rawTtft = (dict["ttft_ms"] as? NSNumber)?.intValue ?? 0
        let ttftMs = min(max(rawTtft, 0), 60_000)
        let comp = ((dict["composite_score"] as? NSNumber) ?? (dict["composite"] as? NSNumber))
            .map { min(max($0.intValue, 0), 9_999) }
        let fPass = (dict["frozen_pass"] as? NSNumber).map { min(max($0.intValue, 0), 999) }
        let fTotal = (dict["frozen_total"] as? NSNumber).map { min(max($0.intValue, 0), 999) }
        let harm = max(0, ((dict["harm_count"] as? NSNumber) ?? (dict["harm"] as? NSNumber))?.intValue ?? 0)
        let rawThermal = (dict["thermal_state"] as? String ?? "nominal")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let thermal: String
        switch rawThermal {
        case "quiet_throttled", "throttled", "serious", "critical":
            thermal = "quiet_throttled"
        case "fair", "warm":
            thermal = "fair"
        default:
            thermal = "nominal"
        }
        let palette = harm > 0 ? "pilotRose" : (thermal == "quiet_throttled" ? "pilotViolet" : "pilotSky")
        return RemoteLocalSpeedometer(
            modelName: displayModel,
            tokensPerSec: tps,
            ttftMs: ttftMs,
            compositeScore: comp,
            frozenPass: fPass,
            frozenTotal: fTotal,
            harmCount: harm,
            thermalState: thermal,
            palette: palette
        )
    }
}

// MARK: - AF-43 Gaming-Safe Peer Shield Badge (Windows Fullscreen-Game Guard)

/// Compact read-only Gaming-Safe Peer Shield status mirrored to iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch when a Windows peer is in a fullscreen game.
/// Always uses Pip `pilotSky` (zero prohibited colors, zero modal alerts, zero private host/process leaks).
struct RemoteGameShieldStatus: Codable, Equatable, Sendable {
    let active: Bool
    let peerNode: String
    let peerDisplayName: String
    let blockedFgCalls: Int
    let allowedBgCalls: Int
    let palette: String

    var compactBadge: String { "Gaming safe | bg only" }

    var detailLine: String {
        let base = "\(peerDisplayName) protected in fullscreen game; background tools stay silent."
        if blockedFgCalls > 0 || allowedBgCalls > 0 {
            return "\(base) (\(blockedFgCalls) fg blocked, \(allowedBgCalls) bg ok)"
        }
        return base
    }

    enum CodingKeys: String, CodingKey {
        case active, palette
        case peerNode = "peer_node"
        case peerDisplayName = "peer_display_name"
        case blockedFgCalls = "blocked_fg_calls"
        case allowedBgCalls = "allowed_bg_calls"
    }
}

/// Fail-closed parser for `AF-43` Gaming-Safe Peer Shield wire telemetry (`game_shield_active`).
enum GameShieldParser {
    static let maxDisplayChars = 28

    static func parse(_ dict: [String: Any]) -> RemoteGameShieldStatus? {
        let nested = (dict["game_shield"] as? [String: Any]) ?? (dict["windows_game_shield"] as? [String: Any])
        let src = nested ?? dict
        let active = (src["game_shield_active"] as? Bool)
            ?? (src["active"] as? Bool)
            ?? (dict["game_shield_active"] as? Bool)
            ?? false
        guard active else { return nil }
        let rawNode = (src["peer_node"] as? String)
            ?? (src["node_id"] as? String)
            ?? "windows-pc"
        let cleanNode = GoalRecipeGuard.sanitizeID(rawNode)
        let safeNode = cleanNode.isEmpty ? "windows-pc" : cleanNode
        let rawDisplay = (src["peer_display_name"] as? String)
            ?? (src["peer_name"] as? String)
            ?? (src["display_name"] as? String)
            ?? "Windows PC"
        let cleanDisplay = SessionContinuityBroker.redactLine(rawDisplay, maxChars: maxDisplayChars)
        let safeDisplay = cleanDisplay.isEmpty ? "Windows PC" : cleanDisplay
        let blockedFg = max(0, (src["blocked_fg_calls"] as? NSNumber)?.intValue ?? 0)
        let allowedBg = max(0, (src["allowed_bg_calls"] as? NSNumber)?.intValue ?? 0)
        return RemoteGameShieldStatus(
            active: true,
            peerNode: safeNode,
            peerDisplayName: safeDisplay,
            blockedFgCalls: blockedFg,
            allowedBgCalls: allowedBg,
            palette: "pilotSky"
        )
    }
}

// MARK: - UF-29 Calm Goal-Completion Digest Pill

/// 2-line plain-language Goal-Completion Digest pill mirrored across Mac, iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch (`UF-29`, lock-stepped with Cycle 26 RFC).
/// Auto-mutes chimes/banners during Quiet Focus, Screen-Share Shield, or Gaming-Safe Shield;
/// scrubs personal paths, secrets, and sensitive Lock-Screen filenames (`config.toml`, `.env`, `id_rsa`, `*.pem`);
/// offers 1-tap Receipt, Undo, and Replay (0 tok) preserving committing countdown barriers in strict Pip trans palette.
struct RemoteGoalDigest: Codable, Equatable, Sendable {
    let goalID: String
    let headline: String
    let summaryLine: String
    let stepsCompleted: Int
    let elapsedSeconds: Int
    let canUndo: Bool
    let canZeroTokenReplay: Bool
    var replayNeedsCountdown: Bool = false
    var outcome: String = "succeeded"
    var recipeID: String? = nil
    let mutedByShield: Bool
    let palette: String

    var compactBadge: String {
        let short = headline.count > 24 ? String(headline.prefix(24)) : headline
        return mutedByShield ? "Quiet: \(short)" : short
    }

    var shouldAlertAudibly: Bool { !mutedByShield }

    var isFailedOutcome: Bool {
        outcome == "failed" || outcome == "aborted" || outcome == "failed_or_aborted"
    }

    enum CodingKeys: String, CodingKey {
        case headline, palette, outcome
        case goalID = "goal_id"
        case summaryLine = "summary_line"
        case stepsCompleted = "steps_completed"
        case elapsedSeconds = "elapsed_seconds"
        case canUndo = "can_undo"
        case canZeroTokenReplay = "can_zero_token_replay"
        case replayNeedsCountdown = "replay_needs_countdown"
        case recipeID = "recipe_id"
        case mutedByShield = "muted_by_shield"
    }
}

/// Fail-closed parser & quiet-shield arbiter for `UF-29` Calm Goal-Completion Digest.
enum GoalDigestArbiter {
    static let maxHeadlineChars = 68
    static let maxSummaryChars = 68

    private static let sensitiveExactNames: Set<String> = [
        ".env", "config.toml", "id_rsa", "id_ed25519",
        "credentials.json", "secrets.json", "cookies.sqlite",
    ]
    private static let sensitiveExtensions: [String] = [".pem", ".key", ".p12", ".pfx", ".kdbx"]

    static func scrubSensitiveBasenames(_ raw: String, maxChars: Int) -> String {
        let base = SessionContinuityBroker.redactLine(raw, maxChars: maxChars * 2)
        guard !base.isEmpty else { return "" }
        let scrubbed = base.split(whereSeparator: \.isWhitespace).map { token -> String in
            let s = String(token)
            var trimmed = s.trimmingCharacters(in: CharacterSet(charactersIn: ",;:()[]{}\"'"))
            while trimmed.hasSuffix(".") {
                trimmed.removeLast()
            }
            let leaf = trimmed.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? trimmed
            let low = leaf.lowercased()
            if sensitiveExactNames.contains(low)
                || low.hasPrefix(".env.")
                || sensitiveExtensions.contains(where: { low.hasSuffix($0) }) {
                return "<file>"
            }
            return s
        }.joined(separator: " ")
        return String(scrubbed.prefix(maxChars))
    }

    static func evaluate(
        digest: RemoteGoalDigest,
        focusShield: RemoteFocusShield?,
        gameShield: RemoteGameShieldStatus?
    ) -> RemoteGoalDigest {
        let shielded = (focusShield?.isShielded == true) || (gameShield?.active == true)
        let muted = digest.mutedByShield || shielded
        let failed = digest.isFailedOutcome
        let palette: String
        if failed || digest.palette == "pilotRose" {
            palette = "pilotRose"
        } else if muted || digest.palette == "pilotViolet" {
            palette = "pilotViolet"
        } else {
            palette = "pilotSky"
        }
        return RemoteGoalDigest(
            goalID: digest.goalID,
            headline: digest.headline,
            summaryLine: digest.summaryLine,
            stepsCompleted: digest.stepsCompleted,
            elapsedSeconds: digest.elapsedSeconds,
            canUndo: digest.canUndo,
            canZeroTokenReplay: failed ? false : digest.canZeroTokenReplay,
            replayNeedsCountdown: digest.replayNeedsCountdown,
            outcome: digest.outcome,
            recipeID: digest.recipeID,
            mutedByShield: muted,
            palette: palette
        )
    }

    static func parse(
        _ dict: [String: Any],
        focusShield: RemoteFocusShield? = nil,
        gameShield: RemoteGameShieldStatus? = nil
    ) -> RemoteGoalDigest? {
        let src = (dict["goal_digest"] as? [String: Any])
            ?? (dict["completion_digest"] as? [String: Any])
            ?? dict
        if let active = src["active"] as? Bool, !active {
            return nil
        }
        let rawHeadline = (src["headline"] as? String)
            ?? (src["line1"] as? String)
            ?? (src["l1"] as? String)
            ?? (src["title"] as? String)
            ?? ""
        let headline = scrubSensitiveBasenames(rawHeadline, maxChars: maxHeadlineChars)
        guard !headline.isEmpty else { return nil }
        let rawSummary = (src["summary_line"] as? String)
            ?? (src["line2"] as? String)
            ?? (src["l2"] as? String)
            ?? (src["summary"] as? String)
            ?? "Finished your task cleanly."
        let summary = scrubSensitiveBasenames(rawSummary, maxChars: maxSummaryChars)
        let safeSummary = summary.isEmpty ? "Finished your task cleanly." : summary
        let rawGoalID = (src["goal_id"] as? String) ?? "goal-done"
        let cleanGoalID = GoalRecipeGuard.sanitizeID(rawGoalID)
        let goalID = cleanGoalID.isEmpty ? "goal-done" : cleanGoalID
        let steps = max(0, (src["steps_completed"] as? NSNumber)?.intValue ?? (src["completed_steps"] as? NSNumber)?.intValue ?? (src["step"] as? NSNumber)?.intValue ?? 0)
        let elapsed = max(0, (src["elapsed_seconds"] as? NSNumber)?.intValue ?? (src["duration_s"] as? NSNumber)?.intValue ?? (src["elapsed"] as? NSNumber)?.intValue ?? 0)
        let rawOutcome = ((src["outcome"] as? String) ?? "succeeded").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let outcome: String
        switch rawOutcome {
        case "failed", "aborted", "failed_or_aborted":
            outcome = "failed"
        case "partial", "partial_with_warning":
            outcome = "partial"
        default:
            outcome = "succeeded"
        }
        let canUndo = (src["can_undo"] as? Bool) ?? (src["undo"] as? Bool) ?? false
        let rawZeroTok = (src["can_zero_token_replay"] as? Bool) ?? (src["zero_tok"] as? Bool) ?? (src["replay"] as? Bool) ?? false
        let canZeroTok = outcome == "failed" ? false : rawZeroTok
        let replayCountdown = (src["replay_needs_countdown"] as? Bool) ?? (src["cd"] as? Bool) ?? (src["has_irreversible_steps"] as? Bool) ?? false
        let rawRecipeID = src["recipe_id"] as? String
        let cleanRecipeID = rawRecipeID.map(GoalRecipeGuard.sanitizeID).flatMap { $0.isEmpty ? nil : $0 }
        let rawMuted = (src["muted_by_shield"] as? Bool) ?? (src["muted"] as? Bool) ?? false
        let rawPal = src["palette"] as? String ?? (outcome == "failed" ? "pilotRose" : (outcome == "partial" ? "pilotViolet" : "pilotSky"))
        let basePalette: String
        if outcome == "failed" || rawPal == "pilotRose" {
            basePalette = "pilotRose"
        } else if outcome == "partial" || rawPal == "pilotViolet" {
            basePalette = "pilotViolet"
        } else {
            basePalette = "pilotSky"
        }
        let base = RemoteGoalDigest(
            goalID: goalID,
            headline: headline,
            summaryLine: safeSummary,
            stepsCompleted: steps,
            elapsedSeconds: elapsed,
            canUndo: canUndo,
            canZeroTokenReplay: canZeroTok,
            replayNeedsCountdown: replayCountdown,
            outcome: outcome,
            recipeID: cleanRecipeID,
            mutedByShield: rawMuted,
            palette: basePalette
        )
        return evaluate(digest: base, focusShield: focusShield, gameShield: gameShield)
    }
}

// MARK: - UF-30 "What Changed?" Diff & 1-Tap Selective Rollback Sheet

/// One plain-language entry in Pilot's "What Changed?" rollback sheet (`UF-30`).
/// Committing or irreversible items ALWAYS fail closed (`reversible == false`, `palette == "pilotViolet"`,
/// `"Can't undo"` badge) and NEVER show a fake Undo button.
struct RemoteChangeDiffItem: Codable, Equatable, Sendable, Identifiable {
    let itemID: String
    let category: String
    let title: String
    let detail: String
    let reversible: Bool
    var undone: Bool = false
    var committingReason: String? = nil
    let palette: String

    var id: String { itemID }

    var canUndoNow: Bool { reversible && !undone }

    var statusBadge: String {
        if undone { return "Undone" }
        return reversible ? "Undo" : "Can't undo"
    }

    enum CodingKeys: String, CodingKey {
        case category, title, detail, reversible, undone, palette
        case itemID = "item_id"
        case committingReason = "committing_reason"
    }
}

/// Complete bounded "What Changed?" diff sheet mirrored across Mac, iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch (`UF-30`).
struct RemoteChangeDiffSheet: Codable, Equatable, Sendable {
    let goalID: String
    let headline: String
    let items: [RemoteChangeDiffItem]
    let palette: String

    var reversibleCount: Int { items.filter(\.canUndoNow).count }
    var irreversibleCount: Int { items.filter { !$0.reversible && !$0.undone }.count }
    var canUndoAll: Bool { reversibleCount > 0 }

    var compactBadge: String {
        let total = items.count
        let rev = reversibleCount
        if rev > 0 {
            return "\(total) change\(total == 1 ? "" : "s") | \(rev) undo"
        }
        return "\(total) change\(total == 1 ? "" : "s") | fixed"
    }

    enum CodingKeys: String, CodingKey {
        case headline, items, palette
        case goalID = "goal_id"
    }
}

/// Fail-closed parser & selective-rollback arbiter for `UF-30` "What Changed?".
enum ChangeDiffBroker {
    static let maxItems = 12
    static let maxTitleChars = 56
    static let maxDetailChars = 76
    static let maxReasonChars = 48

    private static let allowedCategories: Set<String> = ["file", "setting", "tab", "app", "action"]

    static func parse(_ dict: [String: Any]) -> RemoteChangeDiffSheet? {
        let src = (dict["change_diff"] as? [String: Any])
            ?? (dict["what_changed"] as? [String: Any])
            ?? (dict["rollback_sheet"] as? [String: Any])
            ?? dict
        if let active = src["active"] as? Bool, !active {
            return nil
        }
        let rawItems = (src["items"] as? [[String: Any]]) ?? (src["changes"] as? [[String: Any]])
        guard let rawItems, !rawItems.isEmpty else { return nil }
        var items: [RemoteChangeDiffItem] = []
        items.reserveCapacity(min(rawItems.count, maxItems))
        var seenIDs: Set<String> = []
        for (idx, raw) in rawItems.prefix(maxItems).enumerated() {
            let rawID = (raw["item_id"] as? String) ?? (raw["id"] as? String) ?? "chg-\(idx + 1)"
            let cleanID = GoalRecipeGuard.sanitizeID(rawID)
            let itemID = cleanID.isEmpty ? "chg-\(idx + 1)" : cleanID
            guard seenIDs.insert(itemID).inserted else { continue }
            let rawCat = ((raw["category"] as? String) ?? (raw["kind"] as? String) ?? "action")
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            let category = allowedCategories.contains(rawCat) ? rawCat : "action"
            let rawTitle = (raw["title"] as? String) ?? (raw["summary"] as? String) ?? ""
            let title = GoalDigestArbiter.scrubSensitiveBasenames(rawTitle, maxChars: maxTitleChars)
            guard !title.isEmpty else { continue }
            let rawDetail = (raw["detail"] as? String) ?? (raw["description"] as? String) ?? ""
            let detail = GoalDigestArbiter.scrubSensitiveBasenames(rawDetail, maxChars: maxDetailChars)
            let undone = raw["undone"] as? Bool ?? false
            let committing = (raw["committing"] as? Bool == true)
                || (raw["irreversible"] as? Bool == true)
                || (raw["permanent"] as? Bool == true)
            let rawReversible = (raw["reversible"] as? Bool) ?? (raw["can_undo"] as? Bool) ?? false
            // Fail closed: committing/irreversible items NEVER advertise undo.
            let reversible = rawReversible && !committing
            let reason: String?
            if !reversible {
                let rawReason = (raw["committing_reason"] as? String) ?? (raw["reason"] as? String) ?? "Sent or permanent"
                let cleanReason = GoalDigestArbiter.scrubSensitiveBasenames(rawReason, maxChars: maxReasonChars)
                reason = cleanReason.isEmpty ? "Sent or permanent" : cleanReason
            } else {
                reason = nil
            }
            let palette = (reversible && !undone) ? "pilotSky" : "pilotViolet"
            items.append(RemoteChangeDiffItem(
                itemID: itemID,
                category: category,
                title: title,
                detail: detail,
                reversible: reversible,
                undone: undone,
                committingReason: reason,
                palette: palette
            ))
        }
        guard !items.isEmpty else { return nil }
        let rawGoalID = (src["goal_id"] as? String) ?? "goal-diff"
        let cleanGoalID = GoalRecipeGuard.sanitizeID(rawGoalID)
        let goalID = cleanGoalID.isEmpty ? "goal-diff" : cleanGoalID
        let rawHead = (src["headline"] as? String) ?? "What Pilot changed"
        let cleanHead = GoalDigestArbiter.scrubSensitiveBasenames(rawHead, maxChars: maxTitleChars)
        let headline = cleanHead.isEmpty ? "What Pilot changed" : cleanHead
        let palette = items.contains(where: \.canUndoNow) ? "pilotSky" : "pilotViolet"
        return RemoteChangeDiffSheet(
            goalID: goalID,
            headline: headline,
            items: items,
            palette: palette
        )
    }

    static func canUndo(itemID rawID: String, in sheet: RemoteChangeDiffSheet?) -> (allowed: Bool, status: String) {
        let cleanID = GoalRecipeGuard.sanitizeID(rawID)
        guard !cleanID.isEmpty else { return (false, "invalid_change_item_id") }
        guard let sheet else { return (false, "no_change_diff_loaded") }
        guard let item = sheet.items.first(where: { $0.itemID == cleanID }) else {
            return (false, "change_item_not_found")
        }
        if item.undone { return (false, "item_already_undone") }
        guard item.reversible else { return (false, "item_not_reversible") }
        return (true, "undo_item_queued")
    }

    static func canUndoAll(in sheet: RemoteChangeDiffSheet?) -> (allowed: Bool, status: String) {
        guard let sheet else { return (false, "no_change_diff_loaded") }
        guard sheet.canUndoAll else { return (false, "no_reversible_changes") }
        return (true, "undo_all_queued")
    }

    static func markUndone(itemID: String, in sheet: RemoteChangeDiffSheet) -> RemoteChangeDiffSheet {
        let updated = sheet.items.map { item -> RemoteChangeDiffItem in
            guard item.itemID == itemID, item.reversible else { return item }
            return RemoteChangeDiffItem(
                itemID: item.itemID,
                category: item.category,
                title: item.title,
                detail: item.detail,
                reversible: item.reversible,
                undone: true,
                committingReason: item.committingReason,
                palette: "pilotViolet"
            )
        }
        let palette = updated.contains(where: \.canUndoNow) ? "pilotSky" : "pilotViolet"
        return RemoteChangeDiffSheet(goalID: sheet.goalID, headline: sheet.headline, items: updated, palette: palette)
    }

    static func markAllReversibleUndone(in sheet: RemoteChangeDiffSheet) -> RemoteChangeDiffSheet {
        let updated = sheet.items.map { item -> RemoteChangeDiffItem in
            guard item.reversible else { return item }
            return RemoteChangeDiffItem(
                itemID: item.itemID,
                category: item.category,
                title: item.title,
                detail: item.detail,
                reversible: item.reversible,
                undone: true,
                committingReason: item.committingReason,
                palette: "pilotViolet"
            )
        }
        return RemoteChangeDiffSheet(goalID: sheet.goalID, headline: sheet.headline, items: updated, palette: "pilotViolet")
    }
}

// MARK: - UF-31 Full-Duplex Live Voice + Screen Barge-In Rail

/// Live full-duplex voice + screen rail state mirrored across Mac, iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch (`UF-31`).
/// Visibly guarantees committing actions (`send`/`delete`/`buy`/`publish`) stay held
/// until speech finishes, with 1-tap `Interrupt` (`barge_in`) and `Hold Send/Buy` (`hold_commit`).
/// Strict Pip trans palette (`pilotSky`/`pilotViolet`/`pilotRose`); zero prohibited colors.
struct RemoteDuplexVoiceRail: Codable, Equatable, Sendable {
    let state: String
    let stateLabel: String
    let liveTranscript: String
    let activeStep: String
    let committingHeldUntilSpeechEnd: Bool
    var pendingCommittingAction: String? = nil
    let generation: UInt64
    let palette: String

    var isHoldingRiskyStep: Bool { state == "holding_risky_step" || pendingCommittingAction != nil }
    var canInterrupt: Bool { state != "quiet" }
    var canHoldCommit: Bool { state != "holding_risky_step" }

    var safetyGuaranteeLine: String {
        if let pending = pendingCommittingAction, !pending.isEmpty {
            return "Held until you finish speaking: \(pending)"
        }
        return "Send, Delete, Buy, and Publish stay held while you talk."
    }

    var compactBadge: String {
        switch state {
        case "holding_risky_step": return "Holding risky step"
        case "working_while_talking": return "Working while talking"
        case "superseded": return "Superseded"
        case "quiet": return "Quiet"
        default: return "Listening"
        }
    }

    enum CodingKeys: String, CodingKey {
        case state, generation, palette
        case stateLabel = "state_label"
        case liveTranscript = "live_transcript"
        case activeStep = "active_step"
        case committingHeldUntilSpeechEnd = "committing_held_until_speech_end"
        case pendingCommittingAction = "pending_committing_action"
    }
}

/// Fail-closed parser & state-transition arbiter for `UF-31` Full-Duplex Barge-In Rail.
enum DuplexVoiceRailArbiter {
    static let maxTranscriptChars = 64
    static let maxStepChars = 56
    static let maxPendingChars = 48

    private static let committingVerbs: Set<String> = [
        "send", "delete", "buy", "publish", "pay", "purchase", "transfer", "submit", "remove", "erase",
    ]

    static func containsCommittingVerb(_ raw: String) -> Bool {
        let tokens = raw.lowercased().split { !$0.isLetter && !$0.isNumber }
        return tokens.contains { committingVerbs.contains(String($0)) }
    }

    static func label(for state: String) -> String {
        switch state {
        case "listening": return "Listening"
        case "working_while_talking": return "Working while talking"
        case "superseded": return "Superseded"
        case "holding_risky_step": return "Holding risky step"
        default: return "Quiet"
        }
    }

    static func palette(for state: String, hasPendingCommit: Bool) -> String {
        switch state {
        case "listening", "working_while_talking":
            return hasPendingCommit ? "pilotViolet" : "pilotSky"
        case "holding_risky_step":
            return hasPendingCommit ? "pilotRose" : "pilotViolet"
        default:
            return "pilotViolet"
        }
    }

    static func parse(
        _ dict: [String: Any],
        focusShield: RemoteFocusShield? = nil,
        gameShield: RemoteGameShieldStatus? = nil
    ) -> RemoteDuplexVoiceRail? {
        let src = (dict["duplex_voice_rail"] as? [String: Any])
            ?? (dict["barge_in_rail"] as? [String: Any])
            ?? (dict["full_duplex"] as? [String: Any])
            ?? dict
        if let active = src["active"] as? Bool, !active {
            return nil
        }
        let rawState = ((src["state"] as? String) ?? (src["mode"] as? String) ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let rawTranscript = (src["live_transcript"] as? String) ?? (src["transcript"] as? String) ?? ""
        let rawStep = (src["active_step"] as? String) ?? (src["step"] as? String) ?? ""
        let rawPending = (src["pending_committing_action"] as? String) ?? (src["held_action"] as? String)
        let transcript = GoalDigestArbiter.scrubSensitiveBasenames(rawTranscript, maxChars: maxTranscriptChars)
        let step = GoalDigestArbiter.scrubSensitiveBasenames(rawStep, maxChars: maxStepChars)
        let pending = rawPending
            .map { GoalDigestArbiter.scrubSensitiveBasenames($0, maxChars: maxPendingChars) }
            .flatMap { $0.isEmpty ? nil : $0 }

        let explicitHold = (src["committing_held_until_speech_end"] as? Bool) ?? (src["hold_commit"] as? Bool)
        let speechRisky = containsCommittingVerb(rawTranscript) || containsCommittingVerb(rawStep) || pending != nil
        var state: String
        switch rawState {
        case "listening", "working_while_talking", "superseded", "holding_risky_step", "quiet":
            state = rawState
        case "working":
            state = "working_while_talking"
        case "holding", "hold":
            state = "holding_risky_step"
        default:
            if !transcript.isEmpty && !step.isEmpty {
                state = "working_while_talking"
            } else if !transcript.isEmpty {
                state = "listening"
            } else {
                return nil
            }
        }
        // Fail closed: any risky/committing action while speaking promotes state to holding_risky_step.
        if speechRisky && (state == "listening" || state == "working_while_talking") {
            state = "holding_risky_step"
        }
        let shielded = (focusShield?.isShielded == true) || (gameShield?.active == true)
        if shielded && state == "listening" && pending == nil && !speechRisky {
            state = "quiet"
        }
        // Committing actions are ALWAYS held until speech ends whenever rail is active.
        let committingHeld = (explicitHold ?? true) || speechRisky || state != "quiet"
        let effectivePending = pending ?? (speechRisky ? "Send/Delete/Buy held" : nil)
        let gen = (src["generation"] as? NSNumber)?.uint64Value ?? 1
        return RemoteDuplexVoiceRail(
            state: state,
            stateLabel: label(for: state),
            liveTranscript: transcript,
            activeStep: step,
            committingHeldUntilSpeechEnd: committingHeld,
            pendingCommittingAction: effectivePending,
            generation: gen,
            palette: palette(for: state, hasPendingCommit: effectivePending != nil)
        )
    }

    static func applyBargeIn(to existing: RemoteDuplexVoiceRail?) -> RemoteDuplexVoiceRail {
        let gen = (existing?.generation ?? 0) &+ 1
        let pending = existing?.pendingCommittingAction
        return RemoteDuplexVoiceRail(
            state: "superseded",
            stateLabel: label(for: "superseded"),
            liveTranscript: existing?.liveTranscript ?? "",
            activeStep: "Interrupted previous step",
            committingHeldUntilSpeechEnd: true,
            pendingCommittingAction: pending,
            generation: gen,
            palette: "pilotViolet"
        )
    }

    static func applyHoldCommit(to existing: RemoteDuplexVoiceRail?) -> RemoteDuplexVoiceRail {
        let gen = (existing?.generation ?? 0) &+ 1
        let pending = existing?.pendingCommittingAction ?? "Send/Delete/Buy held"
        return RemoteDuplexVoiceRail(
            state: "holding_risky_step",
            stateLabel: label(for: "holding_risky_step"),
            liveTranscript: existing?.liveTranscript ?? "",
            activeStep: existing?.activeStep ?? "Waiting for speech to finish",
            committingHeldUntilSpeechEnd: true,
            pendingCommittingAction: pending,
            generation: gen,
            palette: "pilotRose"
        )
    }
}

// MARK: - UF-32 Visual Progress & Speedometer Growth Card

/// Scannable plain-language visual progress & local-AI speedometer growth card (`UF-32`).
/// Renders pure-SwiftUI progress bars and sparklines across Mac, iPhone Duo, Dynamic Island,
/// and Apple Watch in strict Pip trans palette (`pilotSky`/`pilotViolet`), zero prohibited colors.
struct RemoteGrowthCard: Codable, Equatable, Sendable {
    let headline: String
    let speedupX: Double
    let tokenSavingsPct: Int
    let zeroTokenReplays: Int
    let localTokPerSec: Double
    let tokPerSecTrend: [Double]
    let modelLabel: String
    let palette: String

    var compactBadge: String {
        let spd = String(format: "%.1fx", speedupX)
        return "\(spd) faster | \(tokenSavingsPct)% saved"
    }

    /// Normalized `[0.15...1.0]` bar heights for pure-SwiftUI sparkline rendering (safe on flat/empty arrays).
    var sparklineNormalized: [Double] {
        guard !tokPerSecTrend.isEmpty else { return [] }
        let peak = max(tokPerSecTrend.max() ?? 1.0, 1.0)
        return tokPerSecTrend.map { val in
            let ratio = max(0.0, min(1.0, val / peak))
            return 0.15 + ratio * 0.85
        }
    }

    enum CodingKeys: String, CodingKey {
        case headline, palette
        case speedupX = "speedup_x"
        case tokenSavingsPct = "token_savings_pct"
        case zeroTokenReplays = "zero_token_replays"
        case localTokPerSec = "local_tok_per_sec"
        case tokPerSecTrend = "tok_per_sec_trend"
        case modelLabel = "model_label"
    }
}

/// Fail-closed parser & rolling-trend synthesizer for `UF-32` Visual Progress & Speedometer Growth Card.
enum GrowthCardParser {
    static let maxHeadlineChars = 56
    static let maxModelChars = 32
    static let maxTrendPoints = 12

    private static func clampDouble(_ raw: Double, min lo: Double, max hi: Double) -> Double {
        guard raw.isFinite else { return lo }
        return Swift.min(Swift.max(raw, lo), hi)
    }

    static func parse(_ dict: [String: Any]) -> RemoteGrowthCard? {
        let src = (dict["growth_card"] as? [String: Any])
            ?? (dict["visual_progress"] as? [String: Any])
            ?? (dict["speedometer_growth"] as? [String: Any])
            ?? dict
        if let active = src["active"] as? Bool, !active {
            return nil
        }
        let rawSpeed = (src["speedup_x"] as? NSNumber)?.doubleValue
        let rawSavings = (src["token_savings_pct"] as? NSNumber)?.intValue
        let rawZeroTok = (src["zero_token_replays"] as? NSNumber)?.intValue
        let rawTps = (src["local_tok_per_sec"] as? NSNumber)?.doubleValue
            ?? (src["tokens_per_sec"] as? NSNumber)?.doubleValue
        guard rawSpeed != nil || rawSavings != nil || rawZeroTok != nil || rawTps != nil else {
            return nil
        }
        let speedup = clampDouble(rawSpeed ?? 1.0, min: 1.0, max: 50.0)
        let savings = min(max(rawSavings ?? 0, 0), 100)
        let zeroTok = max(0, rawZeroTok ?? 0)
        let tps = clampDouble(rawTps ?? 0.0, min: 0.0, max: 500.0)

        var trend: [Double] = []
        if let rawTrend = src["tok_per_sec_trend"] as? [NSNumber] {
            trend = rawTrend.suffix(maxTrendPoints).map { clampDouble($0.doubleValue, min: 0.0, max: 500.0) }
        }
        if trend.isEmpty && tps > 0 {
            trend = [tps]
        }

        let rawHead = (src["headline"] as? String) ?? "Pilot Speed & Savings"
        let cleanHead = GoalDigestArbiter.scrubSensitiveBasenames(rawHead, maxChars: maxHeadlineChars)
        let headline = cleanHead.isEmpty ? "Pilot Speed & Savings" : cleanHead

        let rawModel = (src["model_label"] as? String) ?? (src["model_name"] as? String) ?? "Holo-Pilot-4B"
        let cleanModel = GoalDigestArbiter.scrubSensitiveBasenames(rawModel, maxChars: maxModelChars)
        let modelLabel = cleanModel.isEmpty ? "Holo-Pilot-4B" : cleanModel

        let palette = (savings >= 50 || speedup >= 1.5 || tps >= 30.0) ? "pilotSky" : "pilotViolet"
        return RemoteGrowthCard(
            headline: headline,
            speedupX: (speedup * 10.0).rounded() / 10.0,
            tokenSavingsPct: savings,
            zeroTokenReplays: zeroTok,
            localTokPerSec: (tps * 10.0).rounded() / 10.0,
            tokPerSecTrend: trend,
            modelLabel: modelLabel,
            palette: palette
        )
    }

    static func synthesize(
        efficiency: RemoteEfficiencySummary?,
        speedometer: RemoteLocalSpeedometer?,
        trendHistory: [Double]
    ) -> RemoteGrowthCard? {
        guard efficiency != nil || speedometer != nil else { return nil }
        let savings = min(max(efficiency?.localFreePct ?? 0, 0), 100)
        let zeroTok = max(0, efficiency?.zeroTokenReplays ?? 0)
        let tps = clampDouble(speedometer?.tokensPerSec ?? 0.0, min: 0.0, max: 500.0)
        let speedupBase = 1.0 + (Double(savings) / 100.0) * 1.5 + (zeroTok > 0 ? 0.5 : 0.0)
        let speedup = (clampDouble(speedupBase, min: 1.0, max: 50.0) * 10.0).rounded() / 10.0
        let cleanTrend = trendHistory.suffix(maxTrendPoints).map { clampDouble($0, min: 0.0, max: 500.0) }
        let trend = cleanTrend.isEmpty ? (tps > 0 ? [tps] : []) : Array(cleanTrend)
        let rawModel = speedometer?.modelName ?? efficiency?.activeModelDisplay ?? "Holo-Pilot-4B"
        let cleanModel = GoalDigestArbiter.scrubSensitiveBasenames(rawModel, maxChars: maxModelChars)
        let modelLabel = cleanModel.isEmpty ? "Holo-Pilot-4B" : cleanModel
        let palette = (savings >= 50 || speedup >= 1.5 || tps >= 30.0) ? "pilotSky" : "pilotViolet"
        return RemoteGrowthCard(
            headline: "Pilot Speed & Savings",
            speedupX: speedup,
            tokenSavingsPct: savings,
            zeroTokenReplays: zeroTok,
            localTokPerSec: (tps * 10.0).rounded() / 10.0,
            tokPerSecTrend: trend,
            modelLabel: modelLabel,
            palette: palette
        )
    }
}

// MARK: - UF-33 Privacy Shield & 1-Tap Zero-Retention Wipe Drawer

/// Live Privacy Shield & Zero-Retention Wipe state wire-locked with Desktop `UF-20`
/// (`privacy_shield.rs`: `zero_retention`, `sensitive_active`, `kv_epoch`, `entries_wiped`).
/// Strict Pip trans palette (`pilotSky`/`pilotViolet`/`pilotRose`), zero prohibited colors, zero alerts.
struct RemotePrivacyShieldDrawer: Codable, Equatable, Sendable {
    let zeroRetention: Bool
    let sensitiveActive: Bool
    let kvEpoch: UInt64
    let entriesWiped: Int
    let redactionsTotal: Int
    let lastWipeSummary: String
    let palette: String

    var compactBadge: String {
        if sensitiveActive { return "Private Blank" }
        if zeroRetention { return "Zero-Ret | KV e\(kvEpoch)" }
        return "Shield | KV e\(kvEpoch)"
    }

    var statusHeadline: String {
        if sensitiveActive { return "Private window blanked" }
        return zeroRetention ? "Zero-Retention On" : "Privacy Shield Active"
    }

    enum CodingKeys: String, CodingKey {
        case palette
        case zeroRetention = "zero_retention"
        case sensitiveActive = "sensitive_active"
        case kvEpoch = "kv_epoch"
        case entriesWiped = "entries_wiped"
        case redactionsTotal = "redactions_total"
        case lastWipeSummary = "last_wipe_summary"
    }
}

/// Fail-closed parser & state updater for `UF-33` Privacy Shield & 1-Tap Zero-Retention Wipe Drawer.
enum PrivacyShieldDrawerArbiter {
    static let maxSummaryChars = 72

    static func palette(zeroRetention: Bool, sensitiveActive: Bool, redactions: Int) -> String {
        if sensitiveActive { return "pilotRose" }
        if zeroRetention || redactions > 0 { return "pilotViolet" }
        return "pilotSky"
    }

    static func parse(_ dict: [String: Any]) -> RemotePrivacyShieldDrawer? {
        let src = (dict["privacy_drawer"] as? [String: Any])
            ?? (dict["privacy_shield"] as? [String: Any])
            ?? (dict["privacy_wipe"] as? [String: Any])
            ?? dict
        let hasSignal = src["zero_retention"] != nil
            || src["sensitive_active"] != nil
            || src["kv_epoch"] != nil
            || src["entries_wiped"] != nil
            || src["live_compactor_entries_wiped"] != nil
        guard hasSignal else { return nil }

        let zeroRet = src["zero_retention"] as? Bool ?? false
        let sensitive = src["sensitive_active"] as? Bool ?? false
        let kvEpoch = max(1, (src["kv_epoch"] as? NSNumber)?.uint64Value ?? 1)
        let wiped = max(
            0,
            (src["entries_wiped"] as? NSNumber)?.intValue
                ?? (src["live_compactor_entries_wiped"] as? NSNumber)?.intValue
                ?? 0
        )
        let redactions = max(
            0,
            (src["redactions_total"] as? NSNumber)?.intValue
                ?? (src["privacy_redactions"] as? NSNumber)?.intValue
                ?? 0
        )
        let rawSummary = (src["last_wipe_summary"] as? String) ?? ""
        let cleanSummary = GoalDigestArbiter.scrubSensitiveBasenames(rawSummary, maxChars: maxSummaryChars)
        return RemotePrivacyShieldDrawer(
            zeroRetention: zeroRet,
            sensitiveActive: sensitive,
            kvEpoch: kvEpoch,
            entriesWiped: wiped,
            redactionsTotal: redactions,
            lastWipeSummary: cleanSummary,
            palette: palette(zeroRetention: zeroRet, sensitiveActive: sensitive, redactions: redactions)
        )
    }

    static func applyWipe(to existing: RemotePrivacyShieldDrawer?, wipedDelta: Int = 0) -> RemotePrivacyShieldDrawer {
        let nextEpoch = max(1, (existing?.kvEpoch ?? 1)) &+ 1
        let totalWiped = max(0, (existing?.entriesWiped ?? 0) + max(0, wipedDelta))
        let zeroRet = existing?.zeroRetention ?? true
        let redactions = existing?.redactionsTotal ?? 0
        return RemotePrivacyShieldDrawer(
            zeroRetention: zeroRet,
            sensitiveActive: false,
            kvEpoch: nextEpoch,
            entriesWiped: totalWiped,
            redactionsTotal: redactions,
            lastWipeSummary: "Wiped session memory and bumped KV epoch \(nextEpoch).",
            palette: palette(zeroRetention: zeroRet, sensitiveActive: false, redactions: redactions)
        )
    }

    static func applyZeroRetention(_ enabled: Bool, to existing: RemotePrivacyShieldDrawer?) -> RemotePrivacyShieldDrawer {
        let kvEpoch = max(1, existing?.kvEpoch ?? 1)
        let sensitive = existing?.sensitiveActive ?? false
        let wiped = existing?.entriesWiped ?? 0
        let redactions = existing?.redactionsTotal ?? 0
        let summary = enabled ? "Zero-Retention enabled: RAM-only session." : "Zero-Retention off: standard local cache."
        return RemotePrivacyShieldDrawer(
            zeroRetention: enabled,
            sensitiveActive: sensitive,
            kvEpoch: kvEpoch,
            entriesWiped: wiped,
            redactionsTotal: redactions,
            lastWipeSummary: summary,
            palette: palette(zeroRetention: enabled, sensitiveActive: sensitive, redactions: redactions)
        )
    }
}

// MARK: - UF-34 Universal Model & Effort Switcher Pill

/// One selectable model route advertised dynamically by the Hub catalog (`Auto Smart`,
/// `Local Holo4`, or any connected live/cloud model) with zero hardcoded provider bias.
struct RemoteModelRouteOption: Codable, Equatable, Sendable, Identifiable {
    let id: String
    let label: String
    let isLocal: Bool
    let isAuto: Bool
    let tokensPerSec: Double

    var scopeTag: String {
        if isAuto { return "Auto" }
        return isLocal ? "Local" : "Cloud"
    }

    enum CodingKeys: String, CodingKey {
        case id, label
        case isLocal = "is_local"
        case isAuto = "is_auto"
        case tokensPerSec = "tokens_per_sec"
    }
}

/// Live Universal Model & Effort Switcher Pill (`UF-34`) mirrored across Mac, iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch.
/// Strict Pip trans palette (`pilotSky`/`pilotViolet`/`pilotRose`), zero modal alerts,
/// scrubbed of API keys, tokens, and filesystem paths.
struct RemoteModelEffortSwitcher: Codable, Equatable, Sendable {
    let activeRouteID: String
    let activeLabel: String
    let isLocalActive: Bool
    let isAutoActive: Bool
    let effortTier: String
    let tokensPerSec: Double
    let options: [RemoteModelRouteOption]
    let palette: String

    var scopeTag: String {
        if isAutoActive { return "Auto" }
        return isLocalActive ? "Local" : "Cloud"
    }

    var effortDisplay: String {
        switch effortTier {
        case "fast": return "Fast"
        case "deep": return "Deep"
        default: return "Balanced"
        }
    }

    var compactBadge: String {
        let short = activeLabel.count > 16 ? String(activeLabel.prefix(16)) : activeLabel
        let tps = Int(tokensPerSec.rounded())
        if tps > 0 {
            return "\(short) | \(effortDisplay) | \(tps) tok/s"
        }
        return "\(short) | \(effortDisplay)"
    }

    enum CodingKeys: String, CodingKey {
        case options, palette
        case activeRouteID = "active_route_id"
        case activeLabel = "active_label"
        case isLocalActive = "is_local_active"
        case isAutoActive = "is_auto_active"
        case effortTier = "effort_tier"
        case tokensPerSec = "tokens_per_sec"
    }
}

/// Fail-closed parser, catalog synthesizer, and optimistic updater for `UF-34`.
enum ModelEffortSwitcherBroker {
    static let maxOptions = 8
    static let maxLabelChars = 28

    static func scrubLabel(_ raw: String, maxChars: Int = maxLabelChars) -> String {
        let base = GoalDigestArbiter.scrubSensitiveBasenames(raw, maxChars: maxChars * 2)
        guard !base.isEmpty else { return "" }
        let parts = base.split(whereSeparator: \.isWhitespace).map { token -> String in
            let s = String(token)
            if DuoHandoffBroker.looksLikeRawSecret(s) || s.lowercased().hasPrefix("bearer") {
                return ""
            }
            return s
        }.filter { !$0.isEmpty }
        let joined = parts.joined(separator: " ")
        return FleetAutoHealManager.clampAscii(joined, maxChars: maxChars)
    }

    static func clampTps(_ raw: Double) -> Double {
        guard raw.isFinite else { return 0.0 }
        let clamped = Swift.min(Swift.max(raw, 0.0), 999.9)
        return (clamped * 10.0).rounded() / 10.0
    }

    static func palette(isLocal: Bool, isAuto: Bool, effortTier: String, throttled: Bool = false) -> String {
        if throttled { return "pilotRose" }
        if !isLocal && !isAuto { return "pilotViolet" }
        if effortTier == "deep" { return "pilotViolet" }
        return "pilotSky"
    }

    static func defaultOptions(localTps: Double = 0.0) -> [RemoteModelRouteOption] {
        [
            RemoteModelRouteOption(id: "auto_smart", label: "Auto Smart", isLocal: true, isAuto: true, tokensPerSec: clampTps(localTps)),
            RemoteModelRouteOption(id: "local_holo4", label: "Local Holo4", isLocal: true, isAuto: false, tokensPerSec: clampTps(localTps)),
        ]
    }

    static func parse(_ dict: [String: Any]) -> RemoteModelEffortSwitcher? {
        let src = (dict["model_switcher"] as? [String: Any])
            ?? (dict["universal_model_switcher"] as? [String: Any])
            ?? (dict["model_catalog"] as? [String: Any])
            ?? dict
        let hasSignal = src["active_route_id"] != nil
            || src["effort_tier"] != nil
            || src["options"] != nil
            || src["routes"] != nil
            || src["catalog_models"] != nil
        guard hasSignal else { return nil }

        let effort = RemoteQuickSequencer.sanitizeEffortTier(src["effort_tier"] as? String ?? "balanced") ?? "balanced"
        let rawTps = (src["tokens_per_sec"] as? NSNumber)?.doubleValue
            ?? (src["tok_s"] as? NSNumber)?.doubleValue
            ?? 0.0
        let tps = clampTps(rawTps)
        let throttled = (src["throttled"] as? Bool ?? false) || (src["fell_back"] as? Bool ?? false)

        var seen: Set<String> = []
        var options: [RemoteModelRouteOption] = []

        func appendOption(_ opt: RemoteModelRouteOption) {
            guard options.count < maxOptions, seen.insert(opt.id).inserted else { return }
            options.append(opt)
        }

        // Always keep Auto Smart & Local Holo4 first with zero third-party provider bias.
        for base in defaultOptions(localTps: tps) {
            appendOption(base)
        }

        if let rawOpts = (src["options"] as? [[String: Any]]) ?? (src["routes"] as? [[String: Any]]) {
            for item in rawOpts {
                guard let rawID = item["id"] as? String,
                      let cleanID = RemoteQuickSequencer.sanitizeModelRouteID(rawID) else { continue }
                let rawLabel = (item["label"] as? String) ?? (item["name"] as? String) ?? cleanID
                let label = scrubLabel(rawLabel)
                guard !label.isEmpty else { continue }
                let isAuto = (item["is_auto"] as? Bool) ?? (cleanID == "auto_smart")
                let isLocal = (item["is_local"] as? Bool) ?? (cleanID.hasPrefix("local_") || isAuto)
                let optTps = clampTps((item["tokens_per_sec"] as? NSNumber)?.doubleValue ?? (isLocal ? tps : 0.0))
                if cleanID == "auto_smart" || cleanID == "local_holo4" {
                    if let idx = options.firstIndex(where: { $0.id == cleanID }) {
                        options[idx] = RemoteModelRouteOption(id: cleanID, label: label, isLocal: isLocal, isAuto: isAuto, tokensPerSec: optTps)
                    }
                } else {
                    appendOption(RemoteModelRouteOption(id: cleanID, label: label, isLocal: isLocal, isAuto: isAuto, tokensPerSec: optTps))
                }
            }
        } else if let rawModels = src["catalog_models"] as? [String] {
            for raw in rawModels {
                guard let cleanID = RemoteQuickSequencer.sanitizeModelRouteID(raw) else { continue }
                let label = scrubLabel(raw)
                guard !label.isEmpty else { continue }
                let low = cleanID.lowercased()
                let isLocal = low.hasPrefix("local") || low.contains("holo")
                appendOption(RemoteModelRouteOption(id: cleanID, label: label, isLocal: isLocal, isAuto: false, tokensPerSec: isLocal ? tps : 0.0))
            }
        }

        let requestedActive = (src["active_route_id"] as? String).flatMap(RemoteQuickSequencer.sanitizeModelRouteID) ?? "auto_smart"
        let matched = options.first(where: { $0.id == requestedActive }) ?? options[0]
        let explicitLabel = (src["active_label"] as? String).map { scrubLabel($0) }.flatMap { $0.isEmpty ? nil : $0 }
        let activeLabel = explicitLabel ?? matched.label
        let activeTps = tps > 0 ? tps : matched.tokensPerSec
        let isLocal = (src["is_local_active"] as? Bool) ?? matched.isLocal
        let isAuto = (src["is_auto_active"] as? Bool) ?? matched.isAuto
        return RemoteModelEffortSwitcher(
            activeRouteID: matched.id,
            activeLabel: activeLabel,
            isLocalActive: isLocal,
            isAutoActive: isAuto,
            effortTier: effort,
            tokensPerSec: activeTps,
            options: options,
            palette: palette(isLocal: isLocal, isAuto: isAuto, effortTier: effort, throttled: throttled)
        )
    }

    static func synthesize(
        localModels: [RemoteLocalModel]?,
        speedometer: RemoteLocalSpeedometer?,
        catalogModels: [String]?,
        activeModel: String?,
        existing: RemoteModelEffortSwitcher?
    ) -> RemoteModelEffortSwitcher? {
        let localTps = clampTps(speedometer?.tokensPerSec ?? existing?.tokensPerSec ?? 0.0)
        let hasInputs = (localModels?.isEmpty == false) || speedometer != nil || (catalogModels?.isEmpty == false) || existing != nil
        guard hasInputs else { return nil }
        var opts = defaultOptions(localTps: localTps)
        var seen = Set(opts.map(\.id))
        if let catalogModels {
            for raw in catalogModels {
                guard opts.count < maxOptions,
                      let cleanID = RemoteQuickSequencer.sanitizeModelRouteID(raw),
                      seen.insert(cleanID).inserted else { continue }
                let label = scrubLabel(raw)
                guard !label.isEmpty else { continue }
                let low = cleanID.lowercased()
                let isLocal = low.hasPrefix("local") || low.contains("holo")
                opts.append(RemoteModelRouteOption(id: cleanID, label: label, isLocal: isLocal, isAuto: false, tokensPerSec: isLocal ? localTps : 0.0))
            }
        }
        let effort = existing?.effortTier ?? "balanced"
        let candidateID = existing?.activeRouteID
            ?? activeModel.flatMap(RemoteQuickSequencer.sanitizeModelRouteID)
            ?? "auto_smart"
        let matched = opts.first(where: { $0.id == candidateID }) ?? opts[0]
        let throttled = speedometer?.thermalState == "quiet_throttled"
        return RemoteModelEffortSwitcher(
            activeRouteID: matched.id,
            activeLabel: matched.label,
            isLocalActive: matched.isLocal,
            isAutoActive: matched.isAuto,
            effortTier: effort,
            tokensPerSec: matched.isLocal || matched.isAuto ? localTps : matched.tokensPerSec,
            options: opts,
            palette: palette(isLocal: matched.isLocal, isAuto: matched.isAuto, effortTier: effort, throttled: throttled)
        )
    }

    static func applyRoute(_ rawRouteID: String, to existing: RemoteModelEffortSwitcher?) -> RemoteModelEffortSwitcher {
        let cleanID = RemoteQuickSequencer.sanitizeModelRouteID(rawRouteID) ?? "auto_smart"
        let opts = existing?.options.isEmpty == false ? (existing?.options ?? defaultOptions()) : defaultOptions()
        let effort = existing?.effortTier ?? "balanced"
        let matched = opts.first(where: { $0.id == cleanID })
        let label = matched?.label ?? scrubLabel(cleanID)
        let isAuto = matched?.isAuto ?? (cleanID == "auto_smart")
        let isLocal = matched?.isLocal ?? (cleanID.hasPrefix("local_") || isAuto)
        let tps = matched?.tokensPerSec ?? (isLocal || isAuto ? (existing?.tokensPerSec ?? 0.0) : 0.0)
        return RemoteModelEffortSwitcher(
            activeRouteID: cleanID,
            activeLabel: label.isEmpty ? "Auto Smart" : label,
            isLocalActive: isLocal,
            isAutoActive: isAuto,
            effortTier: effort,
            tokensPerSec: clampTps(tps),
            options: opts,
            palette: palette(isLocal: isLocal, isAuto: isAuto, effortTier: effort)
        )
    }

    static func applyEffort(_ rawTier: String, to existing: RemoteModelEffortSwitcher?) -> RemoteModelEffortSwitcher {
        let tier = RemoteQuickSequencer.sanitizeEffortTier(rawTier) ?? "balanced"
        let base = existing ?? RemoteModelEffortSwitcher(
            activeRouteID: "auto_smart",
            activeLabel: "Auto Smart",
            isLocalActive: true,
            isAutoActive: true,
            effortTier: tier,
            tokensPerSec: 0.0,
            options: defaultOptions(),
            palette: palette(isLocal: true, isAuto: true, effortTier: tier)
        )
        return RemoteModelEffortSwitcher(
            activeRouteID: base.activeRouteID,
            activeLabel: base.activeLabel,
            isLocalActive: base.isLocalActive,
            isAutoActive: base.isAutoActive,
            effortTier: tier,
            tokensPerSec: base.tokensPerSec,
            options: base.options,
            palette: palette(isLocal: base.isLocalActive, isAuto: base.isAutoActive, effortTier: tier)
        )
    }
}

// MARK: - UF-35 Live Stream Health & Quality Control Strip

/// Live Stream Health & Quality Control Strip (`UF-35`) matching Desktop `AF-24`/`AF-36`/`AF-41`
/// (`video_cadence`/`latency_governor`/`live_compactor`): plain 5th-grade stream telemetry
/// (delta `%` saved, round-trip `ms`, `KV` epoch, session health) + 1-tap `Auto`/`Saver`/`Crisp`
/// and `Pause Screen`. Strict Pip trans palette (`pilotSky`/`pilotViolet`/`pilotRose`), zero alerts.
struct RemoteStreamHealthStrip: Codable, Equatable, Sendable {
    let qualityTier: String
    let streamPaused: Bool
    let deltaSavedPct: Int
    let rttMs: Int
    let kvEpoch: UInt64
    let sessionHealth: String
    let healthLine: String
    let palette: String

    var qualityDisplay: String {
        switch qualityTier {
        case "saver": return "Saver"
        case "crisp": return "Crisp"
        default: return "Auto"
        }
    }

    var compactBadge: String {
        if streamPaused {
            return "Screen Paused | KV e\(kvEpoch)"
        }
        if deltaSavedPct > 0 && rttMs > 0 {
            return "\(qualityDisplay) | \(deltaSavedPct)% saved | \(rttMs) ms"
        }
        if rttMs > 0 {
            return "\(qualityDisplay) | \(rttMs) ms"
        }
        return "\(qualityDisplay) | KV e\(kvEpoch)"
    }

    enum CodingKeys: String, CodingKey {
        case palette
        case qualityTier = "quality_tier"
        case streamPaused = "stream_paused"
        case deltaSavedPct = "delta_saved_pct"
        case rttMs = "rtt_ms"
        case kvEpoch = "kv_epoch"
        case sessionHealth = "session_health"
        case healthLine = "health_line"
    }
}

/// Fail-closed parser & optimistic updater for `UF-35` Live Stream Health & Quality Control Strip.
enum StreamHealthStripArbiter {
    static let maxHealthLineChars = 96

    static func clampInt(_ raw: Double, min lo: Int, max hi: Int) -> Int {
        guard raw.isFinite else { return lo }
        let clamped = Swift.min(Swift.max(raw, Double(lo)), Double(hi))
        return Int(clamped.rounded())
    }

    static func palette(paused: Bool, qualityTier: String, rttMs: Int, health: String) -> String {
        if rttMs >= 600 || health == "slow" || health == "degraded" { return "pilotRose" }
        if paused || qualityTier == "saver" || health == "busy" { return "pilotViolet" }
        return "pilotSky"
    }

    static func plainLine(paused: Bool, deltaPct: Int, rttMs: Int, kvEpoch: UInt64, health: String) -> String {
        if paused {
            return "Screen sharing is paused. Tap Resume Screen anytime (KV e\(kvEpoch))."
        }
        let feel = rttMs >= 600 || health == "slow"
            ? "Connection is slow"
            : (rttMs >= 200 || health == "busy" ? "Connection is busy" : "Screen is smooth")
        if deltaPct > 0 && rttMs > 0 {
            return "\(feel). Saving \(deltaPct)% screen data, \(rttMs) ms ping (KV e\(kvEpoch))."
        }
        if rttMs > 0 {
            return "\(feel). \(rttMs) ms ping (KV e\(kvEpoch))."
        }
        return "\(feel). Live stream ready (KV e\(kvEpoch))."
    }

    static func parse(_ dict: [String: Any]) -> RemoteStreamHealthStrip? {
        let src = (dict["stream_health"] as? [String: Any])
            ?? (dict["video_cadence"] as? [String: Any])
            ?? (dict["latency_governor"] as? [String: Any])
            ?? (dict["live_compactor"] as? [String: Any])
            ?? dict
        let hasSignal = src["quality_tier"] != nil
            || src["stream_paused"] != nil
            || src["delta_saved_pct"] != nil
            || src["rtt_ms"] != nil
            || src["session_health"] != nil
        guard hasSignal else { return nil }

        let quality = RemoteQuickSequencer.sanitizeStreamQuality(src["quality_tier"] as? String ?? "auto") ?? "auto"
        let paused = src["stream_paused"] as? Bool ?? false
        let rawDelta = (src["delta_saved_pct"] as? NSNumber)?.doubleValue
            ?? (src["token_savings_pct"] as? NSNumber)?.doubleValue
            ?? 0.0
        let deltaPct = clampInt(rawDelta, min: 0, max: 100)
        let rawRtt = (src["rtt_ms"] as? NSNumber)?.doubleValue
            ?? (src["round_trip_ms"] as? NSNumber)?.doubleValue
            ?? 0.0
        let rttMs = clampInt(rawRtt, min: 0, max: 60_000)
        let kvEpoch = max(1, (src["kv_epoch"] as? NSNumber)?.uint64Value ?? 1)
        let rawHealth = (src["session_health"] as? String ?? (paused ? "paused" : (rttMs >= 600 ? "slow" : (rttMs >= 200 ? "busy" : "smooth"))))
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let health: String
        switch rawHealth {
        case "paused", "smooth", "steady", "busy", "slow", "degraded":
            health = rawHealth
        default:
            health = paused ? "paused" : "smooth"
        }
        let customLine = (src["health_line"] as? String)
            .map { ModelEffortSwitcherBroker.scrubLabel($0, maxChars: maxHealthLineChars) }
            .flatMap { $0.isEmpty ? nil : $0 }
        let line = customLine ?? plainLine(paused: paused, deltaPct: deltaPct, rttMs: rttMs, kvEpoch: kvEpoch, health: health)
        return RemoteStreamHealthStrip(
            qualityTier: quality,
            streamPaused: paused,
            deltaSavedPct: deltaPct,
            rttMs: rttMs,
            kvEpoch: kvEpoch,
            sessionHealth: health,
            healthLine: line,
            palette: palette(paused: paused, qualityTier: quality, rttMs: rttMs, health: health)
        )
    }

    static func applyQuality(_ rawTier: String, to existing: RemoteStreamHealthStrip?, kvEpochFallback: UInt64 = 1) -> RemoteStreamHealthStrip {
        let tier = RemoteQuickSequencer.sanitizeStreamQuality(rawTier) ?? "auto"
        let paused = existing?.streamPaused ?? false
        let deltaPct = existing?.deltaSavedPct ?? (tier == "saver" ? 75 : (tier == "crisp" ? 45 : 65))
        let rttMs = existing?.rttMs ?? 0
        let kvEpoch = max(1, existing?.kvEpoch ?? kvEpochFallback)
        let health = paused ? "paused" : (existing?.sessionHealth ?? "smooth")
        return RemoteStreamHealthStrip(
            qualityTier: tier,
            streamPaused: paused,
            deltaSavedPct: deltaPct,
            rttMs: rttMs,
            kvEpoch: kvEpoch,
            sessionHealth: health,
            healthLine: plainLine(paused: paused, deltaPct: deltaPct, rttMs: rttMs, kvEpoch: kvEpoch, health: health),
            palette: palette(paused: paused, qualityTier: tier, rttMs: rttMs, health: health)
        )
    }

    static func applyPaused(_ paused: Bool, to existing: RemoteStreamHealthStrip?, kvEpochFallback: UInt64 = 1) -> RemoteStreamHealthStrip {
        let tier = existing?.qualityTier ?? "auto"
        let deltaPct = existing?.deltaSavedPct ?? 0
        let rttMs = existing?.rttMs ?? 0
        let kvEpoch = max(1, existing?.kvEpoch ?? kvEpochFallback)
        let health = paused ? "paused" : "smooth"
        return RemoteStreamHealthStrip(
            qualityTier: tier,
            streamPaused: paused,
            deltaSavedPct: deltaPct,
            rttMs: rttMs,
            kvEpoch: kvEpoch,
            sessionHealth: health,
            healthLine: plainLine(paused: paused, deltaPct: deltaPct, rttMs: rttMs, kvEpoch: kvEpoch, health: health),
            palette: palette(paused: paused, qualityTier: tier, rttMs: rttMs, health: health)
        )
    }
}

// MARK: - UF-36 Plain-English Live Action Timeline & Safe Step-Recovery Drawer

/// One plain 5th-grade step inside the Live Action Timeline (`UF-36`):
/// `done` (`pilotSky`), `active`/`waiting`/`skipped` (`pilotViolet`), or `blocked` (`pilotRose`).
/// Committing steps refuse blind auto-retry fail-closed (`commit_retry_blocked`).
struct RemoteActionTimelineStep: Codable, Equatable, Sendable, Identifiable {
    let stepID: String
    let title: String
    let status: String
    let causeLine: String
    let isCommitting: Bool
    let palette: String

    var id: String { stepID }
    var canSafeRetry: Bool { status == "blocked" && !isCommitting }
    var canSkip: Bool { status == "blocked" }

    enum CodingKeys: String, CodingKey {
        case title, status, palette
        case stepID = "step_id"
        case causeLine = "cause_line"
        case isCommitting = "is_committing"
    }
}

/// Live Action Timeline & Safe Step-Recovery Drawer (`UF-36`) mirrored across Mac, iPhone Duo,
/// Dynamic Island (`PilotPill`), and Apple Watch, capped at the latest `6` steps in strict Pip trans palette.
struct RemoteActionTimelineDrawer: Codable, Equatable, Sendable {
    let goalID: String
    let steps: [RemoteActionTimelineStep]
    let blockedStepID: String?
    let blockedIsCommitting: Bool
    let palette: String

    var doneCount: Int { steps.filter { $0.status == "done" }.count }

    var compactBadge: String {
        if blockedStepID != nil {
            return blockedIsCommitting ? "Confirm step" : "Step blocked"
        }
        if let active = steps.first(where: { $0.status == "active" || $0.status == "waiting" }) {
            let short = active.title.count > 18 ? String(active.title.prefix(18)) : active.title
            return short
        }
        return "Done \(doneCount)/\(steps.count)"
    }

    enum CodingKeys: String, CodingKey {
        case steps, palette
        case goalID = "goal_id"
        case blockedStepID = "blocked_step_id"
        case blockedIsCommitting = "blocked_is_committing"
    }
}

/// Fail-closed parser & recovery gate for `UF-36` Live Action Timeline & Safe Step-Recovery Drawer.
enum ActionTimelineArbiter {
    static let maxSteps = 6
    static let maxTitleChars = 64
    static let maxCauseChars = 80

    private static let committingVerbs: [String] = [
        "send", "buy", "pay", "purchase", "delete", "erase",
        "remove", "sign out", "submit", "transfer", "publish", "checkout",
    ]

    static func looksCommitting(_ text: String) -> Bool {
        let low = text.lowercased()
        let words = low.split { ch in !(ch.isASCII && (ch.isLetter || ch.isNumber)) }.map(String.init)
        if low.contains("sign out") { return true }
        return words.contains { committingVerbs.contains($0) }
    }

    static func paletteForStatus(_ status: String) -> String {
        switch status {
        case "done": return "pilotSky"
        case "blocked": return "pilotRose"
        default: return "pilotViolet"
        }
    }

    static func parse(_ dict: [String: Any]) -> RemoteActionTimelineDrawer? {
        let src = (dict["action_timeline"] as? [String: Any])
            ?? (dict["step_timeline"] as? [String: Any])
            ?? (dict["step_recovery"] as? [String: Any])
            ?? dict
        guard let rawSteps = src["steps"] as? [[String: Any]], !rawSteps.isEmpty else {
            return nil
        }
        let rawGoal = (src["goal_id"] as? String) ?? "goal-live"
        let cleanGoal = GoalRecipeGuard.sanitizeID(rawGoal)
        let goalID = cleanGoal.isEmpty ? "goal-live" : cleanGoal

        var parsed: [RemoteActionTimelineStep] = []
        for (idx, item) in rawSteps.suffix(maxSteps).enumerated() {
            let rawID = (item["step_id"] as? String) ?? (item["id"] as? String) ?? "step-\(idx + 1)"
            let cleanID = GoalRecipeGuard.sanitizeID(rawID)
            let stepID = cleanID.isEmpty ? "step-\(idx + 1)" : cleanID
            let rawTitle = (item["title"] as? String) ?? (item["label"] as? String) ?? ""
            let title = ModelEffortSwitcherBroker.scrubLabel(rawTitle, maxChars: maxTitleChars)
            guard !title.isEmpty else { continue }
            let rawStatus = (item["status"] as? String ?? "waiting").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let status: String
            switch rawStatus {
            case "done", "completed": status = "done"
            case "active", "running": status = "active"
            case "blocked", "failed": status = "blocked"
            case "skipped": status = "skipped"
            default: status = "waiting"
            }
            let rawCause = (item["cause_line"] as? String) ?? (item["cause"] as? String) ?? (item["reason"] as? String) ?? ""
            let cause = ModelEffortSwitcherBroker.scrubLabel(rawCause, maxChars: maxCauseChars)
            let explicitCommit = item["is_committing"] as? Bool ?? false
            let committing = explicitCommit || looksCommitting(title) || looksCommitting(cause)
            parsed.append(RemoteActionTimelineStep(
                stepID: stepID,
                title: title,
                status: status,
                causeLine: cause,
                isCommitting: committing,
                palette: paletteForStatus(status)
            ))
        }
        guard !parsed.isEmpty else { return nil }
        return buildDrawer(goalID: goalID, steps: parsed)
    }

    static func buildDrawer(goalID: String, steps: [RemoteActionTimelineStep]) -> RemoteActionTimelineDrawer {
        let capped = Array(steps.suffix(maxSteps))
        let blocked = capped.last(where: { $0.status == "blocked" })
        let hasActive = capped.contains(where: { $0.status == "active" || $0.status == "waiting" })
        let pal = blocked != nil ? "pilotRose" : (hasActive ? "pilotViolet" : "pilotSky")
        return RemoteActionTimelineDrawer(
            goalID: goalID,
            steps: capped,
            blockedStepID: blocked?.stepID,
            blockedIsCommitting: blocked?.isCommitting ?? false,
            palette: pal
        )
    }

    static func canRetry(stepID rawID: String, in drawer: RemoteActionTimelineDrawer?) -> (allowed: Bool, status: String) {
        guard let drawer else { return (false, "no_active_timeline") }
        let cleanID = GoalRecipeGuard.sanitizeID(rawID)
        let target: RemoteActionTimelineStep?
        if cleanID == "latest", let bid = drawer.blockedStepID {
            target = drawer.steps.first(where: { $0.stepID == bid })
        } else {
            target = drawer.steps.first(where: { $0.stepID == cleanID })
        }
        guard let step = target, step.status == "blocked" else {
            return (false, "step_not_blocked")
        }
        if step.isCommitting {
            return (false, "commit_retry_blocked")
        }
        return (true, "step_retry_queued")
    }

    static func canSkip(stepID rawID: String, in drawer: RemoteActionTimelineDrawer?) -> (allowed: Bool, status: String) {
        guard let drawer else { return (false, "no_active_timeline") }
        let cleanID = GoalRecipeGuard.sanitizeID(rawID)
        let target: RemoteActionTimelineStep?
        if cleanID == "latest", let bid = drawer.blockedStepID {
            target = drawer.steps.first(where: { $0.stepID == bid })
        } else {
            target = drawer.steps.first(where: { $0.stepID == cleanID })
        }
        guard let step = target, step.status == "blocked" else {
            return (false, "step_not_blocked")
        }
        return (true, "step_skip_queued")
    }

    static func applyRetry(stepID rawID: String, to drawer: RemoteActionTimelineDrawer) -> RemoteActionTimelineDrawer {
        let resolvedID = rawID == "latest" ? (drawer.blockedStepID ?? rawID) : rawID
        let updated = drawer.steps.map { step -> RemoteActionTimelineStep in
            guard step.stepID == resolvedID, step.canSafeRetry else { return step }
            return RemoteActionTimelineStep(
                stepID: step.stepID,
                title: step.title,
                status: "active",
                causeLine: "",
                isCommitting: step.isCommitting,
                palette: "pilotViolet"
            )
        }
        return buildDrawer(goalID: drawer.goalID, steps: updated)
    }

    static func applySkip(stepID rawID: String, to drawer: RemoteActionTimelineDrawer) -> RemoteActionTimelineDrawer {
        let resolvedID = rawID == "latest" ? (drawer.blockedStepID ?? rawID) : rawID
        let updated = drawer.steps.map { step -> RemoteActionTimelineStep in
            guard step.stepID == resolvedID, step.canSkip else { return step }
            return RemoteActionTimelineStep(
                stepID: step.stepID,
                title: step.title,
                status: "skipped",
                causeLine: "Skipped by you.",
                isCommitting: step.isCommitting,
                palette: "pilotViolet"
            )
        }
        return buildDrawer(goalID: drawer.goalID, steps: updated)
    }
}

// MARK: - UF-37 Plain-English Commit-Gate Preview Card

/// Plain-English Commit-Gate Preview Card (`UF-37`) shown whenever Pilot pauses before
/// an irreversible committing step (`send`, `delete`, `buy`, `publish`).
/// Always requires explicit hold-to-confirm (`approve_commit_gate` with verified `gate_id`
/// and measured `hold_ms >= required_hold_ms`) or 1-tap `Cancel` (`deny_commit_gate`),
/// and auto-expires fail-closed to `denied` on timeout.
struct RemoteCommitGatePreview: Codable, Equatable, Sendable, Identifiable {
    let gateID: String
    let kind: String
    let whoWhere: String
    let whatSummary: String
    let cannotUndo: Bool
    let status: String
    let expiresAtMs: UInt64
    let requiredHoldMs: Int
    let palette: String

    var id: String { gateID }

    var actionWord: String {
        switch kind {
        case "delete": return "Delete"
        case "buy": return "Buy"
        case "publish": return "Publish"
        default: return "Send"
        }
    }

    func isPending(nowMs: UInt64) -> Bool {
        status == "pending" && expiresAtMs > 0 && nowMs < expiresAtMs
    }

    func remainingSeconds(nowMs: UInt64) -> Int {
        guard isPending(nowMs: nowMs) else { return 0 }
        let remMs = expiresAtMs - nowMs
        return max(1, Int((remMs + 999) / 1000))
    }

    var compactBadge: String {
        switch status {
        case "pending": return "Can't undo: \(actionWord)"
        case "approved": return "Confirmed \(actionWord)"
        default: return "Canceled \(actionWord)"
        }
    }

    enum CodingKeys: String, CodingKey {
        case kind, status, palette
        case gateID = "gate_id"
        case whoWhere = "who_where"
        case whatSummary = "what_summary"
        case cannotUndo = "cannot_undo"
        case expiresAtMs = "expires_at_ms"
        case requiredHoldMs = "required_hold_ms"
    }
}

/// Fail-closed parser, expiry resolver, and approval gate for `UF-37` Commit-Gate Preview Cards.
enum CommitGatePreviewArbiter {
    static let maxWhoChars = 64
    static let maxWhatChars = 96
    static let minHoldMs = 800
    static let defaultHoldMs = 1200
    static let maxHoldMs = 3000

    static func normalizeKind(_ raw: String) -> String {
        let low = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch low {
        case "delete", "erase", "remove", "trash", "wipe":
            return "delete"
        case "buy", "pay", "purchase", "checkout", "subscribe", "transfer":
            return "buy"
        case "publish", "post", "release", "deploy", "submit":
            return "publish"
        default:
            return "send"
        }
    }

    static func parseApprovalPayload(_ raw: String) -> (gateID: String, holdMs: Int)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = trimmed.split(separator: "@", maxSplits: 1)
        guard parts.count == 2 else { return nil }
        let gid = String(parts[0])
        guard !gid.isEmpty, GoalRecipeGuard.sanitizeID(gid) == gid else { return nil }
        guard let holdMs = Int(parts[1]), holdMs > 0, holdMs <= 30_000 else { return nil }
        return (gid, holdMs)
    }

    static func parse(_ dict: [String: Any], nowMs: UInt64 = RemoteQuickSequencer.currentEpochMs()) -> RemoteCommitGatePreview? {
        let src = (dict["commit_gate"] as? [String: Any])
            ?? (dict["commit_gate_preview"] as? [String: Any])
            ?? dict
        guard let rawGateID = (src["gate_id"] as? String) ?? (src["id"] as? String) else {
            return nil
        }
        let cleanID = GoalRecipeGuard.sanitizeID(rawGateID)
        guard !cleanID.isEmpty else { return nil }

        let rawKind = (src["kind"] as? String) ?? (src["action"] as? String) ?? (src["verb"] as? String) ?? "send"
        let kind = normalizeKind(rawKind)

        let rawWho = (src["who_where"] as? String)
            ?? (src["destination"] as? String)
            ?? (src["app"] as? String)
            ?? "Current app"
        let scrubbedWho = ModelEffortSwitcherBroker.scrubLabel(rawWho, maxChars: maxWhoChars)
        let whoWhere = scrubbedWho.isEmpty ? "Current app" : scrubbedWho

        let rawWhat = (src["what_summary"] as? String)
            ?? (src["what"] as? String)
            ?? (src["summary"] as? String)
            ?? ""
        let scrubbedWhat = ModelEffortSwitcherBroker.scrubLabel(rawWhat, maxChars: maxWhatChars)
        guard !scrubbedWhat.isEmpty else { return nil }

        let rawHold = (src["required_hold_ms"] as? NSNumber)?.intValue ?? defaultHoldMs
        let requiredHoldMs = min(max(rawHold, minHoldMs), maxHoldMs)

        let rawExpires = (src["expires_at_ms"] as? NSNumber)?.uint64Value ?? 0
        let ttlSec = (src["ttl_seconds"] as? NSNumber)?.intValue ?? 20
        let boundedTTL = UInt64(min(max(ttlSec, 1), 120))
        let expiresAtMs: UInt64
        if rawExpires > 0 {
            expiresAtMs = rawExpires
        } else {
            expiresAtMs = nowMs &+ (boundedTTL * 1000)
        }

        let rawStatus = (src["status"] as? String ?? "pending").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let initialStatus: String
        switch rawStatus {
        case "approved", "confirmed":
            initialStatus = "approved"
        case "denied", "canceled", "cancelled", "expired":
            initialStatus = "denied"
        default:
            initialStatus = "pending"
        }

        let finalStatus = (initialStatus == "pending" && (expiresAtMs == 0 || nowMs >= expiresAtMs))
            ? "denied"
            : initialStatus
        let palette = finalStatus == "pending"
            ? "pilotRose"
            : (finalStatus == "approved" ? "pilotSky" : "pilotViolet")

        return RemoteCommitGatePreview(
            gateID: cleanID,
            kind: kind,
            whoWhere: whoWhere,
            whatSummary: scrubbedWhat,
            cannotUndo: true,
            status: finalStatus,
            expiresAtMs: expiresAtMs,
            requiredHoldMs: requiredHoldMs,
            palette: palette
        )
    }

    static func resolveExpiry(_ gate: RemoteCommitGatePreview, nowMs: UInt64) -> RemoteCommitGatePreview {
        guard gate.status == "pending" else { return gate }
        if gate.expiresAtMs == 0 || nowMs >= gate.expiresAtMs {
            return applyDenied(gate)
        }
        return gate
    }

    static func canApprove(
        gateID rawID: String,
        holdMs: Int,
        in gate: RemoteCommitGatePreview?,
        nowMs: UInt64
    ) -> (allowed: Bool, status: String) {
        guard let gate else { return (false, "no_pending_commit_gate") }
        guard gate.status == "pending" else { return (false, "commit_gate_not_pending") }
        guard gate.expiresAtMs > 0 && nowMs < gate.expiresAtMs else {
            return (false, "commit_gate_expired_denied")
        }
        let cleanID = GoalRecipeGuard.sanitizeID(rawID)
        guard !cleanID.isEmpty, cleanID == gate.gateID else {
            return (false, "commit_gate_id_mismatch")
        }
        guard holdMs >= gate.requiredHoldMs else {
            return (false, "commit_hold_too_short")
        }
        return (true, "commit_gate_approved")
    }

    static func canDeny(gateID rawID: String, in gate: RemoteCommitGatePreview?) -> (allowed: Bool, status: String) {
        guard let gate, gate.status == "pending" else {
            return (false, "no_pending_commit_gate")
        }
        let cleanID = GoalRecipeGuard.sanitizeID(rawID)
        guard cleanID.isEmpty || cleanID == "active" || cleanID == gate.gateID else {
            return (false, "commit_gate_id_mismatch")
        }
        return (true, "commit_gate_denied")
    }

    static func applyApproved(_ gate: RemoteCommitGatePreview) -> RemoteCommitGatePreview {
        RemoteCommitGatePreview(
            gateID: gate.gateID,
            kind: gate.kind,
            whoWhere: gate.whoWhere,
            whatSummary: gate.whatSummary,
            cannotUndo: gate.cannotUndo,
            status: "approved",
            expiresAtMs: gate.expiresAtMs,
            requiredHoldMs: gate.requiredHoldMs,
            palette: "pilotSky"
        )
    }

    static func applyDenied(_ gate: RemoteCommitGatePreview) -> RemoteCommitGatePreview {
        RemoteCommitGatePreview(
            gateID: gate.gateID,
            kind: gate.kind,
            whoWhere: gate.whoWhere,
            whatSummary: gate.whatSummary,
            cannotUndo: gate.cannotUndo,
            status: "denied",
            expiresAtMs: gate.expiresAtMs,
            requiredHoldMs: gate.requiredHoldMs,
            palette: "pilotViolet"
        )
    }
}

// MARK: - UF-38 Local-vs-Cloud Speed & Savings Comparison Pill

/// Plain 5th-grade Local-vs-Cloud Speed & Savings Comparison Pill (`UF-38`) comparing
/// `Local Holo4` (`ms`, `0 cloud tok`, `$0` in `pilotSky`) vs `Cloud` (`ms`, tokens in `pilotViolet`),
/// zero-token replay count, and 1-tap `Local First` toggle (`set_local_first_mode`).
struct RemoteLocalVsCloudPill: Codable, Equatable, Sendable {
    let localLabel: String
    let localMs: Int
    let localCloudTokens: UInt64
    let cloudLabel: String
    let cloudMs: Int
    let cloudTokens: UInt64
    let zeroTokenReplays: Int
    let localFirstEnabled: Bool
    let summaryLine: String
    let palette: String

    var localBarFraction: Double {
        let peak = Double(max(localMs, cloudMs, 1))
        guard localMs > 0 else { return 0.12 }
        return min(1.0, max(0.12, Double(localMs) / peak))
    }

    var cloudBarFraction: Double {
        let peak = Double(max(localMs, cloudMs, 1))
        guard cloudMs > 0 else { return 0.12 }
        return min(1.0, max(0.12, Double(cloudMs) / peak))
    }

    var speedBadge: String {
        if localMs > 0 && cloudMs > localMs {
            let ratio = Double(cloudMs) / Double(localMs)
            return String(format: "%.1fx faster | $0", ratio)
        }
        return "0 cloud tok | $0"
    }

    var compactBadge: String {
        if localFirstEnabled {
            return localMs > 0 ? "Local First | \(localMs)ms $0" : "Local First | $0"
        }
        if localMs > 0 && cloudMs > 0 {
            return "\(localMs)ms vs \(cloudMs)ms"
        }
        return "Cloud + Local"
    }

    enum CodingKeys: String, CodingKey {
        case palette
        case localLabel = "local_label"
        case localMs = "local_ms"
        case localCloudTokens = "local_cloud_tokens"
        case cloudLabel = "cloud_label"
        case cloudMs = "cloud_ms"
        case cloudTokens = "cloud_tokens"
        case zeroTokenReplays = "zero_token_replays"
        case localFirstEnabled = "local_first_enabled"
        case summaryLine = "summary_line"
    }
}

/// Fail-closed parser & optimistic updater for `UF-38` Local-vs-Cloud Speed & Savings Comparison Pill.
enum LocalVsCloudPillArbiter {
    static let maxLabelChars = 32
    static let maxSummaryChars = 96

    static func clampInt(_ raw: Double, min lo: Int, max hi: Int) -> Int {
        guard raw.isFinite else { return lo }
        let clamped = Swift.min(Swift.max(raw, Double(lo)), Double(hi))
        return Int(clamped.rounded())
    }

    static func clampUInt64(_ raw: Double, max hi: UInt64) -> UInt64 {
        guard raw.isFinite, raw > 0 else { return 0 }
        let bounded = Swift.min(raw.rounded(), Double(hi))
        return UInt64(bounded)
    }

    static func plainSummary(
        localLabel: String,
        localMs: Int,
        cloudMs: Int,
        replays: Int,
        localFirst: Bool
    ) -> String {
        if localFirst {
            if localMs > 0 && cloudMs > localMs {
                let ratio = String(format: "%.1fx", Double(cloudMs) / Double(localMs))
                return "\(localLabel) runs \(ratio) faster at $0 (\(replays) free replays)."
            }
            return "Local First on: \(localLabel) runs free at $0 (\(replays) free replays)."
        }
        return "Cloud helper active. Tap Local First to keep routine steps at $0."
    }

    static func parse(_ dict: [String: Any]) -> RemoteLocalVsCloudPill? {
        let src = (dict["local_vs_cloud"] as? [String: Any])
            ?? (dict["speed_savings"] as? [String: Any])
            ?? (dict["local_cloud_comparison"] as? [String: Any])
            ?? dict
        let hasSignal = src["local_ms"] != nil
            || src["cloud_ms"] != nil
            || src["cloud_tokens"] != nil
            || src["zero_token_replays"] != nil
            || src["local_first_enabled"] != nil
        guard hasSignal else { return nil }

        let rawLocalLabel = (src["local_label"] as? String) ?? "Local Holo4"
        let scrubbedLocal = ModelEffortSwitcherBroker.scrubLabel(rawLocalLabel, maxChars: maxLabelChars)
        let localLabel = scrubbedLocal.isEmpty ? "Local Holo4" : scrubbedLocal

        let rawCloudLabel = (src["cloud_label"] as? String) ?? "Cloud"
        let scrubbedCloud = ModelEffortSwitcherBroker.scrubLabel(rawCloudLabel, maxChars: maxLabelChars)
        let cloudLabel = scrubbedCloud.isEmpty ? "Cloud" : scrubbedCloud

        let localMs = clampInt((src["local_ms"] as? NSNumber)?.doubleValue ?? 0, min: 0, max: 60_000)
        let cloudMs = clampInt((src["cloud_ms"] as? NSNumber)?.doubleValue ?? 0, min: 0, max: 60_000)
        let cloudTok = clampUInt64((src["cloud_tokens"] as? NSNumber)?.doubleValue ?? 0, max: 100_000_000)
        let replays = clampInt((src["zero_token_replays"] as? NSNumber)?.doubleValue ?? 0, min: 0, max: 100_000)
        let localFirst = (src["local_first_enabled"] as? Bool) ?? true

        let customSummary = (src["summary_line"] as? String)
            .map { ModelEffortSwitcherBroker.scrubLabel($0, maxChars: maxSummaryChars) }
            .flatMap { $0.isEmpty ? nil : $0 }
        let summary = customSummary ?? plainSummary(
            localLabel: localLabel,
            localMs: localMs,
            cloudMs: cloudMs,
            replays: replays,
            localFirst: localFirst
        )
        let palette = localFirst ? "pilotSky" : "pilotViolet"
        return RemoteLocalVsCloudPill(
            localLabel: localLabel,
            localMs: localMs,
            localCloudTokens: 0,
            cloudLabel: cloudLabel,
            cloudMs: cloudMs,
            cloudTokens: cloudTok,
            zeroTokenReplays: replays,
            localFirstEnabled: localFirst,
            summaryLine: summary,
            palette: palette
        )
    }

    static func applyLocalFirst(_ enabled: Bool, to existing: RemoteLocalVsCloudPill?) -> RemoteLocalVsCloudPill {
        let localLabel = existing?.localLabel ?? "Local Holo4"
        let localMs = existing?.localMs ?? 0
        let cloudLabel = existing?.cloudLabel ?? "Cloud"
        let cloudMs = existing?.cloudMs ?? 0
        let cloudTok = existing?.cloudTokens ?? 0
        let replays = existing?.zeroTokenReplays ?? 0
        return RemoteLocalVsCloudPill(
            localLabel: localLabel,
            localMs: localMs,
            localCloudTokens: 0,
            cloudLabel: cloudLabel,
            cloudMs: cloudMs,
            cloudTokens: cloudTok,
            zeroTokenReplays: replays,
            localFirstEnabled: enabled,
            summaryLine: plainSummary(
                localLabel: localLabel,
                localMs: localMs,
                cloudMs: cloudMs,
                replays: replays,
                localFirst: enabled
            ),
            palette: enabled ? "pilotSky" : "pilotViolet"
        )
    }
}
