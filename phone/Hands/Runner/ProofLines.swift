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
                case .alreadyThere: throw ActError(why: "the action ran, but that text was already on screen before it, so it proves nothing. Read the screen below; do not repeat the action")
                case .notSeen: throw ActError(why: "the action ran, but those words did not newly appear in \(ms) ms. Read the screen below; do not repeat the action")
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
        let heard = Trace.shared.after(0)["seq"] as? Int ?? 0
        var told = 0
        var ran = false
        defer { Self.report(ran ? "released" : "held", "Going", hold.what, total: hold.seconds, left: 0) }
        while left.timeIntervalSinceNow > 0 {
            tick(&told, "Going", hold.what, total: hold.seconds, until: left)
            let answer = answered(since: heard)
            if answer == true { break }
            if stopRequested() || answer == false {
                throw ActError(why: "held: stopped with \(max(Int(left.timeIntervalSinceNow.rounded()), 0)) s left, nothing after it ran")
            }
            _ = try? screen.read()
            wait(Self.poll)
        }
        ran = true
        cleared = Date()
        proofs.append("Hold: counted \(hold.seconds) s\(hold.what.isEmpty ? "" : " for \(hold.what)"), not stopped.")
    }

    /// The countdown Pilot starts on its own. Stop holds it; so does anything said, unless it
    /// only agrees, which lets it go at once.
    func guardRisk(_ risk: Risk, name: String) throws {
        NSLog("Hands countdown %d s before %@", risk.seconds, name)
        let heard = Trace.shared.after(0)["seq"] as? Int ?? 0
        let held = ActError(why: "the owner held this, so nothing was done: \(risk.verb) (\(name.prefix(40))). Do not retry it; ask what they want instead.")
        var until = Date(timeIntervalSinceNow: Double(risk.seconds))
        Pill.say("holding", risk.verb, until: until)
        if case let .up(up) = card { up.say("\(risk.verb) in \(risk.seconds), say wait") }
        var spoken = ""
        var told = 0
        var ran = false
        let what = String(name.prefix(40))
        defer { Self.report(ran ? "released" : "held", risk.verb, what, total: risk.seconds, left: 0) }
        while until.timeIntervalSinceNow > 0 {
            tick(&told, risk.verb, what, total: risk.seconds, until: until)
            if stopRequested() { throw held }
            if let go = answered(since: heard) {
                if go { break }
                throw held
            }
            let said = (Trace.shared.after(heard)["events"] as? [[String: Any]] ?? []).last { $0["kind"] as? String == "heard" }
            if let text = said?["text"] as? String, !text.isEmpty {
                let final = said?["final"] as? Bool == true
                if final, Risk.agrees(text) { break }
                if final { throw held }
                // Words still arriving pause the clock, so it outlasts a long sentence.
                if text != spoken {
                    spoken = text
                    until = Date(timeIntervalSinceNow: Double(risk.seconds))
                    Pill.say("holding", risk.verb, until: until)
                }
            }
            wait(Self.poll)
        }
        ran = true
        popped = Date()
        cleared = Date()
        Pill.say("working", risk.verb)
    }

    /// Said once a second, so a Mac watching the countdown can show it.
    private func tick(_ told: inout Int, _ verb: String, _ what: String, total: Int, until: Date) {
        let left = Int(until.timeIntervalSinceNow.rounded(.up))
        guard left != told else { return }
        told = left
        Self.report("counting", verb, what, total: total, left: left)
    }

    private static func report(_ state: String, _ verb: String, _ what: String, total: Int, left: Int) {
        Trace.shared.add("hold", ["state": state, "verb": verb, "what": what, "total": total, "left": left])
    }

    /// Send now (true) or Wait (false), pressed on the pill since `seq`.
    private func answered(since seq: Int) -> Bool? {
        let events = Trace.shared.after(seq)["events"] as? [[String: Any]] ?? []
        return events.last { $0["kind"] as? String == "answer" }?["go"] as? Bool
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
