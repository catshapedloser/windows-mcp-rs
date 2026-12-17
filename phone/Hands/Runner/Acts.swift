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
    var stopRequested: () -> Bool = { false }
    var marking: Marking = .off
    var card: CardState = .off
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
        return view.text(further: further)
    }

    /// Runs lines in order and stops at the first that fails, then reports the screen once.
    func run(_ lines: [String]) throws -> [String: Any] {
        let start = Date()
        let lines = Self.joined(lines)
        // A batch that only draws adds to what is already drawn.
        if !lines.allSatisfy(Self.keepsMarks) { clearMarks() }
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()))
        defer { reel.wrap() }
        let before = screen.last
        held = before?.elements ?? []
        screen.aim = nil
        // The owner may have moved or closed the card since.
        cardClosed = false
        var gone = false
        if case let .up(up) = card, up.locate() == nil { (card, gone) = (.off, true) }
        // Nothing read for an earlier request is trusted: they may have touched the screen since.
        screen.acted()
        var done: [String] = []
        var notes: [String] = gone ? ["the owner had closed the card"] : []
        var failed: String?
        var changes = false
        var before2: View? = before
        (film, proofs, caller, actedAt) = (Film(), [], before?.shot, start)
        screen.onRead = { [unowned self] view in film.saw(view.shot, at: -start.timeIntervalSinceNow) }
        defer { screen.onRead = nil }
        let lastProof = lines.lastIndex(where: Self.proves) ?? 0
        for (number, line) in lines.enumerated() {
            if stopRequested() { failed = "\(Self.short(line)): stopped"; break }
            if cardClosed { failed = "\(Self.short(line)): the owner closed the card, which means stop; ask them before going on"; break }
            issues = []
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
                screen.acted()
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
                failed = "\(Self.short(line)): \(error.why)"
                break
            } catch {
                failed = "\(line): \(error.localizedDescription)"
                break
            }
        }
        let acted = Date()
        if case .showing = marking { notes.append("showing until you act or they tap; more marks add to it") }
        var reply: [String: Any] = ["ok": failed == nil, "done": done, "act_ms": ms(start, acted)]
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if !notes.isEmpty { reply["notes"] = notes }
        if !proofs.isEmpty { reply["proof"] = proofs }
        var end: Shot?
        if changes || failed != nil {
            // A batch that ends in marks leaves them up. The screen under them is the screen now.
            let after = try underMarks ?? settled(since: acted, before: before2)
            reply["now"] = describeNow(before: before, after: after, ms: ms(acted, max(acted, after.at)))
            screen.deliver(after)
            end = after.shot
        }
        let known = [caller, film.reads.first?.shot, end ?? film.reads.last?.shot].compactMap { $0 }
        if let meanwhile = Meanwhile.said(film.reads, known: known) { reply["meanwhile"] = meanwhile }
        // The first frame is how things were and one more is the result. More than that is motion.
        if reel.count > 2 { reply["frames"] = reel.count }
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
        case ("off", .off), ("on", .up): break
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
        if let tab = up.tab { try? place([[[Double(tab.x), Double(tab.y), 0], [Double(tab.x), Double(tab.y), 0.05]]], in: view) }
        wait(0.3)
        up.locate()
        screen.acted()
        return made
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
        case "type": return try type(unescape(rest))
        case "key": return try key(words.joined())
        case "open": try open(rest.trimmingCharacters(in: .whitespaces))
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
        screen.deliver(view)
        guard view.focus != nil || view.keyboard else { throw ActError(why: "nothing has the keyboard; tap a text field first") }
        if let why = HandsPrivate.type(text, speed: 60, display: view.display, orientation: view.orientation) {
            throw ActError(why: why)
        }
        // Say so when the field does not show the text. Return may have submitted and cleared it.
        guard let field = view.focus, !field.secure, !text.contains("\n"), !text.contains("\t") else {
            return "typing not confirmed by reading the field"
        }
        let deadline = Date(timeIntervalSinceNow: 1.5)
        var shown = ""
        repeat {
            wait(Self.poll)
            let next = try screen.read()
            guard let now = next.focus else { break }
            shown = now.value
            if shown.contains(text) { return nil }
        } while Date() < deadline
        if shown.localizedCaseInsensitiveContains(text) { return "the field changed the capitals: \"\(shown)\"" }
        if shown == field.value {
            throw ActError(why: "typed, but the field still reads \"\(shown.prefix(200))\"", unchanged: true)
        }
        return "typing not confirmed; the field reads \"\(shown.prefix(200))\""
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
        let view = try screen.read()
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
    }
}
