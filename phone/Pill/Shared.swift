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
    }

    enum Phase: String, Codable, Hashable { case ready, working, holding, stopped }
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

/// The control bundle posts and hears these by the same names.
extension Notification.Name {
    static let handsSays = Notification.Name("pilot.hands.says")
    static let handsStop = Notification.Name("pilot.hands.stop")
    static let handsResume = Notification.Name("pilot.hands.resume")
}
