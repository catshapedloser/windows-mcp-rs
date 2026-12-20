import Foundation

/// Where Pilot is, as far as the owner can tell. The line under the orb comes
/// from this and from the microphone, and from nothing else.
///
/// Showing or hiding the controls is not a case here: a hidden Pilot that was
/// stopped has to come back stopped.
enum Presence: Equatable {
    case idle
    /// Words as she says them.
    case hearing(String)
    /// The request being carried out, and the step it is on.
    case working(String, step: String = "")
    /// The result, shown briefly.
    case said(String)
    case paused, stopped

    /// `standby`: the mic is on and only listening for "Hey Pilot".
    enum Mic { case off, starting, listening, finishing, standby }

    enum Event {
        case heard(String), started(String)
        /// The next thing the request in flight does.
        case doing(String)
        /// Speech ended without a request.
        case dropped
        /// News from any part of the app. It never covers a request in flight.
        case report(String)
        /// The request in flight is over.
        case settled(String)
        case expired
        case pause, stop, resume
    }

    var held: Bool { self == .paused || self == .stopped }

    /// How long a result stays up: long enough to read it.
    static func resultSeconds(_ text: String) -> Double { min(14, max(6, Double(text.count) / 12)) }

    func after(_ event: Event) -> Presence {
        switch event {
        case .pause: return .paused
        case .stop: return .stopped
        case .resume: return held ? .idle : self
        default: break
        }
        // Only Resume, another Pause or another Stop leaves a held Pilot.
        if held { return self }
        switch (event, self) {
        case let (.heard(words), _): return .hearing(words)
        case let (.started(words), _): return .working(words)
        case let (.doing(step), .working(words, _)): return .working(words, step: step)
        case (.dropped, .hearing): return .idle
        case (.report, .hearing), (.report, .working): return self
        // Only a request in flight can be settled. A late receipt never cuts
        // off what she is saying now, and never brings an old result back.
        case let (.report(text), _), let (.settled(text), .working):
            return text.isEmpty ? .idle : .said(text)
        case (.expired, .said): return .idle
        default: return self
        }
    }

    /// `slow` means the engine or the provider has kept her waiting. `away`
    /// names the screen the work is on when it is not the one she is using.
    func line(mic: Mic, slow: Bool, away: String? = nil, goalLine: String? = nil) -> String {
        switch self {
        case .paused:
            if let goalLine, goalLine.hasPrefix("Paused:") { return goalLine }
            return "Paused"
        case .stopped: return "Stopped"
        // Her own words are never shown back. Only what Pilot is doing and says.
        case .hearing: return "Listening"
        case let .working(_, step):
            if let away { return "Working on the \(away)" }
            if let goalLine, !goalLine.isEmpty { return goalLine }
            return step.isEmpty ? "Got it" : step
        case let .said(text): return Self.flat(text)
        case .idle:
            if slow { return "Connecting" }
            switch mic {
            case .off: return "Ready"
            case .starting: return "Starting mic"
            case .listening: return "Listening"
            case .finishing: return "Finishing"
            case .standby: return "Say “Hey Pilot”"
            }
        }
    }

    /// Plain words for one engine action, named as the tool or the motion.
    static func step(for action: String) -> String {
        switch action {
        case "Snapshot", "Screenshot", "Look", "DisplayInventory", "reading", "read", "screen": return "Looking at the screen"
        case "App", "open": return "Opening an app"
        case "Click", "MultiSelect", "click", "press": return "Clicking"
        case "Type", "MultiEdit", "typing", "write": return "Typing"
        case "Scroll": return "Scrolling"
        case "Shortcut": return "Pressing keys"
        case "Move", "drag": return "Moving the pointer"
        case "drawing", "annotation", "annotate": return "Drawing on your screen"
        case "annotate_clear": return "Clearing the marks"
        case "Batch": return "Working through the steps"
        case "Browser", "Scrape": return "Using the browser"
        case "PowerShell": return "Running a command"
        case "FileSystem": return "Working with files"
        case "Wait", "WaitFor": return "Waiting for it to finish"
        default: return "Working"
        }
    }

    private static func flat(_ text: String) -> String {
        text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }
}
