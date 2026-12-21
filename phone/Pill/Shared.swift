import ActivityKit
import AppIntents
import Foundation

/// What the pill on the phone shows while an agent has it. The app and the pill both use this.
struct HandsAttributes: ActivityAttributes {
    struct ContentState: Codable, Hashable {
        var phase: Phase
        /// Plain words for the step under way. Never what was typed.
        var line: String
        /// The end of a countdown, while one runs.
        var until: Date?
        /// Backward-compatible UF-09 Goal Timeline & Fleet Health mirror fields.
        var step: Int? = nil
        var total: Int? = nil
        var pauseReason: String? = nil
        var canUndo: Bool? = nil
        var fleetOk: Int? = nil
        var fleetWarn: Int? = nil
        /// Backward-compatible UF-17 / UF-20 / UF-24 remote mirror fields.
        var source: String? = nil
        var privacyRedactions: Int? = nil
        var holdID: UInt64? = nil
        var focusShieldMode: String? = nil
        /// Backward-compatible AF-30 / UF-16 voice partial-bind & Local AI speedometer badges.
        var voicePartialBadge: String? = nil
        var localSpeedBadge: String? = nil
        var gameShieldBadge: String? = nil
        var goalDigestBadge: String? = nil
        var changeDiffBadge: String? = nil
        var duplexRailBadge: String? = nil
        var growthBadge: String? = nil
        var privacyDrawerBadge: String? = nil
        var modelSwitcherBadge: String? = nil
        var streamHealthBadge: String? = nil
        var actionTimelineBadge: String? = nil
        var commitGateBadge: String? = nil
        var commitGateWho: String? = nil
        var commitGateWhat: String? = nil
        var commitGatePending: Bool? = nil
        var localVsCloudBadge: String? = nil
    }

    enum Phase: String, Codable, Hashable { case ready, working, holding, paused, stopped }
}

/// Stop and Resume on the pill. iOS runs these inside the app, where the control also runs,
/// so a notification is all it takes to reach it.
struct StopHands: LiveActivityIntent {
    static var title: LocalizedStringResource = "Stop the agent"
    static var isDiscoverable = false

    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .handsStop, object: nil)
        return .result()
    }
}

struct ResumeHands: LiveActivityIntent {
    static var title: LocalizedStringResource = "Let the agent go on"
    static var isDiscoverable = false

    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .handsResume, object: nil)
        return .result()
    }
}

/// Send now and Wait, while a countdown is on.
struct AnswerHold: LiveActivityIntent {
    static var title: LocalizedStringResource = "Answer the countdown"
    static var isDiscoverable = false

    @Parameter(title: "Go ahead") var go: Bool
    init() {}
    init(go: Bool) { self.go = go }

    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .handsAnswer, object: nil, userInfo: ["go": go])
        return .result()
    }
}

struct PauseHands: LiveActivityIntent {
    static var title: LocalizedStringResource = "Pause the agent"
    static var isDiscoverable = false

    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .handsPause, object: nil)
        return .result()
    }
}

struct UndoHands: LiveActivityIntent {
    static var title: LocalizedStringResource = "Undo last action"
    static var isDiscoverable = false

    func perform() async throws -> some IntentResult {
        NotificationCenter.default.post(name: .handsUndo, object: nil)
        return .result()
    }
}

/// The control bundle posts and hears these by the same names.
extension Notification.Name {
    static let handsSays = Notification.Name("pilot.hands.says")
    static let handsStop = Notification.Name("pilot.hands.stop")
    static let handsPause = Notification.Name("pilot.hands.pause")
    static let handsAnswer = Notification.Name("pilot.hands.answer")
    static let handsResume = Notification.Name("pilot.hands.resume")
    static let handsUndo = Notification.Name("pilot.hands.undo")
    static let handsHeard = Notification.Name("pilot.hands.heard")
    static let handsVoice = Notification.Name("pilot.hands.voice")
    static let remoteMirror = Notification.Name("pilot.remote.mirror")
}
