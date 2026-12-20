import XCTest
import UIKit

struct ActError: Error {
    let why: String
    /// The action was made and the screen did not answer. A proof line after it may still judge it.
    var unchanged = false
}

/// Performs act lines, the same shape as the Mac's (src/pilot/moves.rs), on the main thread.
final class Acts {
    let screen = Screen()
    let reel = Reel()
    /// Failures XCTest recorded during the current line, filled in by the test case.
    var issues: [String] = []
    /// How far the last scroll moved the content, worked out from the gesture itself: "down 31" is
    /// the content moving up by 31 percent of the screen, which the finger travel says exactly.
    var moved: String?
    var stopRequested: () -> Bool = { false }
    var marking: Marking = .off
    /// The last line was watched and rightly changed nothing, so there is nothing to wait for.
    var sameAsBefore = false
    var card: CardState = .off
    /// When a countdown last ran out, so the tap it was for is not counted down twice.
    var cleared = Date.distantPast
    /// When a countdown last popped the island open.
    var popped = Date.distantPast
    /// Set when the owner closes the card: what is running ends.
    private var cardClosed = false
    /// Runs something on the main thread between requests. The server sets it.
    var later: (@escaping () -> Void) -> Void = { _ in }
    /// Of the run of lines under way: every read, what was proved, what the caller had been
    /// shown, and when something was last done.
    var film = Film()
    var proofs: [String] = []
    private(set) var caller: Shot?
    /// The elements whose ids the caller is holding: those of the screen it was last given.
    private(set) var held: [Element] = []
    private(set) var actedAt = Date()

    static let settle = 2.0, unchangedFloor = 0.4, poll = 0.12

    func outline(further: Int = 240) throws -> String {
        if let under = underMarks { return under.text(further: further) + "\n(your marks are over this; more marks add to them, any other action clears them)" }
        let view = try screen.read()
        screen.deliver(view)
        screen.recordDeltaBaseline(view)
        return view.text(further: further)
    }

