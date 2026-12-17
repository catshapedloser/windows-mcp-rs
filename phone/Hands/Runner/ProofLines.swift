import XCTest

/// The act lines that prove the ones before them, on the phone, with no model call.
extension Acts {
    /// Whether a line does something to the phone, as opposed to looking or waiting.
    static func does(_ line: String) -> Bool {
        !marks(line) && !["in", "wait", "hold", "expect", "gone", "unmark"].contains(String(line.prefix { $0 != " " }))
    }

    /// Lines that move what is on the screen, which is then waited out.
    static func carries(_ line: String) -> Bool {
        ["scroll", "swipe", "drag", "refresh"].contains(String(line.prefix { $0 != " " }))
    }

    static func proves(_ line: String) -> Bool {
        ["expect", "gone"].contains(String(line.prefix { $0 != " " }))
    }

    /// `expect words` waits for words that newly appear; `gone words` waits for words to leave.
    func prove(_ want: Watch.Want, _ rest: String) throws {
        // Quotes around the words are dropped, and ones inside are written as the outline writes them.
        let words = rest.trimmingCharacters(in: .whitespaces)
            .trimmingCharacters(in: CharacterSet(charactersIn: "\""))
            .replacingOccurrences(of: "\"", with: "'")
        guard !Shot.plain(words).isEmpty else {
            throw ActError(why: "\(want == .appear ? "expect" : "gone") needs the words to look for")
        }
        var watch = Watch(want, words, before: film.before(caller: caller))
        let started = Date()
        while true {
            if stopRequested() { throw ActError(why: "stopped") }
            let now = try? screen.read().shot
            if let verdict = watch.read(now, since: film.since, after: -started.timeIntervalSinceNow) {
                film.proved()
                let ms = Int(-actedAt.timeIntervalSinceNow * 1000)
                switch verdict {
                case .met: proofs.append("Expect: seen after \(ms) ms.")
                case .flashed: proofs.append("Expect: that text showed and is gone again.")
                case .left: proofs.append("Gone: left after \(ms) ms.")
                case .wasNotThere: proofs.append("Gone: that text was not on screen.")
                case .alreadyThere: throw ActError(why: "that text was already on screen before the action")
                case .notSeen: throw ActError(why: "those words did not newly appear in \(ms) ms")
                case .stillThere: throw ActError(why: "not gone after \(ms) ms")
                }
                return
            }
            wait(Self.poll)
        }
    }

    /// Counts down, and lets /stop keep everything after it from happening.
    func countDown(_ words: [String]) throws {
        guard let hold = Hold(words) else { throw ActError(why: "hold needs seconds, then what it is for") }
        NSLog("Hands holding %d s: %@", hold.seconds, hold.what)
        let left = Date(timeIntervalSinceNow: Double(hold.seconds))
        // The pill counts along, with its Stop beside the number.
        Pill.say("holding", hold.what, until: left)
        guard idle(Double(hold.seconds)) else {
            throw ActError(why: "held: stopped with \(max(Int(left.timeIntervalSinceNow.rounded()), 0)) s left, nothing after it ran")
        }
        proofs.append("Hold: counted \(hold.seconds) s\(hold.what.isEmpty ? "" : " for \(hold.what)"), not stopped.")
    }

    /// Waits while still looking, so what flashes by in the meantime is kept. False when stopped.
    func idle(_ seconds: Double) -> Bool {
        let until = Date(timeIntervalSinceNow: seconds)
        while until.timeIntervalSinceNow > 0 {
            if stopRequested() { return false }
            _ = try? screen.read()
            wait(min(max(until.timeIntervalSinceNow, 0), Self.poll))
        }
        return !stopRequested()
    }
}
