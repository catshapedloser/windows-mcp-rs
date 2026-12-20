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
        } else if !["pause", "resume", "undo"].contains(cmd) {
            return .reject(reason: "unknown_command", ack: Self.ack(false, cmdSeq, "unknown_command"))
        }

        lastSeqByDevice[dev] = (seq: cmdSeq, seenMs: nowMs)
        let status: String
        switch cmd {
        case "pause": status = "paused"
        case "resume": status = "resumed"
        case "undo": status = "undo_queued"
        case "quick_steer", "steer": status = "steer_queued"
        case "confirm_countdown", "confirm": status = "countdown_confirmed"
        case "select_local_model": status = "local_model_selected"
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