    /// Runs lines in order and stops at the first that fails, then reports the screen once.
    func run(_ lines: [String], frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        let lines = Self.joined(lines)
        // A batch that only draws adds to what is already drawn.
        if !lines.allSatisfy(Self.keepsMarks) { clearMarks() }
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()))
        defer { reel.wrap() }
        let before = screen.last
        held = before?.elements ?? []
        // Beside another app, the side last worked on stays the side, while both are still there.
        if let side = screen.aim, before?.halves.count == 2,
           screen.halves(on: screen.litScreen()).apps.contains(where: { $0.bundle == side }) {} else { screen.aim = nil }
        // The owner may have moved or closed the card since.
        cardClosed = false
        var gone = false
        if case let .up(up) = card, up.locate() == nil { (card, gone) = (.off, true) }
        // Nothing read for an earlier request is trusted: they may have touched the screen since.
        screen.acted()
        // An act tied to a frame goes only if the screen is still that one: input meant for an earlier
        // screen must not land on a later one. Taps, scrolls and typing check it on their own first read,
        // which costs nothing extra; any other first line gets a read of its own here.
        screen.bound = nil
        var bound: View?
        if let frame, !frame.isEmpty {
            if let verb = lines.first?.split(separator: " ").first, ["tap", "dclick", "press", "rclick", "drag", "scroll", "type", "replace", "swipe", "hold"].contains(String(verb)) {
                screen.bound = frame
            } else {
                let now = try screen.read()
                if now.frameID != frame {
                    let said = "stale, nothing touched: " + (screen.seen[frame].map { now.changed(from: $0) } ?? "not one this phone has shown")
                    return ["ok": false, "failed": String(said.prefix(190)), "frame": now.frameID, "done": [String](), "ms": ms(start, Date())]
                }
                bound = now
            }
        }
        defer { screen.bound = nil }
        var done: [String] = []
        var notes: [String] = gone ? ["the owner had closed the card"] : []
        var failed: String?
        // The last line was watched and changed nothing, so the screen is already known to be still.
        var unmoved = false
        var lastFailed = false
        var changes = false
        var before2: View? = bound ?? before
        (film, proofs, caller, actedAt) = (Film(), [], before?.shot, start)
        screen.onRead = { [unowned self] view in film.saw(view.shot, at: -start.timeIntervalSinceNow) }
        defer { screen.onRead = nil }
        let lastProof = lines.lastIndex(where: Self.proves) ?? 0
        for (number, line) in lines.enumerated() {
            if stopRequested() { failed = "\(Self.short(line)): stopped"; break }
            if cardClosed { failed = "\(Self.short(line)): the owner closed the card, which means stop; ask them before going on"; break }
            issues = []
            sameAsBefore = false
            film.moving = Self.carries(line)
            do {
                let began = Date()
                if !line.hasPrefix("hold ") {
                    let words = Pill.words(for: line)
                    Pill.say("working", words)
                    Trace.shared.add("say", ["text": words])
                    if case let .up(up) = card { up.say(words) }
                }
                // Marks are a picture laid over the screen. Anything else in this batch needs the screen back.
                if !Self.keepsMarks(line) { clearMarks() }
                if before2 == nil { before2 = try underMarks ?? screen.read() }
                // A proof further down is measured from the screen as it is before this.
                if number < lastProof, Self.does(line), !film.isOpen {
                    _ = try screen.read()
                    film.acting()
                }
                if Self.marks(line) {
                    if let note = try show(line.components(separatedBy: "\n")) { notes.append(note) }
                } else {
                    do {
                        if let note = try perform(line) { notes.append(note) }
                    } catch let error as ActError where error.unchanged
                        && number + 1 < lines.count && Self.proves(lines[number + 1]) {
                        notes.append("\(line): \(error.why)")
                    }
                }
                if Self.does(line) { actedAt = Date() }
                // Nothing moved, so the read that showed it still stands.
                if !sameAsBefore { screen.acted() }
                if Self.carries(line) { still() }
                if let issue = issues.first { throw ActError(why: issue) }
                // A drawing is long, and the caller already has its points.
                mirror()
                done.append(line.hasPrefix("stroke ") ? "stroke x\(line.split(separator: "|").count)" : Self.short(line))
                // Showing marks leaves the screen as it was, so it is not described again.
                changes = changes || !(line.hasPrefix("in ") || Self.marks(line))
                // The next line must not land in the middle of an animation. Pictures say when it is
                // over, and the one read after that is the one the next line works from.
                let performed = Date()
                if number + 1 < lines.count, !line.hasPrefix("in ") {
                    still(within: 0.8, every: 0.06)
                    screen.keep(try screen.read())
                }
                NSLog("Hands line %@: did %d ms, settled %d ms", verb(line), ms(began, performed), ms(performed, Date()))
            } catch let error as ActError {
                unmoved = error.unchanged
                lastFailed = number == lines.count - 1
                failed = "\(Self.short(line)): \(error.why)"
                break
            } catch {
                failed = "\(line): \(error.localizedDescription)"
                break
            }
        }
        let acted = Date()
        if case let .showing(sheet) = marking {
            let time = sheet.until == .distantFuture ? "" : " or for \(Int(sheet.until.timeIntervalSinceNow.rounded())) s"
            notes.append("showing until you act or they tap\(time); more marks add to it")
        }
        var reply: [String: Any] = ["ok": failed == nil, "done": done, "act_ms": ms(start, acted)]
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if !notes.isEmpty { reply["notes"] = notes }
        if !proofs.isEmpty { reply["proof"] = proofs }
        var end: Shot?
        if changes || failed != nil {
            // A batch that ends in marks leaves them up. The screen under them is the screen now.
            let after = try underMarks ?? (unmoved || sameAsBefore || stopRequested() ? screen.justRead() ?? screen.read() : settled(since: acted, before: before2))
            // A slow app may have answered after the watching ended. Then it is not a failure, and
            // saying it was would get the same thing done twice.
            if unmoved, lastFailed, let was = before2, was.lines != after.lines || was.bundle != after.bundle {
                (failed, reply["ok"], reply["failed"]) = (nil, true, nil)
                reply["done"] = done + [Self.short(lines[lines.count - 1])]
            }
            reply["now"] = describeNow(before: before, after: after, ms: ms(acted, max(acted, after.at)))
            screen.deliver(after)
            end = after.shot
        }
        let known = [caller, film.reads.first?.shot, end ?? film.reads.last?.shot].compactMap { $0 }
        if let meanwhile = Meanwhile.said(film.reads, known: known) { reply["meanwhile"] = meanwhile }
        else if let at = reel.passed {
            reply["meanwhile"] = String(format: "Seen meanwhile: something showed and was gone at %.1fs (strip shows it).", at)
        }
        // The first frame is how things were and one more is the result. More than that is motion.
        if reel.count > 2 { reply["frames"] = reel.count }
        if let moved { reply["moved"] = moved; self.moved = nil }
        reply["ms"] = ms(start, Date())
        return reply
    }

    /// Stroke lines that follow each other become one, so a drawing is one gesture record and the
    /// screen is not read between its strokes.
    static func joined(_ lines: [String]) -> [String] {
        lines.reduce(into: []) { out, line in
            if marks(line), let last = out.last, marks(last) {
                out[out.count - 1] = last + "\n" + line
                return
            }
            if line.hasPrefix("stroke "), let last = out.last, last.hasPrefix("stroke ") {
                out[out.count - 1] = last + " |" + line.dropFirst("stroke".count)
            } else {
                out.append(line)
            }
        }
    }

    /// `card` puts the live card up over the app in front; `card off` takes it down.
    private func card(_ wanted: String) throws -> String? {
        let view = try screen.read()
        switch (wanted, card) {
        case ("off", let .up(up)):
            card = .off
            up.stop(then: view.bundle)
        case ("on", .off):
            let up = try Card(screen: view.size, then: view.bundle)
            up.closed = { [unowned self] in
                (card, cardClosed) = (.off, true)
                // Tapping the card opens the runner's own black screen; put the owner's app back.
                let behind = screen.last?.bundle ?? view.bundle
                DispatchQueue.main.async { XCUIApplication(bundleIdentifier: behind).activate() }
            }
            card = .up(up)
            // iOS remembers a card left tucked at the edge and puts the next one there too.
            bringOut(up, in: view)
        case ("on", let .up(up)): bringOut(up, in: view)
        case ("off", .off): break
        default: throw ActError(why: "card takes on or off")
        }
        screen.acted()
        return nil
    }

    private func mirror() {
        guard case let .up(up) = card else { return }
        let display = screen.last?.display ?? HandsPrivate.display(of: screen.litScreen())
        guard let picture = HandsPrivate.frame(ofDisplay: display) else { return }
        up.show(picture)
    }

    /// Flings the card out from under a finger about to land there.
    func clearOfCard(_ points: [CGPoint], in view: View) throws {
        guard case let .up(up) = card, up.covers(points) else { return }
        for _ in 0..<2 {
            guard let way = up.out(of: points) else { break }
            try fling(way, in: view)
            up.locate()
            if !up.covers(points) { return }
        }
        throw ActError(why: "the card is in the way of that touch; say card off")
    }

    /// Takes the card off the screen for a picture, then brings it back.
    func withoutCard<T>(_ work: () -> T) -> T {
        guard case let .up(up) = card, up.locate() != nil, let way = up.tuck, let view = try? screen.read(),
              (try? fling(way, in: view)) != nil else { return work() }
        let made = work()
        up.locate()
        bringOut(up, in: view)
        screen.acted()
        return made
    }

    private func bringOut(_ up: Card, in view: View) {
        up.locate()
        guard let tab = up.tab else { return }
        try? place([[[Double(tab.x), Double(tab.y), 0], [Double(tab.x), Double(tab.y), 0.05]]], in: view)
        wait(0.3)
        up.locate()
    }

    private func fling(_ way: [CGPoint], in view: View) throws {
        try place([way.enumerated().map { [Double($1.x), Double($1.y), Double($0) * 0.025] }], in: view)
        wait(0.7)
    }

    /// A line as it is said back: the caller has the shapes it sent already.
    private static func short(_ line: String) -> String {
        line.split(separator: "\n").map { $0.hasPrefix("annotate ") ? "annotate" : String($0) }.joined(separator: "; ")
    }

    private static func keepsMarks(_ line: String) -> Bool {
        marks(line) || line.hasPrefix("wait ") || line.hasPrefix("unmark ")
    }

    private func verb(_ line: String) -> String { String(line.prefix { $0 != " " }) }

    private func ms(_ from: Date, _ to: Date) -> Int { Int(to.timeIntervalSince(from) * 1000) }

    /// Read until two reads agree, so a list still coasting is waited out. An unchanged screen this early may only mean the app has not reacted yet.
    func settled(since: Date, before: View?) throws -> View {
        // Reading in the middle of a transition is slow and soon out of date.
        still(within: 0.8, every: 0.06)
        var previous = try screen.read()
        while Date().timeIntervalSince(since) < Self.settle {
            wait(Self.poll)
            let next = try screen.read()
            let changed = before.map { $0.lines != next.lines || $0.bundle != next.bundle } ?? true
            if next.lines == previous.lines, changed || Date().timeIntervalSince(since) >= Self.unchangedFloor {
                screen.keep(next)
                return next
            }
            previous = next
        }
        return previous
    }

    func wait(_ seconds: Double) {
        RunLoop.current.run(until: Date(timeIntervalSinceNow: seconds))
    }

    /// Returns a note worth telling the caller about.
    private func perform(_ line: String) throws -> String? {
        let parts = line.split(separator: " ", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
        let verb = parts[0]
        let rest = parts.count > 1 ? parts[1] : ""
        let words = rest.split(separator: " ").map(String.init)
        if Risk.touches.contains(verb), let asked = Risk.permission(try (screen.justRead() ?? screen.read()).openings) {
            throw ActError(why: "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop")
        }
        // Leaving for the Home Screen ends the reading of one side.
        if verb == "home" { screen.aim = nil }
        switch verb {
        // Every run starts by taking marks down, so there is nothing left to do.
        case "unmark": if let tag = words.first { try unmark(tag) }; return nil
        case "card": return try card(words.first ?? "on")
        // Every reply ends with the screen, so asking to see it is already answered.
        case "look", "screenshot": return nil
        case "tap", "click": return try tap(words)
        case "dclick": return try doubleTap(words)
        // The phone's secondary click is a long press.
        case "rclick", "press": return try longPress(words)
        case "drag": return try drag(words)
        case "swipe": return try swipe(words)
        case "stroke": return try stroke(words)
        case "scroll": return try scroll(words, rest: rest)
        case "refresh": return try refresh()
        case "pinch": return try twoFingers(words, turning: false)
        case "rotate": return try twoFingers(words, turning: true)
        case "back", "home", "switcher", "notifications", "control": return try system(verb)
        case "type":
            if rest.hasPrefix("--clear ") {
                let text = unescape(String(rest.dropFirst("--clear ".count)))
                if text.contains("\n") { try guardReturn() }
                return try typeReplacing(text, clearFirst: true)
            }
            let text = unescape(rest)
            if text.contains("\n") { try guardReturn() }
            return try type(text)
        case "replace":
            let text = unescape(rest)
            if text.contains("\n") { try guardReturn() }
            return try typeReplacing(text, clearFirst: true)
        case "clear": return try clearField()
        case "key": return try key(words.joined())
        case "open": try open(rest.trimmingCharacters(in: .whitespaces))
        case "beside": return try beside(rest.trimmingCharacters(in: .whitespaces))
        case "in":
            guard words.count == 1, words[0].contains(".") else { throw ActError(why: "in needs a bundle id") }
            screen.aim = words[0]
        case "orient":
            let turns: [String: UIDeviceOrientation] = [
                "portrait": .portrait, "left": .landscapeLeft, "right": .landscapeRight, "upside-down": .portraitUpsideDown,
            ]
            guard let turn = turns[words.first ?? ""] else { throw ActError(why: "orient needs portrait, left, right or upside-down") }
            XCUIDevice.shared.orientation = turn
            wait(1)
        case "wait": _ = idle(min(max(Double(words.first ?? "") ?? 1, 0), 10))
        case "expect": try prove(.appear, rest)
        case "gone": try prove(.leave, rest)
        case "hold": try countDown(words)
        default: throw ActError(why: "Pilot does not know this move")
        }
        return nil
    }

    /// Return is counted down like the Send button where the keyboard says it sends.
    private func guardReturn() throws {
        guard try screen.read().returnSends, let risk = Risk.of("Send", kind: "button") else { return }
        // A planned `hold` just now already gave the owner their say.
        if -cleared.timeIntervalSinceNow > 5 { try guardRisk(risk, name: "Return") }
        // One countdown covers one send.
        cleared = .distantPast
    }

    private func unescape(_ text: String) -> String {
        var out = "", escaped = false
        for c in text {
            if escaped {
                switch c {
                case "n": out += "\n"
                case "t": out += "\t"
                case "\\": out += "\\"
                default: out += "\\\(c)"
                }
                escaped = false
            } else if c == "\\" {
                escaped = true
            } else {
                out.append(c)
            }
        }
        if escaped { out += "\\" }
        return out
    }

    private func type(_ text: String) throws -> String? {
        guard !text.isEmpty else { throw ActError(why: "nothing to type") }
        var view = try screen.justRead() ?? screen.read()
        // The keyboard may still be on its way up after a tap, and early keys would be lost.
        let until = Date(timeIntervalSinceNow: 1.5)
        while view.focus == nil, !view.keyboard, Date() < until {
            wait(Self.poll)
            view = try screen.read()
        }
        // With one place on the screen to write, that is where it goes. Never a password field.
        var tapped: String?
        if view.focus == nil, !view.keyboard {
            // A page of text is where writing goes, named or not (an open note's has no name),
            // ahead of a search box beside it.
            let pages = view.elements.filter { $0.kind == "textarea" && $0.frame.height > 40 && !$0.helper }
            var fields = pages.isEmpty ? view.elements.filter { ["textfield", "searchfield"].contains($0.kind) && !$0.helper } : pages
            // Beside a button that makes a new one, words are not a search unless the box is tapped.
            if fields.first?.kind == "searchfield", composer(view) != nil { fields = [] }
            if fields.count == 1 {
                let field = fields[0]
                // Low in a page of text, so it goes after what is there.
                let y = field.kind == "textarea" ? max(field.center.y, min(field.frame.maxY, view.size.height) - 40) : field.center.y
                _ = try perform("tap \(Int(field.center.x)) \(Int(y))")
                let ready = Date(timeIntervalSinceNow: 1.5)
                repeat {
                    wait(Self.poll)
                    view = try screen.read()
                } while view.focus == nil && !view.keyboard && Date() < ready
                tapped = "tapped the only text field first"
            }
        }
        screen.deliver(view)
        guard view.focus != nil || view.keyboard else {
            let new = composer(view).map { "; to write something new send `tap \($0)` and `type` together" } ?? ""
            throw ActError(why: "nothing has the keyboard; tap a text field first" + new)
        }
        if let why = HandsPrivate.type(text, speed: 60, display: view.display, orientation: view.orientation) {
            throw ActError(why: why)
        }
        // Say so when the field does not show the text. Return may have submitted and cleared it.
        guard let field = view.focus, !field.secure, !text.contains("\n"), !text.contains("\t") else {
            return [tapped, "typing not confirmed by reading the field"].compactMap { $0 }.joined(separator: "; ")
        }
        let deadline = Date(timeIntervalSinceNow: 1.5)
        var shown = ""
        repeat {
            wait(Self.poll)
            let next = try screen.read()
            guard let now = next.focus else { break }
            shown = now.value
            if shown.contains(text) { return tapped }
        } while Date() < deadline
        if shown.localizedCaseInsensitiveContains(text) { return "the field changed the capitals: \"\(shown)\"" }
        if shown == field.value {
            throw ActError(why: "typed, but the field still reads \"\(shown.prefix(200))\"", unchanged: true)
        }
        return "typing not confirmed; the field reads \"\(shown.prefix(200))\""
    }

    /// Single-round-trip clear + type with verified readback (`type --clear <text>` / `replace <text>` / `batch`).
    private func typeReplacing(_ text: String, clearFirst: Bool) throws -> String? {
        guard clearFirst else { return try type(text) }
        guard !text.isEmpty else { throw ActError(why: "nothing to type") }
        var view = try screen.justRead() ?? screen.read()
        let until = Date(timeIntervalSinceNow: 1.5)
        while view.focus == nil, !view.keyboard, Date() < until {
            wait(Self.poll)
            view = try screen.read()
        }
        var tapped: String?
        if view.focus == nil, !view.keyboard {
            let pages = view.elements.filter { $0.kind == "textarea" && $0.frame.height > 40 && !$0.helper }
            var fields = pages.isEmpty ? view.elements.filter { ["textfield", "searchfield"].contains($0.kind) && !$0.helper } : pages
            if fields.first?.kind == "searchfield", composer(view) != nil { fields = [] }
            if fields.count == 1 {
                let field = fields[0]
                let y = field.kind == "textarea" ? max(field.center.y, min(field.frame.maxY, view.size.height) - 40) : field.center.y
                _ = try perform("tap \(Int(field.center.x)) \(Int(y))")
                let ready = Date(timeIntervalSinceNow: 1.5)
                repeat {
                    wait(Self.poll)
                    view = try screen.read()
                } while view.focus == nil && !view.keyboard && Date() < ready
                tapped = "tapped the only text field first"
            }
        }
        screen.keep(view)
        let beforeFrame = view.frameID
        var clearedNote: String?
        if let focused = view.focus, !focused.value.isEmpty {
            _ = try clearField()
            clearedNote = "cleared"
            view = try screen.justRead() ?? screen.read()
            screen.keep(view)
        }
        let typeNote = try type(text)
        let after = try screen.justRead() ?? screen.read()
        let deltaNote = after.frameID != beforeFrame ? "frame \(after.frameID)" : nil
        let parts = [tapped, clearedNote, typeNote, deltaNote].compactMap { $0 }.filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: "; ")
    }

    /// Compact multi-step phone batch executor (`POST /batch`).
    /// Runs `tap`/`type`/`scroll`/`wait`/`key`/`expect`/`gone` in one round-trip,
    /// stopping cleanly on initial stale frame, 0 ms stop request, permission alert, or unexpected bundle drift.
    func runBatch(steps: [[String: Any]], frame: String? = nil, stopOnDrift: Bool = true) throws -> [String: Any] {
        guard !steps.isEmpty, steps.count <= 24 else {
            throw ActError(why: "batch needs between 1 and 24 steps")
        }
        let start = Date()
        clearMarks()
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()))
        defer { reel.wrap() }
        let prior = screen.last
        held = prior?.elements ?? []
        if let side = screen.aim, prior?.halves.count == 2,
           screen.halves(on: screen.litScreen()).apps.contains(where: { $0.bundle == side }) {} else { screen.aim = nil }
        cardClosed = false
        var gone = false
        if case let .up(up) = card, up.locate() == nil { (card, gone) = (.off, true) }
        screen.acted()
        screen.bound = nil
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        screen.keep(initial)
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "completed_steps": 0,
                "total_steps": steps.count,
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "act_ms": 0,
                "ms": ms(start, Date()),
            ]
        }

        var done: [String] = []
        var notes: [String] = gone ? ["the owner had closed the card"] : []
        var stepFrames: [String] = []
        var failed: String?
        var stoppedReason: String?
        var unmoved = false
        var completed = 0
        (film, proofs, caller, actedAt) = (Film(), [], initial.shot, start)
        screen.onRead = { [unowned self] view in film.saw(view.shot, at: -start.timeIntervalSinceNow) }
        defer { screen.onRead = nil }

        for (index, step) in steps.enumerated() {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "step \(index + 1): stopped"
                break
            }
            if cardClosed {
                stoppedReason = "card_closed"
                failed = "step \(index + 1): the owner closed the card, which means stop"
                break
            }
            guard let rawOp = step["op"] as? String else {
                stoppedReason = "invalid_step"
                failed = "step \(index + 1): missing op"
                break
            }
            let op = rawOp.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if let expectedFrame = step["expected_frame"] as? String, !expectedFrame.isEmpty {
                let current = try screen.justRead() ?? screen.read()
                if current.frameID != expectedFrame {
                    stoppedReason = "stale"
                    failed = "step \(index + 1) (\(op)): stale frame \(current.frameID) != \(expectedFrame)"
                    break
                }
            }
            let bundleBefore = (screen.justRead() ?? screen.last ?? initial).bundle
            issues = []
            sameAsBefore = false
            do {
                let label: String
                var note: String?
                switch op {
                case "tap":
                    let line: String
                    if let target = step["target"] as? String, !target.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        line = "tap \(target.trimmingCharacters(in: .whitespacesAndNewlines))"
                    } else if let x = (step["x"] as? NSNumber)?.intValue, let y = (step["y"] as? NSNumber)?.intValue {
                        line = "tap \(x) \(y)"
                    } else {
                        throw ActError(why: "tap step needs target or x/y")
                    }
                    label = line
                    Pill.say("working", Pill.words(for: line))
                    note = try perform(line)
                case "type":
                    guard let rawText = step["text"] as? String, !rawText.isEmpty else {
                        throw ActError(why: "type step needs non-empty text")
                    }
                    let clearFirst = step["clear"] as? Bool ?? false
                    let text = unescape(rawText)
                    if text.contains("\n") { try guardReturn() }
                    label = clearFirst ? "type --clear \(String(text.prefix(32)))" : "type \(String(text.prefix(32)))"
                    Pill.say("working", clearFirst ? "Replacing text" : "Typing")
                    if let asked = Risk.permission(try (screen.justRead() ?? screen.read()).openings) {
                        stoppedReason = "permission_alert"
                        throw ActError(why: "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop")
                    }
                    note = try typeReplacing(text, clearFirst: clearFirst)
                case "scroll":
                    let line: String
                    if let to = step["to"] as? String, !to.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        let up = (step["direction"] as? String)?.lowercased() == "up"
                        line = up ? "scroll to up \(to)" : "scroll to \(to)"
                    } else if let dir = step["direction"] as? String, ["up", "down", "left", "right", "top", "bottom"].contains(dir.lowercased()) {
                        let d = dir.lowercased()
                        if ["top", "bottom"].contains(d) {
                            line = "scroll \(d)"
                        } else if let times = (step["times"] as? NSNumber)?.intValue, times > 1 {
                            line = "scroll \(d) \(min(times, 8))"
                        } else {
                            line = "scroll \(d)"
                        }
                    } else {
                        throw ActError(why: "scroll step needs direction or to")
                    }
                    label = line
                    Pill.say("working", Pill.words(for: line))
                    note = try perform(line)
                case "wait":
                    let secs = min(max((step["seconds"] as? NSNumber)?.doubleValue ?? 0.5, 0.0), 10.0)
                    label = String(format: "wait %.2f", secs)
                    _ = idle(secs)
                    sameAsBefore = true
                case "key":
                    guard let name = step["name"] as? String, !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                        throw ActError(why: "key step needs name")
                    }
                    let line = "key \(name.trimmingCharacters(in: .whitespacesAndNewlines))"
                    label = line
                    Pill.say("working", Pill.words(for: line))
                    note = try perform(line)
                case "expect":
                    guard let text = step["text"] as? String, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                        throw ActError(why: "expect step needs text")
                    }
                    label = "expect \(text)"
                    try prove(.appear, text)
                case "gone":
                    guard let text = step["text"] as? String, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                        throw ActError(why: "gone step needs text")
                    }
                    label = "gone \(text)"
                    try prove(.leave, text)
                default:
                    throw ActError(why: "unsupported batch op \(op)")
                }
                if let note, !note.isEmpty { notes.append(note) }
                if op != "wait" { actedAt = Date() }
                if !sameAsBefore { screen.acted() }
                if let issue = issues.first { throw ActError(why: issue) }
                mirror()
                done.append(label)
                completed += 1
                if index + 1 < steps.count {
                    if !sameAsBefore && op != "wait" {
                        still(within: 0.45, every: 0.05)
                    }
                    let mid = try screen.read()
                    screen.keep(mid)
                    stepFrames.append(mid.frameID)
                    if stopOnDrift, ["type", "scroll", "wait"].contains(op), mid.bundle != bundleBefore {
                        stoppedReason = "drift"
                        failed = "step \(index + 1) (\(op)): screen drifted from \(bundleBefore) to \(mid.bundle)"
                        break
                    }
                }
            } catch let error as ActError {
                unmoved = error.unchanged
                if stoppedReason == nil {
                    stoppedReason = error.why.contains("asking its owner") ? "permission_alert" : "step_failed"
                }
                failed = "step \(index + 1) (\(op)): \(error.why)"
                break
            } catch {
                stoppedReason = stoppedReason ?? "step_failed"
                failed = "step \(index + 1) (\(op)): \(error.localizedDescription)"
                break
            }
        }

        let acted = Date()
        let after = try (unmoved || sameAsBefore || stopRequested() ? screen.justRead() ?? screen.read() : settled(since: acted, before: initial))
        screen.deliver(after)
        stepFrames.append(after.frameID)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        var reply: [String: Any] = [
            "ok": failed == nil,
            "completed_steps": completed,
            "total_steps": steps.count,
            "done": done,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "step_frames": stepFrames,
            "act_ms": ms(start, acted),
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if !notes.isEmpty { reply["notes"] = notes }
        if !proofs.isEmpty { reply["proof"] = proofs }
        if reel.count > 2 { reply["frames"] = reel.count }
        if let moved { reply["moved"] = moved; self.moved = nil }
        return reply
    }

    /// Desktop-parity bounded on-device `wait_for` (`POST /wait_for`):
    /// supports `appear`, `disappear`, `text_contains`, `settle` (plus legacy `text`/`gone`),
    /// bounded `timeout_ms` (`100..=10_000`) & `interval_ms` (`100..=1_000`), `0 ms` `stopRequested()`
    /// every tick, fail-closed `permission_alert`, and `isSecureTextEntry` value masking (`[masked]`).
    func waitFor(
        text rawText: String?,
        gone rawGone: String?,
        mode rawMode: String? = nil,
        timeout rawTimeout: Double? = nil,
        timeoutMs rawTimeoutMs: Int? = nil,
        intervalMs rawIntervalMs: Int? = nil
    ) throws -> [String: Any] {
        let modeNorm = rawMode?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""
        let wantText = rawText?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let wantGone = rawGone?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let needleText = Shot.plain(wantText)
        let needleGone = Shot.plain(wantGone)

        let resolvedMode: String
        if modeNorm == "settle" {
            resolvedMode = "settle"
        } else if ["appear", "text_contains"].contains(modeNorm) {
            guard !needleText.isEmpty else {
                throw ActError(why: "wait_for \(modeNorm) needs non-empty text")
            }
            resolvedMode = modeNorm
        } else if modeNorm == "disappear" {
            guard !needleGone.isEmpty || !needleText.isEmpty else {
                throw ActError(why: "wait_for disappear needs non-empty text or gone")
            }
            resolvedMode = "disappear"
        } else if !needleText.isEmpty && !needleGone.isEmpty {
            resolvedMode = "both"
        } else if !needleText.isEmpty {
            resolvedMode = "appear"
        } else if !needleGone.isEmpty {
            resolvedMode = "disappear"
        } else {
            throw ActError(why: "wait_for needs appear/disappear/text_contains/settle or text/gone")
        }

        let effectiveNeedleText = (resolvedMode == "appear" || resolvedMode == "text_contains" || resolvedMode == "both") ? needleText : ""
        let effectiveNeedleGone = resolvedMode == "disappear"
            ? (!needleGone.isEmpty ? needleGone : needleText)
            : (resolvedMode == "both" ? needleGone : "")
        let displayGone = !wantGone.isEmpty ? wantGone : wantText

        let cappedTimeout: Double
        if let tms = rawTimeoutMs {
            let clamped = min(max(tms, 100), 10_000)
            cappedTimeout = Double(clamped) / 1000.0
        } else {
            let secs = rawTimeout ?? 8.0
            cappedTimeout = min(max(secs.isFinite ? secs : 8.0, 0.1), 30.0)
        }
        let intervalSec = Double(min(max(rawIntervalMs ?? 250, 100), 1_000)) / 1000.0
        let start = Date()
        let deadline = start.addingTimeInterval(cappedTimeout)
        screen.acted()
        let initial = try screen.read()
        var latest = initial
        var prevFrameID: String? = nil
        var polls = 0

        let condition: String
        if resolvedMode == "both" {
            condition = "both"
        } else if resolvedMode == "disappear" {
            condition = modeNorm == "disappear" ? "disappear" : "gone"
        } else if resolvedMode == "appear" {
            condition = modeNorm == "appear" ? "appear" : "text"
        } else {
            condition = resolvedMode
        }

        func maskedCount(in view: View) -> Int {
            view.elements.filter { !$0.helper && ($0.secure || $0.kind == "securefield") }.count
        }

        // Fail-closed: NEVER match against raw `isSecureTextEntry` / `securefield` values!
        func findMatch(needle: String, in view: View) -> (label: String, elementID: Int?, rect: [Int]?)? {
            for el in view.elements where !el.helper {
                let isSecure = el.secure || el.kind == "securefield"
                let nameMatches = Shot.plain(el.name).contains(needle)
                let valueMatches = !isSecure && Shot.plain(el.value).contains(needle)
                if nameMatches || valueMatches {
                    let r = el.frame
                    let label = el.name.isEmpty
                        ? (isSecure ? "[masked]" : String(el.value.prefix(80)))
                        : String(el.name.prefix(80))
                    return (
                        label: label,
                        elementID: el.id,
                        rect: [Int(r.origin.x.rounded()), Int(r.origin.y.rounded()), Int(r.size.width.rounded()), Int(r.size.height.rounded())]
                    )
                }
            }
            if Shot.plain(view.heading).contains(needle) {
                return (label: String(view.heading.prefix(80)), elementID: nil, rect: nil)
            }
            if let open = view.openings.first(where: { Shot.plain($0).contains(needle) }) {
                return (label: String(open.prefix(80)), elementID: nil, rect: nil)
            }
            return nil
        }

        while true {
            polls += 1
            if stopRequested() {
                screen.deliver(latest)
                let elapsed = ms(start, Date())
                return [
                    "ok": false,
                    "matched": false,
                    "mode": resolvedMode,
                    "condition": condition,
                    "stopped_reason": "stopped",
                    "failed": "wait_for: stopped",
                    "frame": latest.frameID,
                    "frame_id": latest.frameID,
                    "polls": polls,
                    "masked_secure_fields": maskedCount(in: latest),
                    "elapsed_ms": elapsed,
                    "now": describeNow(before: initial, after: latest, ms: elapsed),
                    "ms": elapsed,
                ]
            }
            if let asked = Risk.permission(latest.openings) {
                screen.deliver(latest)
                let elapsed = ms(start, Date())
                return [
                    "ok": false,
                    "matched": false,
                    "mode": resolvedMode,
                    "condition": condition,
                    "stopped_reason": "permission_alert",
                    "failed": "permission alert open: \(asked.prefix(90))",
                    "frame": latest.frameID,
                    "frame_id": latest.frameID,
                    "polls": polls,
                    "masked_secure_fields": maskedCount(in: latest),
                    "elapsed_ms": elapsed,
                    "now": describeNow(before: initial, after: latest, ms: elapsed),
                    "ms": elapsed,
                ]
            }

            var satisfied = false
            var textHit: (label: String, elementID: Int?, rect: [Int]?)? = nil
            if resolvedMode == "settle" {
                if let prev = prevFrameID, prev == latest.frameID {
                    satisfied = true
                }
                prevFrameID = latest.frameID
            } else {
                textHit = effectiveNeedleText.isEmpty ? nil : findMatch(needle: effectiveNeedleText, in: latest)
                let textSatisfied = effectiveNeedleText.isEmpty || textHit != nil
                let goneSatisfied = effectiveNeedleGone.isEmpty || findMatch(needle: effectiveNeedleGone, in: latest) == nil
                satisfied = textSatisfied && goneSatisfied
            }

            if satisfied {
                screen.keep(latest)
                screen.deliver(latest)
                let elapsed = ms(start, Date())
                var reply: [String: Any] = [
                    "ok": true,
                    "matched": true,
                    "mode": resolvedMode,
                    "condition": condition,
                    "frame": latest.frameID,
                    "frame_id": latest.frameID,
                    "polls": polls,
                    "masked_secure_fields": maskedCount(in: latest),
                    "elapsed_ms": elapsed,
                    "now": describeNow(before: initial, after: latest, ms: elapsed),
                    "ms": elapsed,
                ]
                if let hit = textHit {
                    reply["label"] = hit.label
                    if let eid = hit.elementID { reply["element_id"] = eid }
                    if let rect = hit.rect { reply["rect"] = rect }
                } else if resolvedMode == "settle" {
                    reply["label"] = "settled"
                } else if !displayGone.isEmpty {
                    reply["label"] = String(displayGone.prefix(80))
                }
                return reply
            }
            if Date() >= deadline {
                screen.deliver(latest)
                let elapsed = ms(start, Date())
                let targetDesc: String
                if resolvedMode == "settle" {
                    targetDesc = "screen settle"
                } else if !effectiveNeedleText.isEmpty && !effectiveNeedleGone.isEmpty {
                    targetDesc = "text \"\(wantText.prefix(40))\" and gone \"\(displayGone.prefix(40))\""
                } else if !effectiveNeedleText.isEmpty {
                    targetDesc = "text \"\(wantText.prefix(60))\""
                } else {
                    targetDesc = "gone \"\(displayGone.prefix(60))\""
                }
                return [
                    "ok": false,
                    "matched": false,
                    "mode": resolvedMode,
                    "condition": condition,
                    "stopped_reason": "timeout",
                    "failed": "wait_for timed out after \(elapsed) ms waiting for \(targetDesc)",
                    "frame": latest.frameID,
                    "frame_id": latest.frameID,
                    "polls": polls,
                    "masked_secure_fields": maskedCount(in: latest),
                    "elapsed_ms": elapsed,
                    "now": describeNow(before: initial, after: latest, ms: elapsed),
                    "ms": elapsed,
                ]
            }
            let remaining = deadline.timeIntervalSinceNow
            wait(min(max(remaining, 0.02), intervalSec))
            if stopRequested() { continue }
            latest = try screen.read()
        }
    }

    /// Single-call deterministic post-action contract (`POST /assert_screen`):
    /// checks `must_contain`, `must_not_contain`, and `expected_app` on the live screen
    /// with fail-closed `isSecureTextEntry` value masking and `0 ms` `stopRequested()`.
    func assertScreenAction(
        mustContain rawContain: [String],
        mustNotContain rawNotContain: [String],
        expectedApp rawExpectedApp: String?
    ) throws -> [String: Any] {
        let contain = rawContain.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        let notContain = rawNotContain.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        let expectedApp = rawExpectedApp?.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanExpected = (expectedApp?.isEmpty == false) ? expectedApp : nil
        guard !contain.isEmpty || !notContain.isEmpty || cleanExpected != nil else {
            throw ActError(why: "assert_screen needs at least one of must_contain, must_not_contain, or expected_app")
        }
        guard contain.count <= 16, notContain.count <= 16 else {
            throw ActError(why: "assert_screen allows at most 16 items per list")
        }
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "passed": false,
                "failed_checks": ["stopped"],
                "stopped_reason": "stopped",
                "failed": "assert_screen: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        let maskedSecure = view.elements.filter { !$0.helper && ($0.secure || $0.kind == "securefield") }.count
        if let asked = Risk.permission(view.openings) {
            return [
                "ok": false,
                "passed": false,
                "failed_checks": ["permission_alert: \(asked.prefix(90))"],
                "stopped_reason": "permission_alert",
                "failed": "permission alert open: \(asked.prefix(90))",
                "bundle": view.bundle,
                "frame_id": view.frameID,
                "frame": view.frameID,
                "masked_secure_fields": maskedSecure,
                "ms": ms(start, Date()),
            ]
        }

        // Build strictly secure-masked corpus: NEVER include `isSecureTextEntry` values.
        var corpus: [String] = []
        corpus.reserveCapacity(view.elements.count * 2 + 4)
        if !view.heading.isEmpty { corpus.append(Shot.plain(view.heading)) }
        for open in view.openings where !open.isEmpty { corpus.append(Shot.plain(open)) }
        for el in view.elements where !el.helper {
            if !el.name.isEmpty { corpus.append(Shot.plain(el.name)) }
            let isSecure = el.secure || el.kind == "securefield"
            if !isSecure && !el.value.isEmpty {
                corpus.append(Shot.plain(el.value))
            }
        }

        func matchesCorpus(_ rawNeedle: String) -> Bool {
            let needle = Shot.plain(rawNeedle)
            guard !needle.isEmpty else { return false }
            return corpus.contains { $0.contains(needle) }
        }

        var failedChecks: [String] = []
        var checksRun = 0

        if let exp = cleanExpected {
            checksRun += 1
            let expLow = exp.lowercased()
            let matchedApp: Bool
            if exp.contains(".") {
                matchedApp = view.bundle.lowercased() == expLow
            } else {
                matchedApp = view.bundle.lowercased().contains(expLow) || view.header.lowercased().contains(expLow)
            }
            if !matchedApp {
                failedChecks.append("expected_app mismatch: expected \"\(exp.prefix(80))\", got \"\(view.bundle)\"")
            }
        }
        for needle in contain {
            checksRun += 1
            if !matchesCorpus(needle) {
                failedChecks.append("missing must_contain: \"\(needle.prefix(60))\"")
            }
        }
        for needle in notContain {
            checksRun += 1
            if matchesCorpus(needle) {
                failedChecks.append("found must_not_contain: \"\(needle.prefix(60))\"")
            }
        }

        return [
            "ok": true,
            "passed": failedChecks.isEmpty,
            "failed_checks": failedChecks,
            "checks_run": checksRun,
            "bundle": view.bundle,
            "frame_id": view.frameID,
            "frame": view.frameID,
            "masked_secure_fields": maskedSecure,
            "ms": ms(start, Date()),
        ]
    }

    /// Desktop-parity compact screen search (`POST /find`, mirroring `Snapshot(find=...)`):
    /// filters the live screen tree by substring or word-boundary query and returns only
    /// matching controls (`id`, `kind`, `name`, `rect`, `center`, `line`) + fresh `frame`.
    func findControls(query rawQuery: String, wordBoundary: Bool = false, limit rawLimit: Int = 20) throws -> [String: Any] {
        let cleaned = rawQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        let needles = cleaned
            .split(separator: ",")
            .map { Shot.plain(String($0)) }
            .filter { !$0.isEmpty }
        guard !needles.isEmpty else {
            throw ActError(why: "find needs a non-empty query")
        }
        let cappedLimit = min(max(rawLimit, 1), 50)
        let start = Date()
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        screen.deliver(view)

        func matches(_ haystack: String) -> Bool {
            let plain = Shot.plain(haystack)
            guard !plain.isEmpty else { return false }
            if !wordBoundary {
                return needles.contains { plain.contains($0) }
            }
            let padded = " \(plain) "
            return needles.contains { needle in
                padded.contains(" \(needle) ")
            }
        }

        var items: [[String: Any]] = []
        for el in view.elements where !el.helper {
            if matches(el.name) || matches(el.value) || matches(el.kind) {
                let r = el.frame
                var entry: [String: Any] = [
                    "id": el.id,
                    "kind": el.kind,
                    "name": String(el.name.prefix(80)),
                    "rect": [Int(r.origin.x.rounded()), Int(r.origin.y.rounded()), Int(r.size.width.rounded()), Int(r.size.height.rounded())],
                    "center": [Int(el.center.x.rounded()), Int(el.center.y.rounded())],
                    "line": el.line,
                ]
                if !el.value.isEmpty { entry["value"] = String(el.value.prefix(80)) }
                items.append(entry)
                if items.count >= cappedLimit { break }
            }
        }

        var beyondMatches: [String] = []
        var seenBeyond: Set<String> = []
        for b in view.beyond where matches(b.name) {
            if seenBeyond.insert(b.name).inserted {
                beyondMatches.append(String(b.name.prefix(64)))
                if beyondMatches.count >= 10 { break }
            }
        }

        return [
            "ok": true,
            "query": cleaned,
            "word_boundary": wordBoundary,
            "frame": view.frameID,
            "window": view.header,
            "count": items.count,
            "matches": items,
            "beyond": beyondMatches,
            "ms": ms(start, Date()),
        ]
    }

    /// Frame-bound `double_tap` (`POST /double_tap`): delegates to `run(["dclick ..."], frame:)`
    /// preserving `screen.bound` stale-screen guard, permission guard, and fresh `now` outline.
    func doubleTapAction(target: String?, x: Int?, y: Int?, frame: String?) throws -> [String: Any] {
        let line: String
        if let t = target?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty {
            line = "dclick \(t)"
        } else if let x, let y {
            line = "dclick \(x) \(y)"
        } else {
            throw ActError(why: "double_tap needs target or x/y")
        }
        return try run([line], frame: frame)
    }

    /// Frame-bound `long_press` (`POST /long_press`): delegates to `run(["press ..."], frame:)`
    /// with clamped hold duration (`0.2..10.0` s) and strict `screen.bound` stale-screen guard.
    func longPressAction(target: String?, x: Int?, y: Int?, seconds rawSeconds: Double?, frame: String?) throws -> [String: Any] {
        let secs = rawSeconds.map { min(max($0.isFinite ? $0 : 0.9, 0.2), 10.0) }
        let suffix = secs.map { String(format: " %.2f", $0) } ?? ""
        let line: String
        if let t = target?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty {
            line = "press \(t)\(suffix)"
        } else if let x, let y {
            line = "press \(x) \(y)\(suffix)"
        } else {
            throw ActError(why: "long_press needs target or x/y")
        }
        return try run([line], frame: frame)
    }

    /// Desktop-parity untruncated text/value readback (`POST /read_value`, matching `Snapshot(full_values=true)`):
    /// reads the full, non-truncated value/label of a target element (`#id`, label, `(x, y)`, or
    /// currently focused text field) from the live accessibility snapshot while failing closed
    /// on password/secure fields.
    func readValueAction(target rawTarget: String?, x: Int?, y: Int?, maxChars rawMax: Int?) throws -> [String: Any] {
        let start = Date()
        let maxChars = min(max(rawMax ?? 16_384, 1), 65_536)
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        screen.deliver(view)

        let element: Element
        let cleanTarget = rawTarget?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !cleanTarget.isEmpty {
            let resolved = try target(cleanTarget.split(separator: " ").map(String.init), in: view)
            if let found = resolved.element {
                element = found
            } else if let hit = view.elements
                .filter({ !$0.helper && $0.frame.contains(resolved.point) })
                .min(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }) {
                element = hit
            } else {
                throw ActError(why: "no readable element for \"\(cleanTarget)\"")
            }
        } else if let x, let y {
            let pt = CGPoint(x: x, y: y)
            try Self.within(view, [pt])
            guard let hit = view.elements
                .filter({ !$0.helper && $0.frame.contains(pt) })
                .min(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }) else {
                throw ActError(why: "no readable element at \(x),\(y)")
            }
            element = hit
        } else if let focused = view.focus {
            element = focused
        } else {
            throw ActError(why: "read_value needs target, x/y, or a focused text field")
        }

        if element.secure || element.kind == "securefield" {
            return [
                "ok": false,
                "stopped_reason": "secure_field_blocked",
                "failed": "read_value refused on secure/password field",
                "element_id": element.id,
                "kind": element.kind,
                "frame": view.frameID,
                "ms": ms(start, Date()),
            ]
        }

        var fullLabel = element.name
        var fullRawValue = element.value
        let app = XCUIApplication(bundleIdentifier: screen.aim ?? screen.frontBundle())
        if let root = try? app.snapshot() {
            var bestScore = Int.min
            var bestNode: (any XCUIElementSnapshot)?
            let targetNorm = Self.plain(element.name)
            func visit(_ node: any XCUIElementSnapshot) {
                if node.elementType != .secureTextField {
                    let f = node.frame
                    let centerDist = hypot(f.midX - element.center.x, f.midY - element.center.y)
                    let labelStr = node.label.isEmpty ? node.title : node.label
                    let normLabel = Self.plain(labelStr.replacingOccurrences(of: "\n", with: " "))
                    var score = 0
                    if centerDist <= 4 && abs(f.width - element.frame.width) <= 8 && abs(f.height - element.frame.height) <= 8 {
                        score += 100
                    } else if f.contains(element.center) && f.width <= element.frame.width * 1.4 + 12 && f.height <= element.frame.height * 1.4 + 12 {
                        score += 50
                    }
                    if !targetNorm.isEmpty && !normLabel.isEmpty {
                        if normLabel == targetNorm {
                            score += 80
                        } else if normLabel.hasPrefix(targetNorm) || targetNorm.hasPrefix(normLabel) {
                            score += 40
                        }
                    }
                    if score >= 80 && score > bestScore {
                        bestScore = score
                        bestNode = node
                    }
                }
                for child in node.children { visit(child) }
            }
            visit(root)
            if let matched = bestNode {
                let rawLab = matched.label.isEmpty ? matched.title : matched.label
                if rawLab.count > fullLabel.count {
                    fullLabel = rawLab
                }
                if let rawValObj = matched.value {
                    let rawVal = (rawValObj as? String) ?? "\(rawValObj)"
                    let placeholder = matched.placeholderValue ?? ""
                    if !rawVal.isEmpty && rawVal != placeholder && rawVal.count > fullRawValue.count {
                        fullRawValue = rawVal
                    }
                }
            }
        }

        let fullText = fullRawValue.isEmpty ? fullLabel : fullRawValue
        let truncated = fullText.count > maxChars
        let outText = truncated ? String(fullText.prefix(maxChars)) : fullText
        let outName = fullLabel.count > maxChars ? String(fullLabel.prefix(maxChars)) : fullLabel
        let outRawValue = fullRawValue.count > maxChars ? String(fullRawValue.prefix(maxChars)) : fullRawValue
        let r = element.frame
        return [
            "ok": true,
            "element_id": element.id,
            "kind": element.kind,
            "name": outName,
            "value": outText,
            "raw_value": outRawValue,
            "length": fullText.count,
            "truncated": truncated,
            "focused": element.focused,
            "rect": [Int(r.origin.x.rounded()), Int(r.origin.y.rounded()), Int(r.size.width.rounded()), Int(r.size.height.rounded())],
            "frame": view.frameID,
            "ms": ms(start, Date()),
        ]
    }

    /// Strict fail-closed reverse-DNS bundle identifier validator (`com.example.App`):
    /// pure ASCII `[A-Za-z0-9._-]`, length `3...128`, `>= 2` dot-separated segments,
    /// each segment starting/ending with alphanumeric; rejects spaces, slashes, `..`, schemes, control chars.
    static func isValidReverseDNSBundleID(_ raw: String) -> Bool {
        guard raw.count >= 3, raw.count <= 128 else { return false }
        guard raw.unicodeScalars.allSatisfy({ s in
            s.isASCII && (
                (s.value >= 0x30 && s.value <= 0x39)
                || (s.value >= 0x41 && s.value <= 0x5a)
                || (s.value >= 0x61 && s.value <= 0x7a)
                || s == "." || s == "-" || s == "_"
            )
        }) else { return false }
        let parts = raw.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count >= 2 else { return false }
        func isAlnum(_ ch: Character) -> Bool {
            guard let s = ch.unicodeScalars.first, ch.unicodeScalars.count == 1, s.isASCII else { return false }
            return (s.value >= 0x30 && s.value <= 0x39)
                || (s.value >= 0x41 && s.value <= 0x5a)
                || (s.value >= 0x61 && s.value <= 0x7a)
        }
        return parts.allSatisfy { seg in
            guard let first = seg.first, let last = seg.last else { return false }
            return isAlnum(first) && isAlnum(last)
        }
    }

    /// Frame-bound `home` navigation (`POST /home`), honoring 0 ms `stopRequested()`.
    func homeAction(frame: String?) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "action": "home",
                "stopped_reason": "stopped",
                "failed": "home: stopped",
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        clearMarks()
        screen.acted()
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "action": "home",
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        screen.keep(initial)
        screen.aim = nil
        Pill.say("working", "Going home")
        var note: String?
        var failed: String?
        var stoppedReason: String?
        do {
            note = try system("home")
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "home: stopped"
            }
        } catch let error as ActError {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "home: stopped"
            } else {
                stoppedReason = error.unchanged ? "unchanged" : "step_failed"
                failed = "home: \(error.why)"
            }
        }
        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.bundle != initial.bundle || after.lines != initial.lines
        var reply: [String: Any] = [
            "ok": failed == nil,
            "action": "home",
            "bundle": after.bundle,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "done": failed == nil ? ["home"] : [String](),
            "act_ms": ms(start, acted),
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if let note, !note.isEmpty { reply["notes"] = [note] }
        return reply
    }

    /// Frame-bound `edge_back` navigation (`POST /edge_back`): performs left-edge back swipe
    /// (with navigation back-button fallback via `system("back")`), honoring 0 ms `stopRequested()`,
    /// initial `frame` guard, and permission-alert check.
    func edgeBackAction(frame: String?) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "action": "edge_back",
                "stopped_reason": "stopped",
                "failed": "edge_back: stopped",
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        clearMarks()
        screen.acted()
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "action": "edge_back",
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "action": "edge_back",
                "stopped_reason": "permission_alert",
                "failed": "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop",
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        screen.keep(initial)
        Pill.say("working", "Going back")
        var note: String?
        var failed: String?
        var stoppedReason: String?
        do {
            note = try system("back")
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "edge_back: stopped"
            }
        } catch let error as ActError {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "edge_back: stopped"
            } else {
                stoppedReason = error.unchanged ? "unchanged" : "step_failed"
                failed = "edge_back: \(error.why)"
            }
        }
        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.bundle != initial.bundle || after.lines != initial.lines
        var reply: [String: Any] = [
            "ok": failed == nil,
            "action": "edge_back",
            "bundle": after.bundle,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "done": failed == nil ? ["edge_back"] : [String](),
            "act_ms": ms(start, acted),
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if let note, !note.isEmpty { reply["notes"] = [note] }
        return reply
    }

    /// Strict reverse-DNS-validated `open_app` (`POST /open_app`), honoring 0 ms `stopRequested()`
    /// and optional initial `frame` guard.
    func openAppAction(bundleID rawBundleID: String, frame: String?) throws -> [String: Any] {
        let start = Date()
        guard Self.isValidReverseDNSBundleID(rawBundleID) else {
            return [
                "ok": false,
                "action": "open_app",
                "stopped_reason": "invalid_bundle_id",
                "failed": "open_app rejected invalid reverse-DNS bundle_id",
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "action": "open_app",
                "stopped_reason": "stopped",
                "failed": "open_app: stopped",
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        clearMarks()
        screen.acted()
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "action": "open_app",
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        Pill.say("working", "Opening app")
        var failed: String?
        var stoppedReason: String?
        do {
            try open(rawBundleID)
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "open_app: stopped"
            }
        } catch let error as ActError {
            stoppedReason = stopRequested() ? "stopped" : "open_failed"
            failed = "open_app: \(error.why)"
        }
        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.bundle != initial.bundle || after.lines != initial.lines
        var reply: [String: Any] = [
            "ok": failed == nil,
            "action": "open_app",
            "requested_bundle": rawBundleID,
            "bundle": after.bundle,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "done": failed == nil ? ["open_app \(rawBundleID)"] : [String](),
            "act_ms": ms(start, acted),
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        return reply
    }

    /// Single-round-trip multi-field form fill (`POST /form_fill`): fills `1...12` labeled fields
    /// with per-field readback verification, 0 ms `stopRequested()`, strict initial `frame` guard,
    /// permission-alert check, and fail-closed `secure_field_blocked` on password fields.
    func formFillAction(fields: [[String: Any]], frame: String?) throws -> [String: Any] {
        guard !fields.isEmpty, fields.count <= 12 else {
            throw ActError(why: "form_fill needs between 1 and 12 fields")
        }
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "filled_count": 0,
                "total_fields": fields.count,
                "results": [[String: Any]](),
                "stopped_reason": "stopped",
                "failed": "form_fill: stopped",
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        clearMarks()
        screen.acted()
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "filled_count": 0,
                "total_fields": fields.count,
                "results": [[String: Any]](),
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "filled_count": 0,
                "total_fields": fields.count,
                "results": [[String: Any]](),
                "stopped_reason": "permission_alert",
                "failed": "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop",
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": ms(start, Date()),
            ]
        }

        // Pre-validate every field entry and fail closed immediately if any visible target is a password/secure field.
        struct FieldSpec {
            let label: String
            let value: String
            let clearFirst: Bool
        }
        var specs: [FieldSpec] = []
        specs.reserveCapacity(fields.count)
        for (idx, item) in fields.enumerated() {
            let rawLabel = (item["label"] as? String) ?? (item["target"] as? String) ?? ""
            let label = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !label.isEmpty else {
                throw ActError(why: "field \(idx + 1) missing non-empty label or target")
            }
            guard let rawVal = item["value"] as? String else {
                throw ActError(why: "field \(idx + 1) (\(label)) missing string value")
            }
            let clearFirst = item["clear"] as? Bool ?? true
            if let resolved = try? target(label.split(separator: " ").map(String.init), in: initial) {
                let candidate = resolved.element ?? initial.elements
                    .filter({ !$0.helper && $0.frame.contains(resolved.point) })
                    .min(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height })
                if let candidate, candidate.secure || candidate.kind == "securefield" {
                    return [
                        "ok": false,
                        "filled_count": 0,
                        "total_fields": fields.count,
                        "results": [[String: Any]](),
                        "stopped_reason": "secure_field_blocked",
                        "failed": "form_fill refused on secure/password field \"\(label.prefix(40))\"",
                        "frame": beforeFrame,
                        "before_frame": beforeFrame,
                        "changed": false,
                        "done": [String](),
                        "ms": ms(start, Date()),
                    ]
                }
            }
            specs.append(FieldSpec(label: label, value: unescape(rawVal), clearFirst: clearFirst))
        }

        screen.keep(initial)
        var results: [[String: Any]] = []
        var done: [String] = []
        var filledCount = 0
        var failed: String?
        var stoppedReason: String?

        for (idx, spec) in specs.enumerated() {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "field \(idx + 1) (\(spec.label)): stopped"
                break
            }
            do {
                let current = try screen.justRead() ?? screen.read()
                if let asked = Risk.permission(current.openings) {
                    stoppedReason = "permission_alert"
                    failed = "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop"
                    break
                }
                let resolved = try target(spec.label.split(separator: " ").map(String.init), in: current)
                guard let el = resolved.element ?? current.elements
                    .filter({ !$0.helper && $0.frame.contains(resolved.point) })
                    .min(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }) else {
                    throw ActError(why: "field \"\(spec.label)\" not found")
                }
                if el.secure || el.kind == "securefield" {
                    stoppedReason = "secure_field_blocked"
                    failed = "form_fill refused on secure/password field \"\(spec.label.prefix(40))\""
                    break
                }
                if spec.value.contains("\n") { try guardReturn() }

                Pill.say("working", "Filling \(String(spec.label.prefix(24)))")
                if !el.focused {
                    _ = try tap(["#\(el.id)"])
                    let focusDeadline = Date(timeIntervalSinceNow: 1.5)
                    var focusedView = try screen.read()
                    while focusedView.focus == nil && !focusedView.keyboard && Date() < focusDeadline && !stopRequested() {
                        wait(Self.poll)
                        focusedView = try screen.read()
                    }
                    screen.keep(focusedView)
                }
                if stopRequested() {
                    stoppedReason = "stopped"
                    failed = "field \(idx + 1) (\(spec.label)): stopped"
                    break
                }
                if spec.value.isEmpty {
                    _ = try clearField()
                } else {
                    _ = try typeReplacing(spec.value, clearFirst: spec.clearFirst)
                }
                screen.acted()
                let verifyView = try screen.read()
                screen.keep(verifyView)
                let updated = verifyView.focus
                    ?? verifyView.elements.first(where: { $0.id == el.id })
                    ?? verifyView.elements.first(where: { !$0.helper && $0.name == el.name && $0.kind == el.kind })
                let actual = updated?.value ?? ""
                let verified: Bool
                if spec.value.isEmpty {
                    verified = actual.isEmpty
                } else if spec.clearFirst {
                    verified = actual == spec.value || actual.contains(spec.value)
                } else {
                    verified = actual.contains(spec.value)
                }
                results.append([
                    "label": spec.label,
                    "element_id": updated?.id ?? el.id,
                    "verified": verified,
                    "readback_len": actual.count,
                    "readback": String(actual.prefix(160)),
                ])
                if !verified {
                    stoppedReason = "readback_mismatch"
                    failed = "field \(idx + 1) (\(spec.label)): readback mismatch"
                    break
                }
                filledCount += 1
                done.append("fill \(spec.label)")
            } catch let error as ActError {
                stoppedReason = stoppedReason ?? (stopRequested() ? "stopped" : "step_failed")
                failed = "field \(idx + 1) (\(spec.label)): \(error.why)"
                break
            } catch {
                stoppedReason = stoppedReason ?? "step_failed"
                failed = "field \(idx + 1) (\(spec.label)): \(error.localizedDescription)"
                break
            }
        }

        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        var reply: [String: Any] = [
            "ok": failed == nil,
            "filled_count": filledCount,
            "total_fields": specs.count,
            "results": results,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "delta_frame": after.deltaID,
            "changed": changed,
            "done": done,
            "act_ms": ms(start, acted),
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        return reply
    }

    /// Token-efficient semantic screen delta (`POST /screen_delta`): returns only added, changed,
    /// and removed controls since `since_frame`, cutting iPhone-control LLM tokens 60-85% while
    /// falling back cleanly to full screen on unknown baseline or major app/page transitions.
    func screenDeltaAction(sinceFrame rawSince: String, maxLines rawMax: Int?) throws -> [String: Any] {
        let cleanSince = rawSince.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanSince.isEmpty else {
            throw ActError(why: "screen_delta needs non-empty since_frame")
        }
        let maxLines = min(max(rawMax ?? 80, 10), 200)
        let start = Date()
        screen.acted()
        let after = try screen.read()
        let before = screen.deltaSnapshots[cleanSince] ?? screen.seen[cleanSince]
        screen.keep(after)
        screen.deliver(after)
        screen.recordDeltaBaseline(after)

        let fullOutline = after.text
        let fullBytes = max(1, fullOutline.utf8.count)

        guard let before else {
            return [
                "ok": true,
                "mode": "full",
                "fallback_reason": "unknown_since_frame",
                "since_frame": cleanSince,
                "frame": after.frameID,
                "delta_frame": after.deltaID,
                "unchanged": false,
                "window": after.header,
                "outline": fullOutline,
                "full_bytes": fullBytes,
                "delta_bytes": fullBytes,
                "token_savings_pct": 0,
                "ms": ms(start, Date()),
            ]
        }

        if before.bundle != after.bundle {
            return [
                "ok": true,
                "mode": "full",
                "fallback_reason": "app_switched",
                "since_frame": cleanSince,
                "frame": after.frameID,
                "delta_frame": after.deltaID,
                "unchanged": false,
                "window": after.header,
                "outline": fullOutline,
                "full_bytes": fullBytes,
                "delta_bytes": fullBytes,
                "token_savings_pct": 0,
                "ms": ms(start, Date()),
            ]
        }

        func semanticSig(_ el: Element) -> String {
            let key = View.frameKey(kind: el.kind, name: el.name)
            let val = el.secure ? "<secure>" : el.value
            return "\(key)|\(val)|\(el.focused ? 1 : 0)"
        }

        let beforeElems = before.elements.filter { !$0.helper }
        let afterElems = after.elements.filter { !$0.helper }

        if before.heading == after.heading && beforeElems.map(semanticSig) == afterElems.map(semanticSig) {
            let summary = "Unchanged: \(after.header)"
            let deltaBytes = summary.utf8.count
            let savings = max(0, min(99, Int(((Double(fullBytes - deltaBytes) / Double(fullBytes)) * 100.0).rounded())))
            return [
                "ok": true,
                "mode": "unchanged",
                "since_frame": cleanSince,
                "frame": after.frameID,
                "delta_frame": after.deltaID,
                "unchanged": true,
                "window": after.header,
                "added": [String](),
                "changed_items": [[String: Any]](),
                "removed": [String](),
                "delta_text": summary,
                "full_bytes": fullBytes,
                "delta_bytes": deltaBytes,
                "token_savings_pct": savings,
                "ms": ms(start, Date()),
            ]
        }

        var beforeByIdentity: [String: Element] = [:]
        for el in beforeElems {
            let key = "\(View.frameKey(kind: el.kind, name: el.name))#\(el.id)"
            beforeByIdentity[key] = el
            let fallbackKey = View.frameKey(kind: el.kind, name: el.name)
            if beforeByIdentity[fallbackKey] == nil {
                beforeByIdentity[fallbackKey] = el
            }
        }
        var afterKeys: Set<String> = []
        var added: [String] = []
        var changedItems: [[String: Any]] = []

        for el in afterElems {
            let exactKey = "\(View.frameKey(kind: el.kind, name: el.name))#\(el.id)"
            let fallbackKey = View.frameKey(kind: el.kind, name: el.name)
            afterKeys.insert(fallbackKey)
            if let prev = beforeByIdentity[exactKey] ?? beforeByIdentity[fallbackKey] {
                if semanticSig(prev) != semanticSig(el) {
                    var entry: [String: Any] = [
                        "id": el.id,
                        "kind": el.kind,
                        "name": String(el.name.prefix(80)),
                        "focused": el.focused,
                        "line": el.secure ? "(\(Int(el.center.x)),\(Int(el.center.y))) \(el.kind) \"\(el.name.prefix(60))\"  [id:\(el.id)]" : el.line,
                    ]
                    if !el.secure {
                        entry["old_value"] = String(prev.value.prefix(80))
                        entry["new_value"] = String(el.value.prefix(120))
                    }
                    if changedItems.count < maxLines {
                        changedItems.append(entry)
                    }
                }
            } else if added.count < maxLines {
                added.append(el.secure ? "(\(Int(el.center.x)),\(Int(el.center.y))) \(el.kind) \"\(el.name.prefix(60))\"  [id:\(el.id)]" : el.line)
            }
        }

        var removed: [String] = []
        for el in beforeElems {
            let fallbackKey = View.frameKey(kind: el.kind, name: el.name)
            if !afterKeys.contains(fallbackKey) && removed.count < maxLines {
                removed.append("\(el.kind) \"\(el.name.prefix(40))\"")
            }
        }

        // Major transition check: heading changed AND >50% of controls churned -> fall back to full outline.
        let churnCount = added.count + removed.count
        let majorTransition = before.heading != after.heading && churnCount * 2 > max(1, afterElems.count)
        if majorTransition {
            return [
                "ok": true,
                "mode": "full",
                "fallback_reason": "major_transition",
                "since_frame": cleanSince,
                "frame": after.frameID,
                "delta_frame": after.deltaID,
                "unchanged": false,
                "window": after.header,
                "outline": fullOutline,
                "full_bytes": fullBytes,
                "delta_bytes": fullBytes,
                "token_savings_pct": 0,
                "ms": ms(start, Date()),
            ]
        }

        var textParts: [String] = ["Delta: \(before.frameID) -> \(after.frameID) | \(after.header)"]
        if !added.isEmpty {
            textParts.append("Added (\(added.count)):")
            textParts.append(contentsOf: added)
        }
        if !changedItems.isEmpty {
            textParts.append("Changed (\(changedItems.count)):")
            for item in changedItems {
                if let line = item["line"] as? String {
                    textParts.append(line)
                }
            }
        }
        if !removed.isEmpty {
            textParts.append("Removed (\(removed.count)): \(removed.joined(separator: "; "))")
        }
        let deltaText = textParts.joined(separator: "\n")
        let deltaBytes = deltaText.utf8.count
        if deltaBytes * 10 > fullBytes * 8 {
            return [
                "ok": true,
                "mode": "full",
                "fallback_reason": "delta_too_large",
                "since_frame": cleanSince,
                "frame": after.frameID,
                "delta_frame": after.deltaID,
                "unchanged": false,
                "window": after.header,
                "outline": fullOutline,
                "full_bytes": fullBytes,
                "delta_bytes": fullBytes,
                "token_savings_pct": 0,
                "ms": ms(start, Date()),
            ]
        }
        let savings = max(0, min(99, Int(((Double(fullBytes - deltaBytes) / Double(fullBytes)) * 100.0).rounded())))
        return [
            "ok": true,
            "mode": "delta",
            "since_frame": cleanSince,
            "frame": after.frameID,
            "delta_frame": after.deltaID,
            "unchanged": false,
            "window": after.header,
            "added": added,
            "changed_items": changedItems,
            "removed": removed,
            "delta_text": deltaText,
            "full_bytes": fullBytes,
            "delta_bytes": deltaBytes,
            "token_savings_pct": savings,
            "ms": ms(start, Date()),
        ]
    }

    /// Region-crop PNG screenshot (`POST /crop_png`) for targeted visual verification with
    /// two-layer fail-closed secure-field protection: refuses direct secure-field targets and
    /// masks every intersecting password/secure rect with opaque dark ink prior to PNG encoding.
    func cropPngAction(
        target rawTarget: String?,
        x: Int?,
        y: Int?,
        width: Int?,
        height: Int?,
        padding rawPadding: Int?,
        frame: String? = nil
    ) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "crop_png: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        let beforeFrame = view.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "crop_png: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }

        let padding = CGFloat(min(max(rawPadding ?? 8, 0), 80))
        let requestedRect: CGRect
        if let cleanTarget = rawTarget?.trimmingCharacters(in: .whitespacesAndNewlines), !cleanTarget.isEmpty {
            let words = cleanTarget.split(separator: " ").map(String.init)
            let resolved = try target(words, in: view)
            if let el = resolved.element {
                if el.secure || el.kind == "securefield" {
                    return [
                        "ok": false,
                        "stopped_reason": "secure_field_blocked",
                        "failed": "crop_png refused on secure/password field",
                        "element_id": el.id,
                        "frame": beforeFrame,
                        "ms": ms(start, Date()),
                    ]
                }
                requestedRect = el.frame.insetBy(dx: -padding, dy: -padding)
            } else {
                let boxW = CGFloat(max(1, width ?? 120))
                let boxH = CGFloat(max(1, height ?? 120))
                requestedRect = CGRect(
                    x: resolved.point.x - boxW / 2 - padding,
                    y: resolved.point.y - boxH / 2 - padding,
                    width: boxW + padding * 2,
                    height: boxH + padding * 2
                )
            }
        } else if let x, let y, let width, let height, width > 0, height > 0 {
            requestedRect = CGRect(x: CGFloat(x), y: CGFloat(y), width: CGFloat(width), height: CGFloat(height))
        } else {
            throw ActError(why: "crop_png needs target or region [x, y, width, height] with positive width and height")
        }

        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "crop_png: stopped",
                "frame": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let image = withoutCard { screen.litScreen().screenshot().image }
        let bounds = CGRect(origin: .zero, size: view.size).intersection(CGRect(origin: .zero, size: image.size))
        let clipped = requestedRect.intersection(bounds).integral
        guard !clipped.isEmpty, clipped.width >= 1, clipped.height >= 1 else {
            throw ActError(why: "crop_png region is outside the screen (\(Int(bounds.width))x\(Int(bounds.height)))")
        }

        // Fail-closed Layer 2: mask every intersecting secure/password field before PNG encoding.
        let secureRects = view.elements
            .filter { $0.secure || $0.kind == "securefield" }
            .map { $0.frame.insetBy(dx: -2, dy: -2).intersection(clipped) }
            .filter { !$0.isEmpty }

        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let pngData = UIGraphicsImageRenderer(size: clipped.size, format: format).pngData { ctx in
            image.draw(in: CGRect(
                x: -clipped.minX,
                y: -clipped.minY,
                width: image.size.width,
                height: image.size.height
            ))
            if !secureRects.isEmpty {
                ctx.cgContext.setFillColor(UIColor(red: 0.059, green: 0.062, blue: 0.102, alpha: 1.0).cgColor)
                for maskRect in secureRects {
                    let local = CGRect(
                        x: maskRect.minX - clipped.minX,
                        y: maskRect.minY - clipped.minY,
                        width: maskRect.width,
                        height: maskRect.height
                    )
                    ctx.cgContext.fill(local)
                }
            }
        }
        guard !pngData.isEmpty else {
            throw ActError(why: "crop_png failed to encode PNG image")
        }
        return [
            "ok": true,
            "mime": "image/png",
            "image_png_base64": pngData.base64EncodedString(),
            "bytes": pngData.count,
            "width": Int(clipped.width),
            "height": Int(clipped.height),
            "rect": [Int(clipped.minX), Int(clipped.minY), Int(clipped.width), Int(clipped.height)],
            "masked_secure_fields": secureRects.count,
            "frame": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Fail-closed secret & token redactor shared by `clipboard_get` and `clipboard_set`.
    /// Scrubs PEM private key headers/blocks, Bearer tokens, word-bounded `sk-` API keys,
    /// GitHub PATs (`ghp_`/`gho_`/`github_pat_`), AWS access keys (`AKIA`/`ASIA`), Google
    /// (`ya29.`/`AIzaSy`), Slack (`xox*`), and `oauth_client_secret` without false-flagging
    /// ordinary words like `task-123`.
    static func redactClipboardSecrets(_ raw: String) -> (text: String, redactedCount: Int) {
        guard !raw.isEmpty else { return ("", 0) }
        let rules: [(pattern: String, replacement: String)] = [
            ("(?is)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\\s\\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)", "[redacted-pem]"),
            ("(?i)\\bBearer\\s+[A-Za-z0-9._~+/=-]{6,}", "Bearer [redacted]"),
            ("(?i)(?<![A-Za-z0-9_])sk-[A-Za-z0-9_-]{6,}", "[redacted]"),
            ("\\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{10,}|\\bgithub_pat_[A-Za-z0-9_]{12,}", "[redacted]"),
            ("\\b(?:AKIA|ASIA)[0-9A-Z]{16}\\b", "[redacted]"),
            ("\\bya29\\.[A-Za-z0-9._-]{8,}|\\bAIzaSy[A-Za-z0-9_-]{10,}|\\bxox[bpoas]-[A-Za-z0-9-]{8,}|(?i)oauth_client_secret\\s*[:=]\\s*\\S+", "[redacted]"),
        ]
        var text = raw
        var total = 0
        for rule in rules {
            guard let regex = try? NSRegularExpression(pattern: rule.pattern, options: []) else { continue }
            let range = NSRange(text.startIndex..., in: text)
            let hits = regex.numberOfMatches(in: text, options: [], range: range)
            if hits > 0 {
                total += hits
                text = regex.stringByReplacingMatches(in: text, options: [], range: range, withTemplate: rule.replacement)
            }
        }
        return (text, total)
    }

    static func containsClipboardSecret(_ raw: String) -> Bool {
        redactClipboardSecrets(raw).redactedCount > 0
    }

    /// Bounded desktop-parity clipboard read (`POST /clipboard_get`) with fail-closed
    /// secure-field refusal and automatic secret/token redaction before truncation.
    func clipboardGetAction(maxChars rawMax: Int?, frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "clipboard_get: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        let beforeFrame = view.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "clipboard_get: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let focused = view.focus, focused.secure || focused.kind == "securefield" {
            return [
                "ok": false,
                "stopped_reason": "secure_field_blocked",
                "failed": "clipboard_get refused while a secure/password field is focused",
                "element_id": focused.id,
                "frame": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }
        let maxChars = min(max(rawMax ?? 4_096, 1), 16_384)
        let pb = UIPasteboard.general
        let maybeString = pb.string
        if maybeString == nil && pb.hasStrings {
            return [
                "ok": false,
                "stopped_reason": "paste_unauthorized",
                "failed": "clipboard_get blocked by iOS background paste authorization from another app",
                "frame": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }
        let raw = maybeString ?? ""
        let scrubbed = Self.redactClipboardSecrets(raw)
        let truncated = scrubbed.text.count > maxChars
        let outText = truncated ? String(scrubbed.text.prefix(maxChars)) : scrubbed.text
        return [
            "ok": true,
            "text": outText,
            "length": outText.count,
            "total_length": scrubbed.text.count,
            "truncated": truncated,
            "empty": raw.isEmpty,
            "redacted": scrubbed.redactedCount > 0,
            "redacted_count": scrubbed.redactedCount,
            "frame": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Bounded desktop-parity non-secret clipboard write (`POST /clipboard_set`) with
    /// fail-closed secret refusal and exact readback verification.
    func clipboardSetAction(text: String, frame: String? = nil) throws -> [String: Any] {
        guard !text.isEmpty, text.count <= 16_384 else {
            throw ActError(why: "clipboard_set text must be between 1 and 16384 characters")
        }
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "clipboard_set: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        let beforeFrame = view.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "clipboard_set: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if Self.containsClipboardSecret(text) {
            return [
                "ok": false,
                "stopped_reason": "secret_rejected",
                "failed": "clipboard_set refused raw secret or token",
                "frame": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }
        UIPasteboard.general.string = text
        let readback = UIPasteboard.general.string ?? ""
        guard readback == text else {
            return [
                "ok": false,
                "stopped_reason": "readback_mismatch",
                "failed": "clipboard_set readback did not match written text",
                "frame": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }
        return [
            "ok": true,
            "length": text.count,
            "verified": true,
            "frame": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Desktop-parity focused key-action executor (`POST /press_keys`):
    /// `select_all`, `copy`, `paste`, `cut`, `undo`, `redo`, `return`, `tab`, `escape`, `backspace`.
    /// Blocks `copy`/`paste`/`cut` on `isSecureTextEntry` fail-closed, respects `guardReturn()`,
    /// stale-frame guard, permission alerts, and `0 ms` `stopRequested()`.
    func pressKeysAction(keys rawKeys: [String], frame: String? = nil) throws -> [String: Any] {
        let allowed: Set<String> = [
            "select_all", "copy", "paste", "cut", "undo", "redo",
            "return", "tab", "escape", "backspace",
        ]
        guard !rawKeys.isEmpty, rawKeys.count <= 8 else {
            throw ActError(why: "press_keys needs between 1 and 8 key actions")
        }
        let normalized: [String] = try rawKeys.map { raw in
            let k = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard allowed.contains(k) else {
                throw ActError(why: "press_keys does not support key action \"\(raw)\"")
            }
            return k
        }
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "executed": [String](),
                "count": 0,
                "stopped_reason": "stopped",
                "failed": "press_keys: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let initial = try screen.read()
        screen.keep(initial)
        let beforeFrame = initial.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "executed": [String](),
                "count": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "press_keys: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "executed": [String](),
                "count": 0,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }

        let focusRequired: Set<String> = ["select_all", "copy", "paste", "cut", "undo", "redo"]
        let secureBlocked: Set<String> = ["copy", "paste", "cut"]
        var executed: [String] = []
        var stoppedReason: String?
        var failed: String?

        for action in normalized {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "press_keys: stopped before \(action)"
                break
            }
            let view = try screen.justRead() ?? screen.read()
            if secureBlocked.contains(action), let f = view.focus, f.secure || f.kind == "securefield" {
                stoppedReason = "secure_field_blocked"
                failed = "press_keys refused \(action) on secure/password field"
                break
            }
            if focusRequired.contains(action), view.focus == nil, !view.keyboard {
                stoppedReason = "no_focus"
                failed = "press_keys \(action) requires a focused text input"
                break
            }
            do {
                let why: String?
                let cmdMod = UInt(XCUIElement.KeyModifierFlags.command.rawValue)
                let cmdShiftMod = UInt(XCUIElement.KeyModifierFlags([.command, .shift]).rawValue)
                switch action {
                case "select_all":
                    why = HandsPrivate.key("a", modifiers: cmdMod, display: view.display, orientation: view.orientation)
                case "copy":
                    why = HandsPrivate.key("c", modifiers: cmdMod, display: view.display, orientation: view.orientation)
                case "paste":
                    why = HandsPrivate.key("v", modifiers: cmdMod, display: view.display, orientation: view.orientation)
                case "cut":
                    why = HandsPrivate.key("x", modifiers: cmdMod, display: view.display, orientation: view.orientation)
                case "undo":
                    why = HandsPrivate.key("z", modifiers: cmdMod, display: view.display, orientation: view.orientation)
                case "redo":
                    why = HandsPrivate.key("z", modifiers: cmdShiftMod, display: view.display, orientation: view.orientation)
                case "return":
                    try guardReturn()
                    why = HandsPrivate.type(XCUIKeyboardKey.return.rawValue, speed: 60, display: view.display, orientation: view.orientation)
                case "tab":
                    why = HandsPrivate.type(XCUIKeyboardKey.tab.rawValue, speed: 60, display: view.display, orientation: view.orientation)
                case "escape":
                    why = HandsPrivate.key(XCUIKeyboardKey.escape.rawValue, modifiers: 0, display: view.display, orientation: view.orientation)
                case "backspace":
                    why = HandsPrivate.type(XCUIKeyboardKey.delete.rawValue, speed: 60, display: view.display, orientation: view.orientation)
                default:
                    why = "unsupported key action \(action)"
                }
                if let why {
                    stoppedReason = "key_failed"
                    failed = "press_keys \(action): \(why)"
                    break
                }
                executed.append(action)
                screen.acted()
                wait(0.08)
            } catch let error as ActError {
                stoppedReason = stopRequested() ? "stopped" : "step_failed"
                failed = "press_keys \(action): \(error.why)"
                break
            }
        }

        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        var reply: [String: Any] = [
            "ok": failed == nil,
            "executed": executed,
            "count": executed.count,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "done": executed.map { "key \($0)" },
            "now": describeNow(before: initial, after: after, ms: ms(acted, max(acted, after.at))),
            "ms": ms(start, Date()),
        ]
        if let f = after.focus, !f.secure {
            reply["focus_value_len"] = f.value.count
        }
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        return reply
    }

    private func composer(_ view: View) -> String? {
        view.elements.first { $0.kind == "button" && ($0.name.lowercased().hasPrefix("new ") || $0.name.lowercased() == "compose") }?.name
    }

    /// Clears the focused text field reliably: tries an inline Clear button first,
    /// then falls back to Cmd+A + Delete (with one retry) and strictly verifies `focused.value.isEmpty`.
    private func clearField() throws -> String? {
        let view = try screen.justRead() ?? screen.read()
        guard let field = view.focus else {
            throw ActError(why: "no text field has the keyboard; tap a text field first")
        }
        if field.value.isEmpty {
            sameAsBefore = true
            return "the field was already empty"
        }
        if let clearBtn = view.elements.first(where: {
            $0.kind == "button"
                && ["clear text", "clear"].contains($0.name.lowercased())
                && field.frame.insetBy(dx: -8, dy: -8).contains($0.center)
        }) {
            _ = try? tap(["#\(clearBtn.id)"])
            let after = try screen.read()
            if after.focus?.value.isEmpty == true {
                screen.keep(after)
                return nil
            }
        }
        var lastShown = field.value
        for attempt in 0..<2 {
            let currentView = attempt == 0 ? view : (try screen.read())
            if let why = HandsPrivate.key("a", modifiers: UInt(XCUIElement.KeyModifierFlags.command.rawValue),
                                          display: currentView.display, orientation: currentView.orientation) {
                throw ActError(why: why)
            }
            wait(0.06)
            if let why = HandsPrivate.type(XCUIKeyboardKey.delete.rawValue, speed: 60, display: currentView.display, orientation: currentView.orientation) {
                throw ActError(why: why)
            }
            let deadline = Date(timeIntervalSinceNow: 0.8)
            repeat {
                wait(Self.poll)
                let now = try screen.read()
                guard let focused = now.focus else {
                    screen.keep(now)
                    return nil
                }
                lastShown = focused.value
                if focused.value.isEmpty {
                    screen.keep(now)
                    return nil
                }
            } while Date() < deadline
        }
        throw ActError(
            why: "the field did not clear; still reads \"\(lastShown.prefix(120))\"",
            unchanged: lastShown == field.value
        )
    }

    private func key(_ combo: String) throws -> String? {
        let parts = combo.lowercased().split(separator: "+").map(String.init)
        guard let name = parts.last else { throw ActError(why: "key needs a name") }
        var modifiers: XCUIElement.KeyModifierFlags = []
        for part in parts.dropLast() {
            switch part {
            case "cmd", "command", "win": modifiers.insert(.command)
            case "shift": modifiers.insert(.shift)
            case "ctrl", "control": modifiers.insert(.control)
            case "alt", "option": modifiers.insert(.option)
            default: throw ActError(why: "unknown modifier \(part)")
            }
        }
        if modifiers.isEmpty {
            switch name {
            case "home", "switcher": return try system(name)
            case "lock": _ = HandsPrivate.lock(); return nil
            case "action":
                guard XCUIDevice.shared.hasHardwareButton(.action) else { throw ActError(why: "this phone has no Action button") }
                XCUIDevice.shared.press(.action); return nil
            default: break
            }
        }
        let special: [String: XCUIKeyboardKey] = [
            "return": .return, "enter": .return, "delete": .delete, "backspace": .delete, "escape": .escape,
            "esc": .escape, "tab": .tab, "space": .space, "up": .upArrow, "down": .downArrow,
            "left": .leftArrow, "right": .rightArrow,
        ]
        guard let key = special[name]?.rawValue ?? (name.count == 1 ? name : nil) else {
            throw ActError(why: "unknown key \(name)")
        }
        if ["return", "enter"].contains(name) { try guardReturn() }
        let view = try screen.read()
        // Select all on a list picks every item, and a delete after it removes them.
        if name == "a", modifiers.contains(.command), view.focus == nil, !view.keyboard {
            throw ActError(why: "select all needs a text field with the cursor; nothing was done")
        }
        // Keys that are also characters go in as text: the on-screen keyboard ignores them as key presses.
        let text = modifiers.isEmpty && !["escape", "esc", "up", "down", "left", "right"].contains(name)
        let why = text
            ? HandsPrivate.type(key, speed: 60, display: view.display, orientation: view.orientation)
            : HandsPrivate.key(key, modifiers: UInt(modifiers.rawValue), display: view.display, orientation: view.orientation)
        if let why { throw ActError(why: why) }
        // Deleting has a result that can be read back.
        if !text, modifiers.isEmpty { return "sent; nothing on screen confirms this key" }
        guard ["delete", "backspace"].contains(name), let field = view.focus, !field.secure, !field.value.isEmpty else { return nil }
        let deadline = Date(timeIntervalSinceNow: 1.5)
        repeat {
            wait(Self.poll)
            if try screen.read().focus?.value != field.value { return nil }
        } while Date() < deadline
        throw ActError(why: "the field did not change", unchanged: true)
    }

    /// Puts an app beside the one in front the way a person does on the unfolded screen: a long
    /// press on the first one's icon, "Open in Split View", and the second opens into the free half.
    /// It is only done when the system then shows both.
    func beside(_ bundle: String) throws -> String? {
        guard bundle.contains("."), !bundle.contains(" ") else { throw ActError(why: "no app known by \"\(bundle)\"; give its bundle id") }
        var view = try screen.read()
        guard view.unfolded else {
            throw ActError(why: "two apps side by side needs an unfolded screen; this one is \(Int(view.size.width))x\(Int(view.size.height)). Ask the owner to unfold the phone, or switch between the apps")
        }
        if view.halves.isEmpty {
            let first = view.bundle
            guard first != Screen.springboard, first != bundle else { throw ActError(why: "open the other app first, then `beside` this one") }
            let name = XCUIApplication(bundleIdentifier: first).label
            _ = try system("home")
            screen.acted()
            // Its icon may be on another page. The dock shows on every one.
            var held = false
            for turn in [nil, "right", "right", "left", "left", "left"] as [String?] {
                if let turn { _ = try swipe([turn]) }
                do { try iconMenu(name.split(separator: " ").map(String.init)); held = true } catch { continue }
                break
            }
            guard held else { throw ActError(why: "no icon for \(name) on the Home Screen") }
            do { _ = try tap(["Open", "in", "Split", "View"]) }
            catch {
                _ = try system("home")
                throw ActError(why: "holding \(name)'s icon offered no \"Open in Split View\"; this app may not allow it")
            }
        }
        XCUIApplication(bundleIdentifier: bundle).activate()
        screen.aim = bundle
        let asked = Date()
        repeat {
            wait(0.3)
            screen.acted()
            view = try screen.read()
        } while !view.halves.contains { $0.bundle == bundle } && -asked.timeIntervalSinceNow < 4
        guard view.halves.count == 2, view.halves.contains(where: { $0.bundle == bundle }) else {
            throw ActError(why: "the two apps did not end up side by side; this app may not allow it")
        }
        return "side by side now, checked: \(view.halves[0].name) left, \(view.halves[1].name) right"
    }

    /// A bundle id or a URL. The Mac side turns app names into bundle ids.
    func open(_ what: String) throws {
        guard !what.isEmpty else { throw ActError(why: "open needs a bundle id or a URL") }
        if what.contains("://") {
            // "open URL in Safari" is how a model says it; those words are not part of the address.
            var address = what
            if let cut = what.range(of: " in ", options: .backwards), !what[..<cut.lowerBound].contains(" ") {
                address = String(what[..<cut.lowerBound])
            }
            guard let url = URL(string: address) else { throw ActError(why: "not a URL") }
            let before = screen.frontBundle()
            XCUIDevice.shared.system.open(url)
            // The app that takes it comes forward a moment later. Read before then and the old
            // app is what gets described.
            let asked = Date()
            if !(before == "com.apple.mobilesafari" && url.scheme?.hasPrefix("http") == true) {
                while screen.shows(before), -asked.timeIntervalSinceNow < 3 { usleep(30_000) }
            }
            // A browser just launched has its own buttons well before the page, and that looks settled.
            let web = url.scheme?.hasPrefix("http") == true
            while let view = try? screen.read(), web ? !view.page : view.elements.isEmpty,
                  -asked.timeIntervalSinceNow < 6 { wait(Self.poll) }
            return
        }
        guard what.contains("."), !what.contains(" ") else { throw ActError(why: "no app known by \"\(what)\"; give its bundle id") }
        let app = XCUIApplication(bundleIdentifier: what)
        app.activate()
        if let issue = issues.first { throw ActError(why: issue) }
        guard app.wait(for: .runningForeground, timeout: 5) else { throw ActError(why: "\(what) did not come to the front") }
        // Launched is not yet on screen: while its icon is still zooming open, a read finds
        // whatever was there before. An alert would hold it there, so that ends the wait.
        let asked = Date()
        var looked = false
        while !screen.shows(what), -asked.timeIntervalSinceNow < 4 {
            if !looked, -asked.timeIntervalSinceNow > 1.5 {
                looked = true
                if screen.alertUp { break }
            }
            usleep(30_000)
        }
        // Beside another app, the one in front is still the left one. Read the one just opened.
        if screen.last?.halves.isEmpty == false { screen.aim = what }
    }
}
