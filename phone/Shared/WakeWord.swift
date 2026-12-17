import Foundation

/// Hands free start. "Hey Pilot", "OK Pilot" and "Hi Pilot" wake it, alone or
/// with the request in the same breath. While it waits, what the recognizer
/// hears goes nowhere: it is not shown, sent or kept.
struct WakeWord {
    enum Phase: Equatable {
        case waiting
        /// Woken: words are requests until this time, and each word moves it on.
        case attending(until: TimeInterval)
        /// Woken by hand: stays open through long thinking, until she ends it.
        case held(until: TimeInterval)
    }
    enum Heard: Equatable {
        /// Not for Pilot.
        case nothing
        /// Woken, with nothing asked yet.
        case woke
        case words(String)
        /// "Pilot stop": the work stops and the mic goes off, as on the Mac.
        case kill
    }
    /// How long after a finished sentence a follow up needs no wake phrase.
    /// Long enough to keep talking to it: one "Hey Pilot" starts a conversation.
    static let follow: TimeInterval = 300
    /// How long it waits for the request after the phrase alone, or mid sentence.
    static let patience: TimeInterval = 30
    /// A mic opened by hand closes by itself only after this long with no words.
    static let hold: TimeInterval = 120
    private(set) var phase = Phase.waiting

    private static let greetings: Set<String> = ["hey", "hi", "ok", "okay", "hay"]
    /// What the recognizer writes for "Pilot".
    private static let names: Set<String> = ["pilot", "pilots", "pylot", "pilate"]
    private static let halts: Set<String> = [
        "stop", "stop now", "please stop", "wait stop", "stop everything", "cancel",
        "hold it", "hold on", "pause", "pilot stop",
    ]
    private static let dismissals: Set<String> = ["never mind", "nevermind", "go to sleep",
        "bye pilot", "goodbye pilot", "thanks pilot", "thank you pilot"]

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
        // The kill switch needs no waking and, said bare, no pause after it either.
        let whole = Self.plain(text)
        let spoken = final && (whole.hasSuffix(" pilot stop") || whole.hasSuffix("pilot stop listening")
            || (phase != .waiting && whole == "stop listening"))
        if whole == "pilot stop" || spoken {
            phase = .waiting
            return .kill
        }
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
            phase = open(now, Self.patience)
            return .woke
        }
        if final, Self.dismissals.contains(plain) {
            phase = .waiting
            return .nothing
        }
        let last = Self.tokens(words).last.map { $0.lowercased() } ?? ""
        phase = open(now, Self.unfinished.contains(last) ? Self.patience : Self.follow)
        return .words(words)
    }
    /// Words she pauses after to think, so the request is not over.
    private static let unfinished: Set<String> = ["and", "or", "but", "so", "then", "because", "to", "the", "a", "an", "of", "um", "uh", "with"]
    /// A mic opened by hand stays opened by hand.
    private func open(_ now: TimeInterval, _ wait: TimeInterval) -> Phase {
        if case .held = phase { return .held(until: now + Self.hold) }
        return .attending(until: now + wait)
    }

    /// The request in an early, rough guess. It never wakes Pilot, moves the
    /// clock or dismisses, so a misheard word changes nothing.
    func glance(_ text: String) -> String? {
        guard phase != .waiting else { return nil }
        let words = Self.request(after: text) ?? text
        return Self.plain(words).isEmpty ? nil : words
    }

    /// Woken by hand: the key or the menu, with no words needed.
    mutating func attend(at now: TimeInterval) { phase = .held(until: now + Self.hold) }
    mutating func sleep() { phase = .waiting }
    /// A job is still running, so she may steer it: the quiet is not the end.
    mutating func stay(at now: TimeInterval) {
        if case .attending = phase { phase = .attending(until: now + Self.follow) }
        if case .held = phase { phase = .held(until: now + Self.hold) }
    }
    /// When it goes back to waiting, if it is awake.
    var deadline: TimeInterval? {
        switch phase {
        case .waiting: return nil
        case .attending(let until), .held(let until): return until
        }
    }
    func lapsed(_ now: TimeInterval) -> Bool { deadline.map { now > $0 } ?? false }
}
