import Foundation

/// Hands free start. "Hey Pilot", "OK Pilot" and "Hi Pilot" wake it, alone or
/// with the request in the same breath. While it waits, what the recognizer
/// hears goes nowhere: it is not shown, sent or kept.
struct WakeWord {
    enum Phase: Equatable {
        case waiting
        /// Woken: words are requests until this time, and each word moves it on.
        case attending(until: TimeInterval)
    }
    enum Heard: Equatable {
        /// Not for Pilot.
        case nothing
        /// Woken, with nothing asked yet.
        case woke
        case words(String)
    }
    /// How long after the last word a follow up needs no wake phrase.
    static let follow: TimeInterval = 6
    /// How long after the phrase alone it waits for the request.
    static let patience: TimeInterval = 8
    private(set) var phase = Phase.waiting

    private static let greetings: Set<String> = ["hey", "hi", "ok", "okay", "hay"]
    /// What the recognizer writes for "Pilot".
    private static let names: Set<String> = ["pilot", "pilots", "pylot", "pilate"]
    private static let halts: Set<String> = [
        "stop", "stop now", "please stop", "wait stop", "stop everything", "cancel",
        "hold it", "hold on", "pause", "pilot stop",
    ]
    private static let dismissals: Set<String> = ["never mind", "nevermind", "go to sleep", "stop listening"]

    private static func tokens(_ text: String) -> [Substring] {
        text.split { !$0.isLetter && !$0.isNumber }
    }
    private static func plain(_ text: String) -> String {
        tokens(text).map { $0.lowercased() }.joined(separator: " ")
    }

    /// The request after the last wake phrase in `text`, or nil when there is none.
    /// Anywhere in the text counts, so talk before it in the same breath does not.
    static func request(after text: String) -> String? {
        let words = tokens(text)
        guard words.count >= 2 else { return nil }
        for i in stride(from: words.count - 2, through: 0, by: -1)
        where greetings.contains(words[i].lowercased()) && names.contains(words[i + 1].lowercased()) {
            let rest = text[words[i + 1].endIndex...]
            return String(rest.drop { !$0.isLetter && !$0.isNumber })
        }
        return nil
    }

    /// What Pilot should do with a transcript. `working` is a job in progress.
    mutating func hear(_ text: String, final: Bool, at now: TimeInterval, working: Bool) -> Heard {
        if lapsed(now) { phase = .waiting }
        var words = text
        if let rest = Self.request(after: text) {
            words = rest
        } else if phase == .waiting {
            // Stopping is always safe, so a job in progress needs no wake phrase to halt.
            guard working, final, Self.halts.contains(Self.plain(text)) else { return .nothing }
            return .words(text)
        }
        let plain = Self.plain(words)
        if plain.isEmpty {
            phase = .attending(until: now + Self.patience)
            return .woke
        }
        if final, Self.dismissals.contains(plain) {
            phase = .waiting
            return .nothing
        }
        phase = .attending(until: now + Self.follow)
        return .words(words)
    }

    /// Woken by hand: the key or the menu, with no words needed.
    mutating func attend(at now: TimeInterval) { phase = .attending(until: now + Self.patience) }
    mutating func sleep() { phase = .waiting }
    func lapsed(_ now: TimeInterval) -> Bool {
        if case .attending(let until) = phase { return now > until }
        return false
    }
}
