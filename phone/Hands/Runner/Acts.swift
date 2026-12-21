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
    func run(_ lines: [String], frame: String? = nil, recordReel: Bool = false) throws -> [String: Any] {
        let start = Date()
        let lines = Self.joined(lines)
        // A batch that only draws adds to what is already drawn.
        if !lines.allSatisfy(Self.keepsMarks) { clearMarks() }
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()), record: recordReel)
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
                if before2 == nil {
                    let pre = try underMarks ?? screen.read()
                    screen.keep(pre)
                    before2 = pre
                }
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

    /// Read until screen is still and layout agrees. Early-exits on a single AX read when
    /// `still()` already converged and the hierarchy changed from `before`.
    func settled(since: Date, before: View?) throws -> View {
        // Reading in the middle of a transition is slow and soon out of date.
        let converged = still(within: 0.26, every: 0.08)
        var previous = try screen.read()
        let firstChanged = before.map { $0.lines != previous.lines || $0.bundle != previous.bundle } ?? true
        if converged, firstChanged {
            screen.keep(previous)
            return previous
        }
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
        screen.keep(previous)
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
    func guardReturn() throws {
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

    /// Multi-step on-device phone macro executor (`POST /batch`, `1..=16` steps).
    /// Supports safe sub-verbs (`tap`, `type`, `press_keys`, `wait_for`, `scroll`, `swipe`,
    /// `read_value`, `assert_screen`, `screen_delta`, `home`, `edge_back`, plus legacy `wait`/`key`/`expect`/`gone`),
    /// blocks recursive `batch` & unknown verbs pre-flight, checks `0 ms` `stopRequested()` + `permission_alert`
    /// before EVERY step, halts fail-closed on `secure_field_blocked` or step failure, and returns per-step results + `frame_id`.
    func runBatch(steps: [[String: Any]], frame: String? = nil, stopOnDrift: Bool = true, recordReel: Bool = false) throws -> [String: Any] {
        guard !steps.isEmpty, steps.count <= 16 else {
            throw ActError(why: "batch needs between 1 and 16 steps")
        }
        let allowedOps: Set<String> = [
            "tap", "type", "press_keys", "wait_for", "scroll", "swipe",
            "read_value", "assert_screen", "screen_delta", "home", "edge_back",
            "wait", "key", "expect", "gone",
        ]
        // Pre-flight validation before step 1: strictly block recursive `batch` & unknown verbs.
        for (idx, step) in steps.enumerated() {
            guard let rawOp = step["op"] as? String else {
                return [
                    "ok": false,
                    "completed_steps": 0,
                    "total_steps": steps.count,
                    "stopped_reason": "invalid_step",
                    "failed": "step \(idx + 1): missing op",
                    "step_results": [[String: Any]](),
                    "done": [String](),
                ]
            }
            let op = rawOp.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if op == "batch" {
                return [
                    "ok": false,
                    "completed_steps": 0,
                    "total_steps": steps.count,
                    "stopped_reason": "recursive_batch_blocked",
                    "failed": "step \(idx + 1): recursive batch is forbidden",
                    "step_results": [[String: Any]](),
                    "done": [String](),
                ]
            }
            guard allowedOps.contains(op) else {
                return [
                    "ok": false,
                    "completed_steps": 0,
                    "total_steps": steps.count,
                    "stopped_reason": "invalid_step",
                    "failed": "step \(idx + 1): unsupported batch op \"\(op)\"",
                    "step_results": [[String: Any]](),
                    "done": [String](),
                ]
            }
        }
        let start = Date()
        clearMarks()
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()), record: recordReel)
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
                "frame_id": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "step_results": [[String: Any]](),
                "done": [String](),
                "act_ms": 0,
                "ms": ms(start, Date()),
            ]
        }

        var done: [String] = []
        var notes: [String] = gone ? ["the owner had closed the card"] : []
        var stepFrames: [String] = []
        var stepResults: [[String: Any]] = []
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
            let op = (step["op"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let preView = try screen.justRead() ?? screen.read()
            if let asked = Risk.permission(preView.openings) {
                stoppedReason = "permission_alert"
                failed = "step \(index + 1) (\(op)): permission alert open: \(asked.prefix(90))"
                stepResults.append(["step_index": index, "op": op, "ok": false, "stopped_reason": "permission_alert", "frame_id": preView.frameID])
                break
            }
            if let expectedFrame = step["expected_frame"] as? String, !expectedFrame.isEmpty {
                if preView.frameID != expectedFrame {
                    stoppedReason = "stale"
                    failed = "step \(index + 1) (\(op)): stale frame \(preView.frameID) != \(expectedFrame)"
                    stepResults.append(["step_index": index, "op": op, "ok": false, "stopped_reason": "stale", "frame_id": preView.frameID])
                    break
                }
            }
            let bundleBefore = preView.bundle
            issues = []
            sameAsBefore = false
            do {
                let label: String
                var note: String?
                var stepSummary: [String: Any] = ["step_index": index, "op": op, "ok": true]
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
                    note = try typeReplacing(text, clearFirst: clearFirst)
                case "press_keys":
                    let keys: [String]
                    if let arr = step["keys"] as? [String], !arr.isEmpty {
                        keys = arr
                    } else if let single = step["key"] as? String, !single.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                        keys = [single]
                    } else {
                        throw ActError(why: "press_keys step needs keys or key")
                    }
                    label = "press_keys \(keys.joined(separator: ","))"
                    Pill.say("working", "Pressing keys")
                    let res = try pressKeysAction(keys: keys, frame: nil)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepSummary["stopped_reason"] = stoppedReason
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (press_keys): \((res["failed"] as? String) ?? "failed")"
                        break
                    }
                    stepSummary["executed"] = res["executed"]
                case "wait_for":
                    let mode = step["mode"] as? String
                    let text = (step["text"] as? String) ?? (step["appear"] as? String) ?? (step["text_contains"] as? String)
                    let goneText = (step["gone"] as? String) ?? (step["disappear"] as? String)
                    let timeout = (step["timeout"] as? NSNumber)?.doubleValue
                    let timeoutMs = (step["timeout_ms"] as? NSNumber)?.intValue
                    let intervalMs = (step["interval_ms"] as? NSNumber)?.intValue
                    label = "wait_for \(mode ?? (text != nil ? "appear" : "disappear"))"
                    let res = try waitFor(text: text, gone: goneText, mode: mode, timeout: timeout, timeoutMs: timeoutMs, intervalMs: intervalMs, reuseRecent: true)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "timeout"
                        stepSummary["ok"] = false
                        stepSummary["stopped_reason"] = stoppedReason
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (wait_for): \((res["failed"] as? String) ?? "timed out")"
                        break
                    }
                    stepSummary["matched"] = true
                    sameAsBefore = true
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
                case "swipe":
                    let dir = step["direction"] as? String
                    let fromTarget = (step["from"] as? String) ?? (step["target"] as? String)
                    let fromX = (step["from_x"] as? NSNumber)?.intValue ?? (step["x"] as? NSNumber)?.intValue
                    let fromY = (step["from_y"] as? NSNumber)?.intValue ?? (step["y"] as? NSNumber)?.intValue
                    let toTarget = step["to"] as? String
                    let toX = (step["to_x"] as? NSNumber)?.intValue
                    let toY = (step["to_y"] as? NSNumber)?.intValue
                    let dur = (step["duration"] as? NSNumber)?.doubleValue ?? (step["seconds"] as? NSNumber)?.doubleValue
                    label = "swipe \(dir ?? "custom")"
                    Pill.say("working", "Swiping")
                    let res = try dragAction(from: fromTarget, fromX: fromX, fromY: fromY, to: toTarget, toX: toX, toY: toY, direction: dir, duration: dur, swipe: true, frame: nil)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepSummary["stopped_reason"] = stoppedReason
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (swipe): \((res["failed"] as? String) ?? "failed")"
                        break
                    }
                case "read_value":
                    let target = step["target"] as? String
                    let x = (step["x"] as? NSNumber)?.intValue
                    let y = (step["y"] as? NSNumber)?.intValue
                    let maxChars = (step["max_chars"] as? NSNumber)?.intValue
                    label = "read_value \(target ?? "focused")"
                    let res = try readValueAction(target: target, x: x, y: y, maxChars: maxChars)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepSummary["stopped_reason"] = stoppedReason
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (read_value): \((res["failed"] as? String) ?? "failed")"
                        break
                    }
                    stepSummary["value"] = res["value"]
                    stepSummary["length"] = res["length"]
                    sameAsBefore = true
                case "assert_screen":
                    let mustContain = step["must_contain"] as? [String] ?? []
                    let mustNotContain = step["must_not_contain"] as? [String] ?? []
                    let expectedApp = step["expected_app"] as? String
                    label = "assert_screen"
                    let res = try assertScreenAction(mustContain: mustContain, mustNotContain: mustNotContain, expectedApp: expectedApp, reuseRecent: true)
                    if res["ok"] as? Bool != true || res["passed"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "assert_failed"
                        let fails = res["failed_checks"] as? [String] ?? ["assertion failed"]
                        stepSummary["ok"] = false
                        stepSummary["passed"] = false
                        stepSummary["failed_checks"] = fails
                        stepSummary["stopped_reason"] = stoppedReason
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (assert_screen): \(fails.joined(separator: "; "))"
                        break
                    }
                    stepSummary["passed"] = true
                    stepSummary["checks_run"] = res["checks_run"]
                    sameAsBefore = true
                case "screen_delta":
                    let since = (step["since_frame"] as? String) ?? beforeFrame
                    let maxLines = (step["max_lines"] as? NSNumber)?.intValue
                    label = "screen_delta \(since)"
                    let res = try screenDeltaAction(sinceFrame: since, maxLines: maxLines)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (screen_delta): failed"
                        break
                    }
                    stepSummary["mode"] = res["mode"]
                    stepSummary["token_savings_pct"] = res["token_savings_pct"]
                    sameAsBefore = true
                case "home":
                    label = "home"
                    Pill.say("working", "Going home")
                    let res = try homeAction(frame: nil)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (home): \((res["failed"] as? String) ?? "failed")"
                        break
                    }
                case "edge_back":
                    label = "edge_back"
                    Pill.say("working", "Going back")
                    let res = try edgeBackAction(frame: nil)
                    if res["ok"] as? Bool != true {
                        stoppedReason = (res["stopped_reason"] as? String) ?? "step_failed"
                        stepSummary["ok"] = false
                        stepResults.append(stepSummary)
                        failed = "step \(index + 1) (edge_back): \((res["failed"] as? String) ?? "failed")"
                        break
                    }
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
                if failed != nil { break }
                if let note, !note.isEmpty { notes.append(note) }
                if !sameAsBefore && op != "wait" { actedAt = Date() }
                let nextOp = index + 1 < steps.count
                    ? (steps[index + 1]["op"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                    : ""
                let driftChecked = ["type", "scroll", "wait", "press_keys"].contains(op)
                let preserveForWait = nextOp == "wait_for" && !driftChecked
                if !sameAsBefore && !preserveForWait { screen.acted() }
                if let issue = issues.first { throw ActError(why: issue) }
                mirror()
                done.append(label)
                completed += 1
                let mid: View
                if !sameAsBefore && op != "wait" && index + 1 < steps.count {
                    if preserveForWait {
                        // Next step immediately polls for the expected transition; skip redundant pre-wait settle/read.
                        mid = screen.justRead() ?? preView
                    } else {
                        still(within: 0.18, every: 0.08)
                        mid = try screen.read()
                        screen.keep(mid)
                    }
                } else {
                    mid = try screen.justRead() ?? screen.read()
                }
                stepSummary["frame_id"] = mid.frameID
                stepResults.append(stepSummary)
                if index + 1 < steps.count {
                    stepFrames.append(mid.frameID)
                    if stopOnDrift, ["type", "scroll", "wait", "press_keys"].contains(op), mid.bundle != bundleBefore {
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
                stepResults.append(["step_index": index, "op": op, "ok": false, "stopped_reason": stoppedReason ?? "step_failed"])
                failed = "step \(index + 1) (\(op)): \(error.why)"
                break
            } catch {
                stoppedReason = stoppedReason ?? "step_failed"
                stepResults.append(["step_index": index, "op": op, "ok": false, "stopped_reason": stoppedReason ?? "step_failed"])
                failed = "step \(index + 1) (\(op)): \(error.localizedDescription)"
                break
            }
        }

        let acted = Date()
        let after = try (unmoved || sameAsBefore || stopRequested() || failed != nil ? screen.justRead() ?? screen.read() : settled(since: acted, before: initial))
        screen.deliver(after)
        stepFrames.append(after.frameID)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        var reply: [String: Any] = [
            "ok": failed == nil,
            "completed_steps": completed,
            "total_steps": steps.count,
            "done": done,
            "step_results": stepResults,
            "frame": after.frameID,
            "frame_id": after.frameID,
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

    /// Lightweight focused-input probe (`POST /focused_input`):
    /// returns `{has_focus, kind, label, is_secure, value, rect, frame_id}` with fail-closed
    /// `[masked]` on `isSecureTextEntry` and `0 ms` `stopRequested()`.
    func focusedInputAction(frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "has_focus": false,
                "stopped_reason": "stopped",
                "failed": "focused_input: stopped",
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
                "has_focus": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "focused_input: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let focused = view.focus {
            let isSecure = focused.secure || focused.kind == "securefield"
            let safeValue = isSecure ? "[masked]" : String(focused.value.prefix(2_048))
            let r = focused.frame
            return [
                "ok": true,
                "has_focus": true,
                "kind": focused.kind,
                "label": String(focused.name.prefix(120)),
                "is_secure": isSecure,
                "value": safeValue,
                "element_id": focused.id,
                "rect": [Int(r.minX.rounded()), Int(r.minY.rounded()), Int(r.width.rounded()), Int(r.height.rounded())],
                "keyboard": view.keyboard,
                "bundle": view.bundle,
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }
        return [
            "ok": true,
            "has_focus": false,
            "kind": "",
            "label": "",
            "is_secure": false,
            "value": "",
            "rect": [0, 0, 0, 0],
            "keyboard": view.keyboard,
            "bundle": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
            "ms": ms(start, Date()),
        ]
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
        intervalMs rawIntervalMs: Int? = nil,
        reuseRecent: Bool = false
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
        let initial: View
        if reuseRecent, let cached = screen.justRead(), -cached.at.timeIntervalSinceNow < 0.25 {
            initial = cached
        } else {
            screen.acted()
            initial = try screen.read()
            screen.keep(initial)
        }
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
        expectedApp rawExpectedApp: String?,
        reuseRecent: Bool = false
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
        let view: View
        if reuseRecent, let cached = screen.justRead(), -cached.at.timeIntervalSinceNow < 0.25 {
            view = cached
        } else {
            screen.acted()
            view = try screen.read()
            screen.keep(view)
        }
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

    private static let safeAppUrlSchemes: Set<String> = [
        "shortcuts", "calshow", "mobilenotes", "music", "podcasts",
        "maps", "weather", "x-apple-reminderkit", "photos-redirect",
        "applenews", "books", "clock-alarm", "clock-timer", "pilotremote",
    ]

    private static func isBlockedIPv4(_ o0: UInt8, _ o1: UInt8) -> Bool {
        if o0 == 0 || o0 == 10 || o0 == 127 || o0 >= 224 { return true }
        if o0 == 169 && o1 == 254 { return true }
        if o0 == 172 && (16...31).contains(o1) { return true }
        if o0 == 192 && o1 == 168 { return true }
        if o0 == 100 && (64...127).contains(o1) { return true }
        return false
    }

    private static func parseIPv4Token(_ part: Substring) -> UInt32? {
        guard !part.isEmpty else { return nil }
        if part.hasPrefix("0x") || part.hasPrefix("0X") {
            return UInt32(part.dropFirst(2), radix: 16)
        }
        if part.count > 1 && part.hasPrefix("0") {
            return UInt32(part.dropFirst(), radix: 8)
        }
        return UInt32(part, radix: 10)
    }

    private static func isBlockedNumericIPv4Host(_ host: Substring) -> Bool {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        guard (1...4).contains(parts.count) else { return false }
        var nums: [UInt32] = []
        nums.reserveCapacity(parts.count)
        for p in parts {
            guard let v = parseIPv4Token(p) else { return false }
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
        let o0 = UInt8((addr >> 24) & 0xff)
        let o1 = UInt8((addr >> 16) & 0xff)
        return isBlockedIPv4(o0, o1)
    }

    private static func isBlockedIPv6Literal(_ inner: String) -> Bool {
        if inner.isEmpty || inner.contains("%") { return true }
        var addr = in6_addr()
        let rc = inner.withCString { cstr in
            inet_pton(AF_INET6, cstr, &addr)
        }
        guard rc == 1 else { return true }
        let b: [UInt8] = withUnsafeBytes(of: &addr) { Array($0) }
        guard b.count == 16 else { return true }
        let allZero = b.allSatisfy { $0 == 0 }
        let isLoopback = b[0..<15].allSatisfy { $0 == 0 } && b[15] == 1
        if allZero || isLoopback { return true }
        // Link-local fe80::/10, ULA fc00::/7, Multicast ff00::/8
        if b[0] == 0xfe && (b[1] & 0xc0) == 0x80 { return true }
        if (b[0] & 0xfe) == 0xfc { return true }
        if b[0] == 0xff { return true }
        // IPv4-mapped ::ffff:a.b.c.d or deprecated IPv4-compatible ::a.b.c.d
        let first10Zero = b[0..<10].allSatisfy { $0 == 0 }
        let isV4Mapped = first10Zero && b[10] == 0xff && b[11] == 0xff
        let isV4Compat = first10Zero && b[10] == 0x00 && b[11] == 0x00
        if isV4Mapped || isV4Compat {
            return isBlockedIPv4(b[12], b[13])
        }
        return false
    }

    /// Strict fail-closed URL validator for `POST /open_url`.
    /// Allows ONLY `https://` to public non-private hosts or explicit safe app schemes;
    /// blocks `file://`, `javascript:`, `data:`, `tel:`, `sms:`, `facetime:`, `mailto:`,
    /// `itms-services://`, cleartext `http://`, and private/loopback/metadata IPv4+IPv6 hosts.
    static func validateSafeOpenURL(_ raw: String) -> (url: URL, scheme: String)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= 2_048 else { return nil }
        if trimmed.utf8.contains(where: { $0 <= 0x20 || $0 == 0x7f }) { return nil }
        guard let colon = trimmed.firstIndex(of: ":") else { return nil }
        let scheme = trimmed[..<colon].lowercased()
        guard !scheme.isEmpty else { return nil }
        if scheme == "https" {
            let afterScheme = trimmed[trimmed.index(after: colon)...]
            guard afterScheme.hasPrefix("//") else { return nil }
            let rest = afterScheme.dropFirst(2)
            let authority = rest.split(whereSeparator: { $0 == "/" || $0 == "?" || $0 == "#" }).first ?? ""
            guard !authority.isEmpty, !authority.contains("@") else { return nil }
            if authority.hasPrefix("[") {
                guard let close = authority.firstIndex(of: "]") else { return nil }
                let afterBracket = authority[authority.index(after: close)...]
                if !afterBracket.isEmpty {
                    guard afterBracket.hasPrefix(":"),
                          let port = Int(afterBracket.dropFirst()), (1...65_535).contains(port) else { return nil }
                }
                let inner = String(authority[authority.index(after: authority.startIndex)..<close])
                if isBlockedIPv6Literal(inner) { return nil }
            } else {
                let hostPort = authority.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
                if hostPort.count == 2 {
                    guard let port = Int(hostPort[1]), (1...65_535).contains(port) else { return nil }
                }
                let host = hostPort[0].lowercased()
                guard !host.isEmpty,
                      host != "localhost",
                      !host.hasSuffix(".localhost"),
                      !host.hasSuffix(".local"),
                      !host.hasSuffix(".internal"),
                      !host.hasSuffix(".ts.net"),
                      !host.hasPrefix("."),
                      !host.hasSuffix("."),
                      !host.contains("..") else { return nil }
                if isBlockedNumericIPv4Host(Substring(host)) { return nil }
                guard host.contains(".") else { return nil }
            }
            guard let url = URL(string: trimmed) else { return nil }
            return (url, scheme)
        }
        guard safeAppUrlSchemes.contains(scheme) else { return nil }
        guard let url = URL(string: trimmed) else { return nil }
        return (url, scheme)
    }

    /// Fail-closed deep-link & public HTTPS URL launcher (`POST /open_url`).
    func openUrlAction(url rawURL: String, frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "open_url: stopped",
                "ms": ms(start, Date()),
            ]
        }
        guard let validated = Self.validateSafeOpenURL(rawURL) else {
            return [
                "ok": false,
                "stopped_reason": "unsafe_url",
                "failed": "open_url rejected unsafe scheme or private/loopback/metadata host",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let before = try screen.read()
        screen.keep(before)
        let beforeFrame = before.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "open_url: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(before.openings) {
            return [
                "ok": false,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }
        XCUIDevice.shared.system.open(validated.url)
        wait(0.4)
        let after = try settled(since: Date(), before: before)
        screen.keep(after)
        screen.deliver(after)
        return [
            "ok": true,
            "url": validated.url.absoluteString,
            "scheme": validated.scheme,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "changed": after.frameID != beforeFrame || after.bundle != before.bundle,
            "ms": ms(start, Date()),
        ]
    }

    /// Bounded structured list/table row extractor (`POST /read_table`):
    /// extracts up to `max_rows` (`1..=100`) rows (`row_index`, `label`, `value`, `selected`)
    /// with fail-closed `isSecureTextEntry` masking (`[masked]`) and `0 ms` `stopRequested()`.
    func readTableAction(maxRows rawMaxRows: Int?, frame: String? = nil) throws -> [String: Any] {
        let maxRows = min(max(rawMaxRows ?? 50, 1), 100)
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "rows": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stopped",
                "failed": "read_table: stopped",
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
                "rows": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "read_table: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(view.openings) {
            return [
                "ok": false,
                "rows": [[String: Any]](),
                "count": 0,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }

        let visible = view.elements
            .filter { !$0.helper && $0.center.y < view.floor }
            .sorted { a, b in
                if abs(a.frame.minY - b.frame.minY) > 10 { return a.frame.minY < b.frame.minY }
                return a.frame.minX < b.frame.minX
            }

        var rows: [[String: Any]] = []
        var maskedSecure = 0
        var totalAvailable = 0

        let cells = visible.filter { $0.kind == "cell" }
        if !cells.isEmpty {
            totalAvailable = cells.count
            for (idx, cell) in cells.prefix(maxRows).enumerated() {
                let children = visible.filter { $0.id != cell.id && cell.frame.insetBy(dx: -2, dy: -2).contains($0.center) }
                let hasSecure = cell.secure || cell.kind == "securefield" || children.contains { $0.secure || $0.kind == "securefield" }
                if hasSecure { maskedSecure += 1 }
                let label = !cell.name.isEmpty
                    ? String(cell.name.prefix(120))
                    : String((children.first(where: { !$0.name.isEmpty })?.name ?? "").prefix(120))
                let rawVal: String
                if hasSecure {
                    rawVal = "[masked]"
                } else if !cell.value.isEmpty {
                    rawVal = String(cell.value.prefix(200))
                } else {
                    rawVal = String((children.first(where: { !$0.value.isEmpty })?.value ?? "").prefix(200))
                }
                let lowVal = rawVal.lowercased()
                let selected = cell.focused || ["1", "true", "on", "selected", "checked"].contains(lowVal)
                var row: [String: Any] = [
                    "row_index": idx,
                    "label": label,
                    "value": rawVal,
                    "selected": selected,
                    "kind": cell.kind,
                    "element_id": cell.id,
                    "rect": [Int(cell.frame.minX.rounded()), Int(cell.frame.minY.rounded()), Int(cell.frame.width.rounded()), Int(cell.frame.height.rounded())],
                ]
                if hasSecure { row["secure"] = true }
                rows.append(row)
            }
        } else {
            // Group non-cell visible elements into logical Y-band rows (e.g., UIScrollView lists or forms).
            var bands: [[Element]] = []
            for el in visible {
                let isSec = el.secure || el.kind == "securefield"
                if el.name.isEmpty && el.value.isEmpty && !isSec { continue }
                if let last = bands.last, let anchor = last.first, abs(anchor.center.y - el.center.y) <= 14 {
                    bands[bands.count - 1].append(el)
                } else {
                    bands.append([el])
                }
            }
            totalAvailable = bands.count
            for (idx, band) in bands.prefix(maxRows).enumerated() {
                let primary = band[0]
                let hasSecure = band.contains { $0.secure || $0.kind == "securefield" }
                if hasSecure { maskedSecure += 1 }
                let label = !primary.name.isEmpty
                    ? String(primary.name.prefix(120))
                    : (hasSecure ? "[masked]" : String(primary.value.prefix(120)))
                let rawVal: String
                if hasSecure {
                    rawVal = "[masked]"
                } else if !primary.value.isEmpty {
                    rawVal = String(primary.value.prefix(200))
                } else if band.count > 1 {
                    let secondary = band.dropFirst().compactMap { $0.name.isEmpty ? $0.value : $0.name }.filter { !$0.isEmpty }
                    rawVal = String(secondary.joined(separator: " | ").prefix(200))
                } else {
                    rawVal = ""
                }
                let lowVal = rawVal.lowercased()
                let selected = band.contains(where: \.focused) || (primary.kind == "switch" && ["1", "true", "on"].contains(lowVal))
                var row: [String: Any] = [
                    "row_index": idx,
                    "label": label,
                    "value": rawVal,
                    "selected": selected,
                    "kind": primary.kind,
                    "element_id": primary.id,
                    "rect": [Int(primary.frame.minX.rounded()), Int(primary.frame.minY.rounded()), Int(primary.frame.width.rounded()), Int(primary.frame.height.rounded())],
                ]
                if hasSecure { row["secure"] = true }
                rows.append(row)
            }
        }

        return [
            "ok": true,
            "rows": rows,
            "count": rows.count,
            "truncated": totalAvailable > rows.count,
            "masked_secure_fields": maskedSecure,
            "bundle": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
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
        let after: View
        if failed != nil || stopRequested() {
            after = try screen.justRead() ?? screen.read()
        } else if let recent = screen.justRead(),
                  recent.lines != initial.lines || recent.bundle != initial.bundle {
            // `system("back")` already proved the screen transition via `attempt(..., proof:)`.
            still(within: 0.14, every: 0.07)
            after = try screen.read()
        } else {
            after = try settled(since: acted, before: initial)
        }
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

    /// Queries iOS application lifecycle state (`POST /app_state`) with strict reverse-DNS
    /// validation and `0 ms` `stopRequested()`.
    func appStateAction(bundleID rawBundleID: String) throws -> [String: Any] {
        let start = Date()
        let cleanID = rawBundleID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isValidReverseDNSBundleID(cleanID) else {
            return [
                "ok": false,
                "stopped_reason": "invalid_bundle_id",
                "failed": "app_state rejected invalid reverse-DNS bundle_id",
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "bundle_id": cleanID,
                "stopped_reason": "stopped",
                "failed": "app_state: stopped",
                "ms": ms(start, Date()),
            ]
        }
        screen.acted()
        let view = try screen.read()
        screen.keep(view)
        let activeBundle = view.bundle
        let stateName: String
        if activeBundle == cleanID {
            stateName = "running_foreground"
        } else {
            let app = XCUIApplication(bundleIdentifier: cleanID)
            switch app.state {
            case .runningForeground:
                stateName = "running_foreground"
            case .runningBackground, .runningBackgroundSuspended:
                stateName = "running_background"
            default:
                stateName = "not_running"
            }
        }
        return [
            "ok": true,
            "bundle_id": cleanID,
            "state": stateName,
            "active_bundle_id": activeBundle,
            "frame": view.frameID,
            "frame_id": view.frameID,
            "ms": ms(start, Date()),
        ]
    }

    /// Fail-closed destructive alert button classifier shared by `read_alerts` and `dismiss_alert`.
    /// Flags Delete, Erase, Reset, Remove, Sign Out, Pay, Buy, Purchase, Allow Always, and related
    /// irreversible/committing actions.
    static func isDestructiveAlertButton(_ rawLabel: String) -> Bool {
        let low = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !low.isEmpty else { return false }
        let phrases = [
            "sign out",
            "log out",
            "allow always",
            "always allow",
            "send money",
            "confirm payment",
        ]
        if phrases.contains(where: { low.contains($0) }) { return true }
        let words = low.split { ch in
            !(ch.isASCII && (ch.isLetter || ch.isNumber))
        }.map(String.init)
        let blockedWords: Set<String> = [
            "delete", "erase", "reset", "remove", "signout", "logout",
            "pay", "buy", "purchase", "wipe", "format", "destroy",
            "permanently", "revoke", "deactivate", "transfer", "subscribe",
        ]
        return words.contains(where: { blockedWords.contains($0) })
    }

    private func locateVisibleAlert(activeBundle: String) -> (element: XCUIElement, source: String)? {
        let sb = XCUIApplication(bundleIdentifier: Screen.springboard)
        let sbAlert = sb.alerts.firstMatch
        if sbAlert.exists { return (sbAlert, "springboard") }
        let sbSheet = sb.sheets.firstMatch
        if sbSheet.exists { return (sbSheet, "springboard") }
        let app = XCUIApplication(bundleIdentifier: activeBundle)
        let appAlert = app.alerts.firstMatch
        if appAlert.exists { return (appAlert, "app") }
        let appSheet = app.sheets.firstMatch
        if appSheet.exists { return (appSheet, "app") }
        return nil
    }

    /// Safe Alert Inspector (`POST /read_alerts`): inspects visible system/app alerts & sheets,
    /// scrubbing secrets from title/message and flagging destructive buttons fail-closed.
    func readAlertsAction(frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "has_alert": false,
                "buttons": [[String: Any]](),
                "stopped_reason": "stopped",
                "failed": "read_alerts: stopped",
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
                "has_alert": false,
                "buttons": [[String: Any]](),
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "read_alerts: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }

        guard let found = locateVisibleAlert(activeBundle: view.bundle) else {
            return [
                "ok": true,
                "has_alert": false,
                "source": "none",
                "title": "",
                "message": "",
                "buttons": [[String: Any]](),
                "has_destructive_buttons": false,
                "bundle": view.bundle,
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let alertEl = found.element
        let rawTitle = alertEl.label.trimmingCharacters(in: .whitespacesAndNewlines)
        var msgParts: [String] = []
        for st in alertEl.staticTexts.allElementsBoundByIndex.prefix(12) {
            let txt = st.label.trimmingCharacters(in: .whitespacesAndNewlines)
            if !txt.isEmpty && txt != rawTitle && !msgParts.contains(txt) {
                msgParts.append(txt)
            }
        }
        let rawMessage = msgParts.joined(separator: " ")
        let safeTitle = String(Self.redactClipboardSecrets(rawTitle).text.prefix(120))
        let safeMessage = String(Self.redactClipboardSecrets(rawMessage).text.prefix(320))
        let isSystemPerm = found.source == "springboard"
            && Risk.permission([rawTitle, rawMessage].filter { !$0.isEmpty } + view.openings) != nil

        var buttons: [[String: Any]] = []
        var anyDestructive = false
        for btn in alertEl.buttons.allElementsBoundByIndex.prefix(12) {
            let lbl = btn.label.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !lbl.isEmpty else { continue }
            // System TCC/Notification permission prompts belong exclusively to the device owner,
            // including iOS 27 dialogs whose grant button is labeled "Continue" instead of "Allow".
            let destructive = Self.isDestructiveAlertButton(lbl) || isSystemPerm
            if destructive { anyDestructive = true }
            buttons.append([
                "label": String(lbl.prefix(80)),
                "is_destructive": destructive,
                "enabled": btn.isEnabled,
            ])
        }

        return [
            "ok": true,
            "has_alert": true,
            "source": found.source,
            "title": safeTitle,
            "message": safeMessage,
            "buttons": buttons,
            "has_destructive_buttons": anyDestructive,
            "bundle": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Safe Alert Dismisser (`POST /dismiss_alert`): taps ONLY an explicitly named non-destructive
    /// button on a visible alert, fail-closed refusing destructive labels (`destructive_alert_blocked`),
    /// stale frames, and `0 ms` `stopRequested()`.
    func dismissAlertAction(button rawButton: String, frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        let wanted = rawButton.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !wanted.isEmpty else {
            return [
                "ok": false,
                "dismissed": false,
                "stopped_reason": "invalid_params",
                "failed": "dismiss_alert needs a non-empty button label",
                "ms": ms(start, Date()),
            ]
        }
        if Self.isDestructiveAlertButton(wanted) {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(wanted.prefix(80)),
                "stopped_reason": "destructive_alert_blocked",
                "failed": "dismiss_alert refused destructive button \"\(wanted.prefix(40))\"",
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(wanted.prefix(80)),
                "stopped_reason": "stopped",
                "failed": "dismiss_alert: stopped",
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
                "dismissed": false,
                "button": String(wanted.prefix(80)),
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "dismiss_alert: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }

        guard let found = locateVisibleAlert(activeBundle: initial.bundle) else {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(wanted.prefix(80)),
                "stopped_reason": "no_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "dismiss_alert: no visible alert or sheet",
                "ms": ms(start, Date()),
            ]
        }

        let alertEl = found.element
        let wantedNorm = Self.plain(wanted)
        guard let matched = alertEl.buttons.allElementsBoundByIndex.first(where: {
            Self.plain($0.label.trimmingCharacters(in: .whitespacesAndNewlines)) == wantedNorm
        }) else {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(wanted.prefix(80)),
                "source": found.source,
                "stopped_reason": "button_not_found",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "dismiss_alert: button \"\(wanted.prefix(40))\" not found on visible alert",
                "ms": ms(start, Date()),
            ]
        }

        let matchedLabel = matched.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let permTexts = [alertEl.label]
            + alertEl.staticTexts.allElementsBoundByIndex.prefix(4).map(\.label)
            + initial.openings
        let isSystemPerm = found.source == "springboard"
            && Risk.permission(permTexts.filter { !$0.isEmpty }) != nil
        if Self.isDestructiveAlertButton(matchedLabel) || isSystemPerm {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(matchedLabel.prefix(80)),
                "source": found.source,
                "stopped_reason": "destructive_alert_blocked",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "dismiss_alert refused destructive or system permission button \"\(matchedLabel.prefix(40))\"",
                "ms": ms(start, Date()),
            ]
        }

        if stopRequested() {
            return [
                "ok": false,
                "dismissed": false,
                "button": String(matchedLabel.prefix(80)),
                "stopped_reason": "stopped",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "dismiss_alert: stopped",
                "ms": ms(start, Date()),
            ]
        }

        Pill.say("working", "Dismissing alert")
        matched.tap()
        screen.acted()
        still(within: 0.5, every: 0.06)
        let dismissed = !alertEl.exists
        let after = try screen.read()
        screen.keep(after)
        screen.deliver(after)
        return [
            "ok": true,
            "dismissed": dismissed,
            "button": String(matchedLabel.prefix(80)),
            "source": found.source,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "changed": after.frameID != beforeFrame || dismissed,
            "ms": ms(start, Date()),
        ]
    }

    /// Fail-closed sensitivity classifier for semantic iOS controls (`read_controls` & `set_control`).
    /// Flags security, biometric, privacy, payment, and destructive reset toggles.
    static func isSensitiveControlLabel(_ rawLabel: String) -> Bool {
        let low = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !low.isEmpty else { return false }
        let phrases = [
            "face id", "touch id", "two-factor", "two factor",
            "apple pay", "credit card", "sign out", "log out",
        ]
        if phrases.contains(where: { low.contains($0) }) { return true }
        let words = low.split { ch in !(ch.isASCII && (ch.isLetter || ch.isNumber)) }.map(String.init)
        let sensitiveWords: Set<String> = [
            "passcode", "password", "erase", "reset", "wallet",
            "payment", "pay", "2fa", "privacy", "location",
            "biometric", "keychain", "security", "autofill", "bank",
        ]
        return words.contains(where: { sensitiveWords.contains($0) })
    }

    private static func normalizedControlKind(_ kind: String) -> String? {
        switch kind {
        case "switch": return "switch"
        case "slider": return "slider"
        case "segments", "segmented": return "segmented"
        case "stepper": return "stepper"
        default: return nil
        }
    }

    private static func parseSliderUnit(_ raw: String) -> Double? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if trimmed.hasSuffix("%"), let pct = Double(trimmed.dropLast().trimmingCharacters(in: .whitespaces)) {
            return min(max(pct / 100.0, 0.0), 1.0)
        }
        if let v = Double(trimmed), v.isFinite {
            return v > 1.0 && v <= 100.0 ? min(max(v / 100.0, 0.0), 1.0) : min(max(v, 0.0), 1.0)
        }
        return nil
    }

    private func liveControlElement(kind: String, element: Element, in app: XCUIApplication) -> XCUIElement? {
        let query: XCUIElementQuery
        switch kind {
        case "switch": query = app.switches
        case "slider": query = app.sliders
        case "segmented": query = app.segmentedControls
        case "stepper": query = app.steppers
        default: return nil
        }
        let all = query.allElementsBoundByIndex.prefix(24)
        if let hit = all.first(where: { $0.frame.insetBy(dx: -6, dy: -6).contains(element.center) }) {
            return hit
        }
        if !element.name.isEmpty {
            let norm = Self.plain(element.name)
            if let hit = all.first(where: {
                Self.plain($0.label) == norm || Self.plain($0.identifier) == norm
            }) {
                return hit
            }
        }
        return nil
    }

    /// Semantic Controls Reader (`POST /read_controls`):
    /// lists visible `switch`, `slider`, `segmented`, and `stepper` controls with
    /// `{element_id, label, kind, value, enabled, rect, is_sensitive}` + `0 ms` `stopRequested()`.
    func readControlsAction(frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "controls": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stopped",
                "failed": "read_controls: stopped",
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
                "controls": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "read_controls: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(view.openings) {
            return [
                "ok": false,
                "controls": [[String: Any]](),
                "count": 0,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }

        let app = XCUIApplication(bundleIdentifier: screen.aim ?? view.bundle)
        var controls: [[String: Any]] = []
        var sensitiveCount = 0

        for el in view.elements where !el.helper && el.center.y < view.floor {
            guard let normKind = Self.normalizedControlKind(el.kind) else { continue }
            let enabled = !el.line.contains("[disabled]")
            let safeLabel = String(Self.redactClipboardSecrets(el.name).text.prefix(120))
            // Skip phantom unlabeled recycled switches clipped behind the top navigation bar
            // in Apple Settings / UICollectionView (e.g., rect [0, 82, 63, 28], empty label/id).
            if safeLabel.isEmpty && el.identifier.isEmpty
                && el.frame.minX <= 1 && el.frame.maxY <= 115 && el.frame.width <= 80 {
                continue
            }
            let sensitive = el.secure || Self.isSensitiveControlLabel(el.name) || Self.isSensitiveControlLabel(el.identifier)
            if sensitive { sensitiveCount += 1 }
            var valStr = el.secure ? "[masked]" : String(Self.redactClipboardSecrets(el.value).text.prefix(120))
            var segments: [String]? = nil

            if normKind == "segmented", let segEl = liveControlElement(kind: "segmented", element: el, in: app) {
                let btns = segEl.buttons.allElementsBoundByIndex.prefix(12)
                let labels = btns.map { $0.label.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
                if !labels.isEmpty { segments = labels }
                if let sel = btns.first(where: { $0.isSelected }) {
                    valStr = String(sel.label.prefix(80))
                }
            } else if normKind == "switch" {
                let lowV = valStr.lowercased()
                if lowV == "1" || lowV == "true" || lowV == "on" {
                    valStr = "on"
                } else if lowV == "0" || lowV == "false" || lowV == "off" {
                    valStr = "off"
                }
            }

            let r = el.frame
            var item: [String: Any] = [
                "element_id": el.id,
                "label": safeLabel,
                "kind": normKind,
                "value": valStr,
                "enabled": enabled,
                "rect": [
                    Int(r.origin.x.rounded()),
                    Int(r.origin.y.rounded()),
                    Int(r.size.width.rounded()),
                    Int(r.size.height.rounded()),
                ],
                "center": [Int(el.center.x.rounded()), Int(el.center.y.rounded())],
                "is_sensitive": sensitive,
            ]
            if let segments { item["segments"] = segments }
            controls.append(item)
        }

        return [
            "ok": true,
            "controls": controls,
            "count": controls.count,
            "sensitive_count": sensitiveCount,
            "bundle": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Semantic Control Setter (`POST /set_control`):
    /// sets `switch` (`on`/`off`), `slider` (`0.0..=1.0`), `segmented` (segment label), or
    /// `stepper` (`increment`/`decrement`) with post-action readback verification; fail-closed
    /// refuses sensitive controls (`sensitive_control_blocked`), stale frame, `permission_alert`,
    /// `guardReturn()`, and `0 ms` `stopRequested()`.
    func setControlAction(
        elementID: Int?,
        target rawTarget: String?,
        rawValue: Any?,
        stepperAction rawAction: String?,
        frame: String? = nil
    ) throws -> [String: Any] {
        let start = Date()
        if let t = rawTarget, Self.isSensitiveControlLabel(t) {
            return [
                "ok": false,
                "stopped_reason": "sensitive_control_blocked",
                "failed": "set_control refused sensitive control \"\(t.prefix(40))\"",
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "set_control: stopped",
                "ms": ms(start, Date()),
            ]
        }

        clearMarks()
        screen.acted()
        let initial = try screen.read()
        screen.keep(initial)
        let beforeFrame = initial.frameID

        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "set_control: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }
        try guardReturn()

        let visibleControls = initial.elements.filter { !$0.helper && Self.normalizedControlKind($0.kind) != nil }
        let matched: Element?
        if let eid = elementID {
            matched = visibleControls.first(where: { $0.id == eid })
        } else if let clean = rawTarget?.trimmingCharacters(in: .whitespacesAndNewlines), !clean.isEmpty {
            let norm = Self.plain(clean)
            matched = visibleControls.first(where: { Self.plain($0.name) == norm || Self.plain($0.identifier) == norm })
                ?? visibleControls.first(where: { Self.plain($0.name).contains(norm) || Self.plain($0.identifier).contains(norm) })
        } else {
            return [
                "ok": false,
                "stopped_reason": "invalid_params",
                "failed": "set_control needs element_id or target",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        guard let el = matched, let normKind = Self.normalizedControlKind(el.kind) else {
            return [
                "ok": false,
                "stopped_reason": "control_not_found",
                "failed": "set_control: matching switch/slider/segmented/stepper control not found",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        if el.secure || Self.isSensitiveControlLabel(el.name) || Self.isSensitiveControlLabel(el.identifier) {
            return [
                "ok": false,
                "element_id": el.id,
                "kind": normKind,
                "label": String(el.name.prefix(80)),
                "stopped_reason": "sensitive_control_blocked",
                "failed": "set_control refused sensitive control \"\(el.name.prefix(40))\"",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        if el.line.contains("[disabled]") {
            return [
                "ok": false,
                "element_id": el.id,
                "kind": normKind,
                "stopped_reason": "control_disabled",
                "failed": "set_control: control \"\(el.name.prefix(40))\" is disabled",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let app = XCUIApplication(bundleIdentifier: screen.aim ?? initial.bundle)
        var beforeVal = el.value
        var afterVal = el.value
        var verified = false

        switch normKind {
        case "switch":
            let wantOn: Bool
            if let b = rawValue as? Bool {
                wantOn = b
            } else if let s = rawValue as? String {
                let low = s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                if ["on", "true", "1"].contains(low) { wantOn = true }
                else if ["off", "false", "0"].contains(low) { wantOn = false }
                else {
                    return ["ok": false, "stopped_reason": "invalid_params", "failed": "switch value must be on/off or true/false", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
                }
            } else {
                return ["ok": false, "stopped_reason": "invalid_params", "failed": "switch requires value on/off or true/false", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            let curOn = ["1", "true", "on"].contains(el.value.lowercased())
            beforeVal = curOn ? "on" : "off"
            if curOn == wantOn {
                afterVal = beforeVal
                verified = true
            } else {
                Pill.say("working", wantOn ? "Turning on" : "Turning off")
                if let liveEl = liveControlElement(kind: "switch", element: el, in: app) {
                    liveEl.tap()
                } else {
                    try hold(el.center, 0.05, in: initial)
                }
                screen.acted()
                still(within: 0.4, every: 0.06)
                let post = try screen.read()
                let updated = post.elements.first(where: { $0.id == el.id })
                    ?? post.elements.first(where: { !$0.helper && $0.kind == "switch" && $0.name == el.name })
                let nowOn = ["1", "true", "on"].contains((updated?.value ?? "").lowercased())
                afterVal = nowOn ? "on" : "off"
                verified = (nowOn == wantOn)
            }

        case "slider":
            let targetNum: Double
            if let num = rawValue as? NSNumber {
                targetNum = num.doubleValue
            } else if let s = rawValue as? String, let d = Double(s.trimmingCharacters(in: .whitespacesAndNewlines)) {
                targetNum = d
            } else {
                return ["ok": false, "stopped_reason": "invalid_params", "failed": "slider requires numeric value 0.0..1.0", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            guard targetNum.isFinite && targetNum >= 0.0 && targetNum <= 1.0 else {
                return ["ok": false, "stopped_reason": "invalid_params", "failed": "slider value must be finite in 0.0..1.0", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            guard let liveEl = liveControlElement(kind: "slider", element: el, in: app) else {
                return ["ok": false, "stopped_reason": "control_not_found", "failed": "slider accessibility element unavailable", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            Pill.say("working", "Adjusting slider")
            liveEl.adjust(toNormalizedSliderPosition: CGFloat(targetNum))
            screen.acted()
            still(within: 0.4, every: 0.06)
            let post = try screen.read()
            let updated = post.elements.first(where: { $0.id == el.id })
                ?? post.elements.first(where: { !$0.helper && $0.kind == "slider" && $0.name == el.name })
            afterVal = updated?.value ?? ""
            if let parsed = Self.parseSliderUnit(afterVal) {
                verified = abs(parsed - targetNum) <= 0.15
            } else {
                verified = afterVal != beforeVal
            }

        case "segmented":
            guard let wantSeg = (rawValue as? String)?.trimmingCharacters(in: .whitespacesAndNewlines), !wantSeg.isEmpty else {
                return ["ok": false, "stopped_reason": "invalid_params", "failed": "segmented control requires non-empty segment label value", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            guard let segEl = liveControlElement(kind: "segmented", element: el, in: app) else {
                return ["ok": false, "stopped_reason": "control_not_found", "failed": "segmented control accessibility element unavailable", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            let btns = segEl.buttons.allElementsBoundByIndex.prefix(12)
            beforeVal = btns.first(where: { $0.isSelected })?.label ?? ""
            let normWant = Self.plain(wantSeg)
            guard let targetBtn = btns.first(where: { Self.plain($0.label.trimmingCharacters(in: .whitespacesAndNewlines)) == normWant }) else {
                return ["ok": false, "stopped_reason": "segment_not_found", "failed": "segment \"\(wantSeg.prefix(40))\" not found", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            Pill.say("working", "Picking \(String(wantSeg.prefix(24)))")
            targetBtn.tap()
            screen.acted()
            still(within: 0.4, every: 0.06)
            let nowSelected = segEl.buttons.allElementsBoundByIndex.first(where: { $0.isSelected })?.label ?? ""
            afterVal = nowSelected
            verified = Self.plain(nowSelected) == normWant

        case "stepper":
            let rawStep = (rawAction ?? (rawValue as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard rawStep == "increment" || rawStep == "decrement" else {
                return ["ok": false, "stopped_reason": "invalid_params", "failed": "stepper requires action increment or decrement", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
            }
            let isInc = (rawStep == "increment")
            Pill.say("working", isInc ? "Increasing" : "Decreasing")
            if let stepEl = liveControlElement(kind: "stepper", element: el, in: app) {
                let btns = stepEl.buttons.allElementsBoundByIndex
                let byName = btns.first { btn in
                    let l = btn.label.lowercased()
                    let id = btn.identifier.lowercased()
                    return isInc
                        ? (l.contains("increment") || l == "+" || id.contains("increment"))
                        : (l.contains("decrement") || l == "-" || id.contains("decrement"))
                }
                let byPos = isInc
                    ? btns.max(by: { $0.frame.midX < $1.frame.midX })
                    : btns.min(by: { $0.frame.midX < $1.frame.midX })
                if let btn = byName ?? byPos {
                    btn.tap()
                } else {
                    let tapX = isInc ? el.frame.minX + el.frame.width * 0.75 : el.frame.minX + el.frame.width * 0.25
                    try hold(CGPoint(x: tapX, y: el.center.y), 0.05, in: initial)
                }
            } else {
                let tapX = isInc ? el.frame.minX + el.frame.width * 0.75 : el.frame.minX + el.frame.width * 0.25
                try hold(CGPoint(x: tapX, y: el.center.y), 0.05, in: initial)
            }
            screen.acted()
            still(within: 0.4, every: 0.06)
            let post = try screen.read()
            let updated = post.elements.first(where: { $0.id == el.id })
                ?? post.elements.first(where: { !$0.helper && $0.kind == "stepper" && $0.name == el.name })
            afterVal = updated?.value ?? ""
            verified = (afterVal != beforeVal) || (post.lines != initial.lines)

        default:
            return ["ok": false, "stopped_reason": "unsupported_control", "failed": "unsupported control kind", "frame": beforeFrame, "frame_id": beforeFrame, "ms": ms(start, Date())]
        }

        let after = try screen.justRead() ?? screen.read()
        screen.keep(after)
        screen.deliver(after)
        return [
            "ok": verified,
            "verified": verified,
            "element_id": el.id,
            "kind": normKind,
            "label": String(el.name.prefix(80)),
            "before_value": String(beforeVal.prefix(80)),
            "after_value": String(afterVal.prefix(80)),
            "changed": afterVal != beforeVal || after.lines != initial.lines,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Strict allowlist for `POST /press_hardware`. Lockout/destructive buttons
    /// (`power`, `lock`, `sos`, `siri`, `reboot`, `side`, `sleep`, `action`, `camera`, unknown)
    /// are always refused fail-closed (`unsafe_hardware_blocked`).
    static let allowedHardwareButtons: Set<String> = [
        "volume_up",
        "volume_down",
        "home",
        "app_switcher",
    ]

    static func normalizeAllowedHardwareButton(_ raw: String) -> String? {
        let norm = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return allowedHardwareButtons.contains(norm) ? norm : nil
    }

    private static func orientationName(_ raw: Int, size: CGSize) -> String {
        switch raw {
        case 1: return "portrait"
        case 2: return "portrait_upside_down"
        case 3: return "landscape_right"
        case 4: return "landscape_left"
        default: return size.width > size.height ? "landscape_right" : "portrait"
        }
    }

    private static func roundPt(_ value: CGFloat) -> Double {
        guard value.isFinite else { return 0.0 }
        return (Double(value) * 10.0).rounded() / 10.0
    }

    private func computeSafeAreaInsets(for view: View, app: XCUIApplication) -> (top: Double, bottom: Double) {
        let isPortrait = view.size.height >= view.size.width
        for scene in UIApplication.shared.connectedScenes {
            if let ws = scene as? UIWindowScene,
               let win = ws.windows.first(where: { $0.isKeyWindow }) ?? ws.windows.first {
                let winPortrait = win.bounds.height >= win.bounds.width
                if winPortrait == isPortrait {
                    let ins = win.safeAreaInsets
                    if ins.top > 0 || ins.bottom > 0 {
                        return (Self.roundPt(max(0, ins.top)), Self.roundPt(max(0, ins.bottom)))
                    }
                }
            }
        }
        var statusTop: CGFloat = 0
        let sb = app.statusBars.firstMatch
        if sb.exists && sb.frame.height > 0 && sb.frame.height < 120 {
            statusTop = sb.frame.height
        } else {
            let springStatus = XCUIApplication(bundleIdentifier: Screen.springboard).statusBars.firstMatch
            if springStatus.exists && springStatus.frame.height > 0 && springStatus.frame.height < 120 {
                statusTop = springStatus.frame.height
            }
        }
        let longEdge = max(view.size.width, view.size.height)
        let modernFaceID = longEdge >= 812
        let topFallback: CGFloat = statusTop > 0
            ? statusTop
            : (isPortrait ? (longEdge >= 852 ? 59 : (modernFaceID ? 47 : 20)) : 0)
        let bottomFallback: CGFloat = modernFaceID ? (isPortrait ? 34 : 21) : 0
        return (Self.roundPt(topFallback), Self.roundPt(bottomFallback))
    }

    /// Lightweight Display & Keyboard Metrics (`POST /device_metrics`):
    /// returns `{screen_width_pt, screen_height_pt, scale, orientation, safe_top_pt,
    /// safe_bottom_pt, keyboard_visible, keyboard_height_pt, active_bundle_id, frame_id}`
    /// with `0 ms` `stopRequested()`.
    func deviceMetricsAction(frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "device_metrics: stopped",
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
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "device_metrics: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }

        let app = XCUIApplication(bundleIdentifier: screen.aim ?? view.bundle)
        let scale = Self.roundPt(Screen.currentDisplayScale())
        let insets = computeSafeAreaInsets(for: view, app: app)
        let floorKb = view.keyboard ? max(0.0, view.size.height - view.floor) : 0.0
        let kbEl = app.keyboards.firstMatch
        let liveKbH: CGFloat = (kbEl.exists && kbEl.frame.height > 1 && kbEl.frame.width > 1) ? kbEl.frame.height : 0.0
        let kbVisible = view.keyboard || liveKbH > 1.0
        let kbHeightPt = kbVisible ? Self.roundPt(floorKb > 1.0 ? floorKb : liveKbH) : 0.0

        return [
            "ok": true,
            "screen_width_pt": Self.roundPt(view.size.width),
            "screen_height_pt": Self.roundPt(view.size.height),
            "scale": scale,
            "orientation": Self.orientationName(view.orientation, size: view.size),
            "safe_top_pt": insets.top,
            "safe_bottom_pt": insets.bottom,
            "keyboard_visible": kbVisible,
            "keyboard_height_pt": kbHeightPt,
            "active_bundle_id": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Safe Hardware-Key Parity (`POST /press_hardware`):
    /// strictly bounded allowlist (`volume_up`, `volume_down`, `home`, `app_switcher`),
    /// fail-closed refusing lockout/destructive/unknown buttons (`unsafe_hardware_blocked`),
    /// stale frame, `permission_alert`, and `0 ms` `stopRequested()`.
    func pressHardwareAction(button rawButton: String, frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        let cleaned = rawButton.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard let button = Self.normalizeAllowedHardwareButton(cleaned) else {
            return [
                "ok": false,
                "button": String(cleaned.prefix(40)),
                "stopped_reason": "unsafe_hardware_blocked",
                "failed": "press_hardware refused unsafe or disallowed button \"\(cleaned.prefix(40))\"",
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "button": button,
                "stopped_reason": "stopped",
                "failed": "press_hardware: stopped",
                "ms": ms(start, Date()),
            ]
        }

        clearMarks()
        screen.acted()
        let initial = try screen.read()
        screen.keep(initial)
        let beforeFrame = initial.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "button": button,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "press_hardware: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "button": button,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }

        var failed: String? = nil
        var stoppedReason: String? = nil

        switch button {
        case "home":
            screen.aim = nil
            Pill.say("working", "Going home")
            do {
                _ = try system("home")
                if stopRequested() {
                    stoppedReason = "stopped"
                    failed = "press_hardware home: stopped"
                }
            } catch let err as ActError {
                stoppedReason = stopRequested() ? "stopped" : (err.unchanged ? "unchanged" : "step_failed")
                failed = "press_hardware home: \(err.why)"
            }
        case "app_switcher":
            Pill.say("working", "Opening app switcher")
            do {
                _ = try system("switcher")
                if stopRequested() {
                    stoppedReason = "stopped"
                    failed = "press_hardware app_switcher: stopped"
                }
            } catch let err as ActError {
                stoppedReason = stopRequested() ? "stopped" : (err.unchanged ? "unchanged" : "step_failed")
                failed = "press_hardware app_switcher: \(err.why)"
            }
        case "volume_up", "volume_down":
            #if targetEnvironment(simulator)
            return [
                "ok": false,
                "button": button,
                "stopped_reason": "simulator_unsupported",
                "failed": "press_hardware \(button) requires a physical iOS device",
                "active_bundle_id": initial.bundle,
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
            #else
            Pill.say("working", button == "volume_up" ? "Volume up" : "Volume down")
            XCUIDevice.shared.press(button == "volume_up" ? .volumeUp : .volumeDown)
            screen.acted()
            wait(0.15)
            #endif
        default:
            return [
                "ok": false,
                "button": button,
                "stopped_reason": "unsafe_hardware_blocked",
                "failed": "press_hardware refused disallowed button",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let acted = Date()
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.bundle != initial.bundle || after.lines != initial.lines
        var reply: [String: Any] = [
            "ok": failed == nil,
            "button": button,
            "active_bundle_id": after.bundle,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "ms": ms(start, Date()),
        ]
        if let failed { reply["failed"] = failed }
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        return reply
    }

    /// Fail-closed sensitivity classifier for picker wheels (`POST /set_picker`).
    /// Blocks passcode, PIN, CVV, SSN, biometric, security, payment, and credential pickers.
    static func isSensitivePickerLabel(_ rawLabel: String) -> Bool {
        if isSensitiveControlLabel(rawLabel) { return true }
        let low = rawLabel.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !low.isEmpty else { return false }
        let phrases = ["security code", "verification code", "pin code", "pass code", "card number"]
        if phrases.contains(where: { low.contains($0) }) { return true }
        let words = low.split { ch in !(ch.isASCII && (ch.isLetter || ch.isNumber)) }.map(String.init)
        let blocked: Set<String> = ["pin", "cvv", "cvc", "ssn", "otp", "secret", "token", "credential"]
        return words.contains(where: { blocked.contains($0) })
    }

    /// Post-action readback matcher for `set_picker`:
    /// numeric wants require exact token match so `"5"` never falsely matches `"15"` or `"50"`
    /// while still accepting iOS wheel decorations like `"5 minutes"` or `"5 o'clock"`.
    static func pickerValueMatches(want rawWant: String, after rawAfter: String) -> Bool {
        let normWant = Self.plain(rawWant)
        let normAfter = Self.plain(rawAfter)
        guard !normWant.isEmpty, !normAfter.isEmpty else { return false }
        if normAfter == normWant { return true }
        if normWant.allSatisfy(\.isNumber) {
            let tokens = normAfter.split { !($0.isLetter || $0.isNumber) }
            return tokens.contains { String($0) == normWant }
        }
        return normAfter.contains(normWant)
    }

    /// Picker-Wheel Setter (`POST /set_picker`):
    /// adjusts a `UIPickerView` wheel via `adjust(toPickerWheelValue:)` with post-action
    /// readback verification; fail-closed refuses empty values, sensitive/security pickers
    /// (`sensitive_control_blocked`), stale frame, `permission_alert`, `guardReturn()`, and
    /// `0 ms` `stopRequested()`.
    func setPickerAction(
        value rawValue: String,
        wheelIndex rawWheelIndex: Int?,
        elementID: Int?,
        target rawTarget: String?,
        frame: String? = nil
    ) throws -> [String: Any] {
        let start = Date()
        let cleanValue = rawValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanValue.isEmpty, cleanValue.count <= 160 else {
            return [
                "ok": false,
                "stopped_reason": "invalid_params",
                "failed": "set_picker needs a non-empty value (1..160 chars)",
                "ms": ms(start, Date()),
            ]
        }
        if let t = rawTarget, Self.isSensitivePickerLabel(t) {
            return [
                "ok": false,
                "stopped_reason": "sensitive_control_blocked",
                "failed": "set_picker refused sensitive picker \"\(t.prefix(40))\"",
                "ms": ms(start, Date()),
            ]
        }
        if let idx = rawWheelIndex, (idx < 0 || idx > 8) {
            return [
                "ok": false,
                "stopped_reason": "invalid_params",
                "failed": "set_picker wheel_index must be 0..8",
                "ms": ms(start, Date()),
            ]
        }
        if stopRequested() {
            return [
                "ok": false,
                "stopped_reason": "stopped",
                "failed": "set_picker: stopped",
                "ms": ms(start, Date()),
            ]
        }

        clearMarks()
        screen.acted()
        let initial = try screen.read()
        screen.keep(initial)
        let beforeFrame = initial.frameID

        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "set_picker: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": ms(start, Date()),
            ]
        }
        try guardReturn()

        let app = XCUIApplication(bundleIdentifier: screen.aim ?? initial.bundle)
        let wheels = Array(app.pickerWheels.allElementsBoundByIndex.prefix(12))
        guard !wheels.isEmpty else {
            return [
                "ok": false,
                "stopped_reason": "picker_not_found",
                "failed": "set_picker: no visible picker wheel on screen",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let pickerElements = initial.elements.filter { !$0.helper && $0.kind == "picker" }
        var resolvedIndex: Int? = nil
        var resolvedLabel = ""

        if let eid = elementID {
            if let el = initial.elements.first(where: { $0.id == eid }) {
                if el.secure || Self.isSensitivePickerLabel(el.name) || Self.isSensitivePickerLabel(el.identifier) {
                    return [
                        "ok": false,
                        "element_id": eid,
                        "stopped_reason": "sensitive_control_blocked",
                        "failed": "set_picker refused sensitive picker element #\(eid)",
                        "frame": beforeFrame,
                        "frame_id": beforeFrame,
                        "ms": ms(start, Date()),
                    ]
                }
                if let hitIdx = wheels.firstIndex(where: { $0.frame.insetBy(dx: -8, dy: -8).contains(el.center) }) {
                    resolvedIndex = hitIdx
                    resolvedLabel = el.name
                }
            }
        } else if let cleanTarget = rawTarget?.trimmingCharacters(in: .whitespacesAndNewlines), !cleanTarget.isEmpty {
            let norm = Self.plain(cleanTarget)
            if let hitIdx = wheels.firstIndex(where: {
                Self.plain($0.label) == norm || Self.plain($0.identifier) == norm
                    || Self.plain($0.label).contains(norm) || Self.plain($0.identifier).contains(norm)
            }) {
                resolvedIndex = hitIdx
                resolvedLabel = wheels[hitIdx].label
            } else if let el = pickerElements.first(where: {
                Self.plain($0.name) == norm || Self.plain($0.identifier) == norm
                    || Self.plain($0.name).contains(norm) || Self.plain($0.identifier).contains(norm)
            }) {
                let bestWheel = wheels.enumerated().min { a, b in
                    let da = hypot(a.element.frame.midX - el.center.x, a.element.frame.midY - el.center.y)
                    let db = hypot(b.element.frame.midX - el.center.x, b.element.frame.midY - el.center.y)
                    return da < db
                }
                if let best = bestWheel,
                   el.frame.contains(CGPoint(x: best.element.frame.midX, y: best.element.frame.midY))
                    || abs(best.element.frame.midY - el.center.y) <= 32 {
                    resolvedIndex = best.offset
                    resolvedLabel = el.name
                }
            }
        } else {
            let idx = rawWheelIndex ?? 0
            if idx < wheels.count {
                resolvedIndex = idx
                resolvedLabel = wheels[idx].label
            }
        }

        guard let wheelIdx = resolvedIndex, wheelIdx >= 0, wheelIdx < wheels.count else {
            return [
                "ok": false,
                "stopped_reason": "picker_not_found",
                "failed": "set_picker: requested picker wheel not found (visible wheels=\(wheels.count))",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        let wheel = wheels[wheelIdx]
        let wheelFrame = wheel.frame
        let wheelCenter = CGPoint(x: wheelFrame.midX, y: wheelFrame.midY)
        let namedPickers = pickerElements.filter { !$0.name.isEmpty }
        let matchedContainer: Element? = namedPickers
            .filter { el in
                el.frame.contains(wheelCenter)
                    || (abs(el.center.y - wheelCenter.y) <= 28 && abs(el.center.x - wheelCenter.x) <= 48)
            }
            .min { a, b in
                let da = hypot(a.center.x - wheelCenter.x, a.center.y - wheelCenter.y)
                let db = hypot(b.center.x - wheelCenter.x, b.center.y - wheelCenter.y)
                return da < db
            }
        let sensitiveContainer = matchedContainer.map {
            $0.secure || Self.isSensitivePickerLabel($0.name) || Self.isSensitivePickerLabel($0.identifier)
        } ?? false
        let sensitiveWheel = Self.isSensitivePickerLabel(wheel.label)
            || Self.isSensitivePickerLabel(wheel.identifier)
            || Self.isSensitivePickerLabel(resolvedLabel)
            || sensitiveContainer
        if sensitiveWheel {
            return [
                "ok": false,
                "wheel_index": wheelIdx,
                "stopped_reason": "sensitive_control_blocked",
                "failed": "set_picker refused sensitive or security picker wheel",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": ms(start, Date()),
            ]
        }

        if resolvedLabel.isEmpty {
            resolvedLabel = !wheel.label.isEmpty ? wheel.label : (matchedContainer?.name ?? "Picker \(wheelIdx)")
        }
        let safeLabel = String(Self.redactClipboardSecrets(resolvedLabel).text.prefix(80))
        let beforeVal = String(((wheel.value as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines).prefix(120))

        Pill.say("working", "Picking \(String(cleanValue.prefix(24)))")
        wheel.adjust(toPickerWheelValue: cleanValue)
        screen.acted()
        still(within: 0.45, every: 0.06)

        let afterVal = String(((wheel.value as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines).prefix(120))
        let verified = Self.pickerValueMatches(want: cleanValue, after: afterVal)

        let after = try screen.read()
        screen.keep(after)
        screen.deliver(after)
        return [
            "ok": verified,
            "verified": verified,
            "wheel_index": wheelIdx,
            "label": safeLabel,
            "before_value": beforeVal,
            "after_value": afterVal,
            "changed": afterVal != beforeVal || after.lines != initial.lines,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }

    /// Structured Link, Tab & Navigation Extractor (`POST /list_links`):
    /// bounded (`max_items` `1..=100`, default `50`) list of visible interactive links,
    /// tabs, and navigation bar targets `{element_id, label, role, enabled, selected, rect}`
    /// with fail-closed `[masked]` on secure fields + stale-frame + `0 ms` `stopRequested()`.
    func listLinksAction(maxItems rawMax: Int?, frame: String? = nil) throws -> [String: Any] {
        let start = Date()
        let limit = min(max(rawMax ?? 50, 1), 100)
        if stopRequested() {
            return [
                "ok": false,
                "items": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stopped",
                "failed": "list_links: stopped",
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
                "items": [[String: Any]](),
                "count": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "list_links: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": ms(start, Date()),
            ]
        }

        let app = XCUIApplication(bundleIdentifier: screen.aim ?? view.bundle)
        let secureFrames = view.elements.filter { $0.secure }.map(\.frame)
        var maskedCount = secureFrames.count
        var items: [[String: Any]] = []
        var seenKeys: Set<String> = []
        var truncated = false

        func matchElementID(rect: CGRect, label: String) -> Int {
            let mid = CGPoint(x: rect.midX, y: rect.midY)
            if let hit = view.elements.first(where: { !$0.helper && $0.frame.insetBy(dx: -6, dy: -6).contains(mid) }) {
                return hit.id
            }
            let norm = Self.plain(label)
            if !norm.isEmpty, let hit = view.elements.first(where: { !$0.helper && (Self.plain($0.name) == norm || Self.plain($0.identifier) == norm) }) {
                return hit.id
            }
            return 0
        }

        func appendItem(elementID: Int, rawLabel: String, role: String, enabled: Bool, selected: Bool, rect: CGRect, isSecure: Bool) {
            guard rect.width > 1 && rect.height > 1 else { return }
            guard rect.minY < view.size.height && rect.maxY > 0 && rect.minX < view.size.width && rect.maxX > 0 else { return }
            let overlapsSecure = isSecure || secureFrames.contains { $0.intersects(rect) }
            let cleanLabel: String
            if overlapsSecure {
                if !isSecure { maskedCount += 1 }
                cleanLabel = "[masked]"
            } else {
                let scrubbed = Self.redactClipboardSecrets(rawLabel.trimmingCharacters(in: .whitespacesAndNewlines)).text
                cleanLabel = String(scrubbed.prefix(120))
            }
            guard !cleanLabel.isEmpty else { return }
            let rx = Int(rect.origin.x.rounded())
            let ry = Int(rect.origin.y.rounded())
            let rw = Int(rect.size.width.rounded())
            let rh = Int(rect.size.height.rounded())
            let dedupKey = "\(role)|\(Self.plain(cleanLabel))|\(rx / 8)|\(ry / 8)"
            guard seenKeys.insert(dedupKey).inserted else { return }
            if items.count >= limit {
                truncated = true
                return
            }
            items.append([
                "element_id": elementID,
                "label": cleanLabel,
                "role": role,
                "enabled": enabled,
                "selected": selected,
                "rect": [rx, ry, rw, rh],
            ])
        }

        // 1. Live tabs in UITabBar / tabGroup / Liquid Glass floating bottom tab bar.
        var foundTabCount = 0
        for tab in app.tabBars.buttons.allElementsBoundByIndex.prefix(24) {
            let lbl = tab.label.isEmpty ? tab.title : tab.label
            let r = tab.frame
            let beforeCount = items.count
            appendItem(
                elementID: matchElementID(rect: r, label: lbl),
                rawLabel: lbl,
                role: "tab",
                enabled: tab.isEnabled,
                selected: tab.isSelected,
                rect: r,
                isSecure: false
            )
            if items.count > beforeCount { foundTabCount += 1 }
        }
        for tab in app.tabGroups.buttons.allElementsBoundByIndex.prefix(24) {
            let lbl = tab.label.isEmpty ? tab.title : tab.label
            let r = tab.frame
            let beforeCount = items.count
            appendItem(
                elementID: matchElementID(rect: r, label: lbl),
                rawLabel: lbl,
                role: "tab",
                enabled: tab.isEnabled,
                selected: tab.isSelected,
                rect: r,
                isSecure: false
            )
            if items.count > beforeCount { foundTabCount += 1 }
        }
        for tab in app.tabs.allElementsBoundByIndex.prefix(24) {
            let lbl = tab.label.isEmpty ? tab.title : tab.label
            let r = tab.frame
            let beforeCount = items.count
            appendItem(
                elementID: matchElementID(rect: r, label: lbl),
                rawLabel: lbl,
                role: "tab",
                enabled: tab.isEnabled,
                selected: tab.isSelected,
                rect: r,
                isSecure: false
            )
            if items.count > beforeCount { foundTabCount += 1 }
        }
        if foundTabCount == 0 {
            // iOS 26/27 Liquid Glass UITabBar can render either as a horizontal bottom pill bar
            // or (on iPhone Duo / foldable displays) as a vertical edge rail of sibling buttons
            // where the active tab carries `[selected]`.
            let tabCandidates = view.elements.filter { el in
                !el.helper
                    && (el.kind == "button" || el.kind == "tab")
                    && !el.name.isEmpty
                    && el.frame.width > 16
                    && el.frame.height > 16
            }
            if let anchor = tabCandidates.first(where: {
                $0.line.contains("[selected]")
                    && ($0.center.y >= view.size.height * 0.65 || $0.center.x >= view.size.width * 0.75 || $0.center.x <= view.size.width * 0.25)
            }) {
                let horiz = tabCandidates.filter {
                    abs($0.center.y - anchor.center.y) <= 24 && $0.center.y >= view.size.height * 0.65
                }.sorted { $0.frame.minX < $1.frame.minX }
                let vert = tabCandidates.filter {
                    abs($0.center.x - anchor.center.x) <= 24
                        && abs($0.frame.width - anchor.frame.width) <= 24
                        && ($0.center.x >= view.size.width * 0.75 || $0.center.x <= view.size.width * 0.25)
                }.sorted { $0.frame.minY < $1.frame.minY }
                let group = horiz.count >= vert.count ? horiz : vert
                if group.count >= 2 {
                    for el in group {
                        appendItem(
                            elementID: el.id,
                            rawLabel: el.name,
                            role: "tab",
                            enabled: !el.line.contains("[disabled]"),
                            selected: el.line.contains("[selected]"),
                            rect: el.frame,
                            isSecure: el.secure
                        )
                    }
                }
            }
        }

        // 2. Live interactive links.
        for link in app.links.allElementsBoundByIndex.prefix(60) {
            let lbl = link.label.isEmpty ? link.title : link.label
            let r = link.frame
            appendItem(
                elementID: matchElementID(rect: r, label: lbl),
                rawLabel: lbl,
                role: "link",
                enabled: link.isEnabled,
                selected: link.isSelected,
                rect: r,
                isSecure: false
            )
        }

        // 3. Navigation bar interactive targets.
        for navBtn in app.navigationBars.buttons.allElementsBoundByIndex.prefix(24) {
            let lbl = navBtn.label.isEmpty ? navBtn.title : navBtn.label
            let r = navBtn.frame
            appendItem(
                elementID: matchElementID(rect: r, label: lbl),
                rawLabel: lbl,
                role: "nav",
                enabled: navBtn.isEnabled,
                selected: navBtn.isSelected,
                rect: r,
                isSecure: false
            )
        }

        // 4. Fallback sweep of `view.elements` for any SwiftUI/web link or tab not surfaced above.
        for el in view.elements where !el.helper && (el.kind == "link" || el.kind == "tab") {
            appendItem(
                elementID: el.id,
                rawLabel: el.name,
                role: el.kind,
                enabled: !el.line.contains("[disabled]"),
                selected: el.line.contains("[selected]"),
                rect: el.frame,
                isSecure: el.secure
            )
        }

        return [
            "ok": true,
            "items": items,
            "count": items.count,
            "masked_secure_fields": maskedCount,
            "truncated": truncated,
            "bundle": view.bundle,
            "frame": beforeFrame,
            "frame_id": beforeFrame,
            "ms": ms(start, Date()),
        ]
    }
}
