import XCTest
import UIKit

/// Every gesture is checked by reading the screen afterwards. When nothing changed it is made
/// another way: held a little longer, moved more slowly, or through the accessibility element.

/// What the screen looked like, to tell whether anything happened at all.
struct Look {
    let view: View
    let pixels: [UInt8]
}

/// One way of making a gesture.
struct Way {
    let name: String
    let make: () throws -> Void
}

extension Acts {
    static let tapPatience = 0.25, movePatience = 0.8

    func look() throws -> Look {
        let view = try screen.justRead() ?? screen.read()
        return Look(view: view, pixels: pixels(display: view.display))
    }

    /// A small grey picture without the status bar, so the clock alone is not a change.
    private func pixels(display: Int64, width: Int = 96) -> [UInt8] {
        // Asking for a low-quality JPEG frame directly is 6x faster than PNG and plenty for 96px motion diffing.
        let image = HandsPrivate.frame(ofDisplay: display, rect: .null, uti: "public.jpeg", quality: 0.25)
            ?? Screen.lit(display).screenshot().image
        let height = max(1, Int(Double(width) * image.size.height / max(1, image.size.width)))
        var grey = [UInt8](repeating: 0, count: width * height)
        grey.withUnsafeMutableBytes { buffer in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
                                          bitmapInfo: CGImageAlphaInfo.none.rawValue),
                  let picture = image.cgImage else { return }
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        // The card's ripples are its own, not the app answering.
        if let hole = Card.hole {
            for y in max(0, Int(hole.minY * CGFloat(height)))..<min(height, Int((hole.maxY * CGFloat(height)).rounded(.up))) {
                for x in max(0, Int(hole.minX * CGFloat(width)))..<min(width, Int((hole.maxX * CGFloat(width)).rounded(.up))) {
                    grey[y * width + x] = 0
                }
            }
        }
        // On folding phones (iPhone Duo), the status clock and animated Wi-Fi signal ring
        // with 5 pulsing dots extend down to ~25.5% of height in folded portrait (and ~20%
        // in unfolded landscape), and fading scroll indicators sit in the rightmost 4% edge.
        // Mask both so pulsing dots and fading scrollbars never defeat `still()`.
        if image.size.width > image.size.height {
            for y in 0..<(height * 22 / 100) {
                for x in (width * 88 / 100)..<width { grey[y * width + x] = 0 }
            }
        } else if screen.last?.folds == true || XCUIScreen.screens.count > 1 {
            for y in 0..<(height * 28 / 100) {
                for x in (width * 82 / 100)..<width { grey[y * width + x] = 0 }
            }
        }
        for y in 0..<height {
            for x in (width * 96 / 100)..<width { grey[y * width + x] = 0 }
        }
        return Array(grey.dropFirst(width * (height * 7 / 100)))
    }

    /// A list still coasting swallows the next touch, and its motion passes for that touch's effect.
    /// Wait for the picture to stop moving. Returns true when pixels converged early, false on timeout.
    @discardableResult
    func still(within seconds: Double = 2, every gap: Double = 0.12) -> Bool {
        let display = screen.last?.display ?? HandsPrivate.display(of: screen.litScreen())
        var last = pixels(display: display)
        let until = Date(timeIntervalSinceNow: seconds)
        while Date() < until {
            wait(gap)
            let now = pixels(display: display)
            if zip(now, last).filter({ abs(Int($0) - Int($1)) > 6 }).count <= 4 { return true }
            last = now
        }
        return false
    }

    /// The picture first, as it is quick to ask for; then the outline, for what does not show.
    private func changed(since before: Look, within patience: Double, proof: ((View) -> Bool)? = nil) throws -> Bool {
        let until = Date(timeIntervalSinceNow: patience)
        if proof == nil { wait(0.04) }
        repeat {
            if let proof {
                let view = try screen.read()
                if proof(view) {
                    screen.keep(view)
                    return true
                }
                wait(0.06)
                continue
            }
            let now = pixels(display: before.view.display)
            if now.count != before.pixels.count || zip(now, before.pixels).filter({ abs(Int($0) - Int($1)) > 6 }).count > 5 {
                return true
            }
            wait(0.05)
        } while Date() < until
        // The outline once, at the end, for what the picture does not show: reading it costs far
        // more than a picture, and this one serves as the screen after.
        let view = try screen.read()
        screen.keep(view)
        return view.lines != before.view.lines || view.bundle != before.view.bundle || view.size != before.view.size
    }

    /// Tries each way until the screen changes. Returns what the caller should know.
    func attempt(_ ways: [Way], from before: Look, patience: Double, proof: ((View) -> Bool)? = nil) throws -> String? {
        var tried: [String] = []
        for way in ways {
            if stopRequested() { break }
            issues = []
            do {
                try way.make()
                screen.acted()
            } catch where !tried.isEmpty {
                continue
            }
            // A failed fallback is not a failed line.
            if !tried.isEmpty { issues = [] }
            tried.append(way.name)
            // A second way is for a touch that was not heard, which shows as soon as one that is.
            if try changed(since: before, within: tried.count == 1 ? patience : patience * 0.6, proof: proof) {
                return tried.count == 1 ? nil : "\(tried[0]) changed nothing; \(way.name) did"
            }
        }
        // Never a note on a line reported as done: whoever asked would carry on as if it had worked.
        throw ActError(why: "no change seen after trying \(tried.joined(separator: ", "))", unchanged: true)
    }

    // MARK: touches

    func touch(_ strokes: [[[Double]]], in view: View) throws {
        try clearOfCard(strokes.flatMap { $0.map { CGPoint(x: $0[0], y: $0[1]) } }, in: view)
        Trace.shared.touch(strokes, on: view.size)
        if case let .up(card) = card { card.touched(strokes) }
        try place(strokes, in: view)
    }

    /// The finger itself, with nothing said about it: also how the card is moved out of the way.
    func place(_ strokes: [[[Double]]], in view: View) throws {
        var orientation = view.orientation
        // Events are placed on the panel as it is built, whichever way the app is turned: XCTest
        // turns its own taps before sending them (measured on a phone in landscape, where a tap
        // at 110,385 on a screen 951 wide goes out as 385,841). The orientation alone does not.
        var turn = Self.turn(of: orientation)
        // A folding phone's other display says how it is turned only in its screenshot.
        if view.display != HandsPrivate.display(of: XCUIScreen.main) {
            turn = Screen.lit(view.display).screenshot().image.imageOrientation
            orientation = 1
        }
        // The turn is about the whole panel. An app can be narrower than it (beside the island on an
        // unfolded phone), and turning about the app sent every tap that much too far.
        var (w, h) = (Double(view.size.width), Double(view.size.height))
        if turn != .up {
            let full = Screen.screenSize(Screen.lit(view.display))
            let (long, short) = (Double(max(full.width, full.height)), Double(min(full.width, full.height)))
            let lying = turn == .left || turn == .right
            (w, h) = (max(w, lying ? long : short), max(h, lying ? short : long))
        }
        let strokes = strokes.map { $0.map { step in
            let (x, y) = (step[0], step[1])
            switch turn {
            case .right: return [y, w - x, step[2]]
            case .left: return [h - y, x, step[2]]
            case .down: return [w - x, h - y, step[2]]
            default: return [x, y, step[2]]
            }
        } }
        let steps = strokes.map { $0.map { $0.map { NSNumber(value: $0) } } }
        defer { screen.acted() }
        if let why = HandsPrivate.touch(steps, display: view.display, orientation: orientation) {
            throw ActError(why: why)
        }
    }

    /// The panel's turn for an interface orientation (1 upright, 2 upside down, 3 and 4 landscape).
    static func turn(of orientation: Int) -> UIImage.Orientation {
        switch orientation {
        case 2: .down
        case 3: .left
        case 4: .right
        default: .up
        }
    }

    func hold(_ p: CGPoint, _ seconds: Double, in view: View) throws {
        try touch([[[p.x, p.y, 0], [p.x, p.y, seconds]].map { $0.map { Double($0) } }], in: view)
    }

    /// Down, optionally wait, move, optionally rest, up.
    private func slide(from p: CGPoint, to q: CGPoint, seconds: Double, grip: Double = 0, rest: Double = 0, in view: View) throws {
        var steps: [[Double]] = [[p.x, p.y, 0].map { Double($0) }]
        if grip > 0 { steps.append([Double(p.x), Double(p.y), grip]) }
        steps.append([Double(q.x), Double(q.y), grip + seconds])
        if rest > 0 { steps.append([Double(q.x), Double(q.y), grip + seconds + rest]) }
        try touch([steps], in: view)
    }

    // MARK: targets

    /// `#id` from the outline, or `x y`, looked up in the screen as it is now.
    func target(_ words: [String], in view: View) throws -> (point: CGPoint, element: Element?, used: Int) {
        // Folders are listed to the caller as "Games/".
        let words = words.map { $0.count > 1 && $0.hasSuffix("/") ? String($0.dropLast()) : $0 }
        if let first = words.first, first.hasPrefix("#"), let id = Int(first.dropFirst()) {
            if let found = view.elements.first(where: { $0.id == id }) { return (found.center, found, 1) }
            // It may only have moved: a keyboard coming up shifts everything, and new ids go with it.
            if let old = held.first(where: { $0.id == id }),
               let found = Self.followed(old, from: held, to: view.elements) { return (found.center, found, 1) }
            throw ActError(why: "#\(id) is not on the screen any more")
        }
        if words.count >= 2, let x = Double(words[0]), let y = Double(words[1]) {
            try Self.within(view, [CGPoint(x: x, y: y)])
            return (CGPoint(x: x, y: y), nil, 2)
        }
        guard !words.isEmpty else { throw ActError(why: "needs #id, x y, or the words it says") }
        // A lone number is no point. It may be what something is called (a calculator's 7), and
        // otherwise is most likely an id written without its mark.
        if Double(words[0]) != nil {
            if let element = view.elements.first(where: { !$0.helper && $0.name == words[0] }) {
                return (element.center, element, 1)
            }
            throw ActError(why: "nothing here is called \"\(words[0])\"; an id is written with #, as in #\(words[0])")
        }
        // A number at the end may be the seconds or the scale, unless something is really called that.
        var used = words.count
        if used > 1, Double(words[used - 1]) != nil, Self.saying(words.joined(separator: " "), in: view.elements).isEmpty { used -= 1 }
        let element = try named(words.prefix(used).joined(separator: " "), in: view)
        return (element.center, element, used)
    }

    /// A spot off the screen is touched or marked nowhere, which must not pass for done.
    static func within(_ view: View, _ points: [CGPoint]) throws {
        guard let off = points.first(where: { $0.x < 0 || $0.y < 0 || $0.x > view.size.width || $0.y > view.size.height })
        else { return }
        throw ActError(why: "\(Int(off.x)),\(Int(off.y)) is off the screen, which is \(Int(view.size.width))x\(Int(view.size.height))")
    }

    /// Where `old` is now: the only thing that looks like it, or, among several, the one whose
    /// shift the most of its old neighbours share. Nil rather than a guess when that is a tie.
    static func followed(_ old: Element, from before: [Element], to now: [Element]) -> Element? {
        let alike = now.filter { $0.kind == old.kind && $0.name == old.name }
        if alike.count == 1, !old.name.isEmpty { return alike[0] }
        let there = Dictionary(grouping: now) { "\($0.kind)|\($0.name)" }
        let ranked = alike.map { candidate in
            let (dx, dy) = (candidate.center.x - old.center.x, candidate.center.y - old.center.y)
            let agreeing = before.filter { other in
                other.id != old.id && (there["\(other.kind)|\(other.name)"] ?? []).contains {
                    abs($0.center.x - other.center.x - dx) < 3 && abs($0.center.y - other.center.y - dy) < 3
                }
            }.count
            return (element: candidate, agreeing: agreeing)
        }.sorted { $0.agreeing > $1.agreeing }
        guard let best = ranked.first, best.agreeing >= 2, ranked.count == 1 || best.agreeing > ranked[1].agreeing
        else { return nil }
        return best.element
    }

    /// The elements called `words`; failing that, the ones whose name contains them.
    static func saying(_ words: String, in elements: [Element]) -> [Element] {
        let wanted = plain(words).trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
        let visible = elements.filter { !$0.helper && !$0.name.isEmpty }
        let exact = visible.filter { plain($0.name) == wanted }
        return exact.isEmpty ? visible.filter { plain($0.name).contains(wanted) } : exact
    }

    /// Screens use curly quotes, joined dots and hard spaces; whoever asks types the plain ones.
    static func plain(_ text: String) -> String {
        var out = text.lowercased()
        for (fancy, simple) in [("\u{2019}", "'"), ("\u{2018}", "'"), ("\u{201C}", "\""), ("\u{201D}", "\""), ("\u{2026}", "..."), ("\u{00A0}", " ")] {
            out = out.replacingOccurrences(of: fancy, with: simple)
        }
        return out
    }

    /// One element by its words. When several say them, a control beats plain text; if that
    /// still leaves a choice, say which ids there are so the next line can be exact.
    private func named(_ words: String, in view: View) throws -> Element {
        var all = Self.saying(words, in: view.elements)
        // A row is listed as a cell and again as the button inside it: one thing, not a choice.
        all = all.filter { row in row.kind != "cell" || !all.contains { $0.id != row.id && row.frame.contains($0.center) } }
        // The label of a switch is listed beside the switch, and the switch is what is meant.
        all = all.filter { part in part.kind == "switch" || !all.contains { $0.kind == "switch" && $0.frame.contains(part.center) } }
        if all.count == 1 { return all[0] }
        // The whole name beats words found inside another one ("AI" is also in "Gmail").
        let whole = all.filter { row in [words, words + " folder"].contains { row.name.caseInsensitiveCompare($0) == .orderedSame } }
        if whole.count == 1 { return whole[0] }
        let controls = all.filter { !["text", "image", "other"].contains($0.kind) }
        if controls.count == 1 { return controls[0] }
        // A Home Screen widget is listed as an icon under its app's name. The app icon is the small one.
        let small = all.filter { $0.frame.height < 120 }
        if small.count == 1, all.allSatisfy({ $0.kind == "icon" }) { return small[0] }
        // Something open over the screen is the likeliest reason, so it is named with the failure.
        let over = view.openings.first.map { " (\"\($0.prefix(90))\" is open over the screen)" } ?? ""
        // On the Home Screen an app may be in a folder, where no amount of looking finds it.
        let inside = view.bundle == Screen.springboard && over.isEmpty ? " (if it is an app, `open \(words)` starts it from anywhere)" : ""
        if all.isEmpty { throw ActError(why: "nothing here says \"\(words)\"" + over + inside) }
        // Where each one is tells them apart without another look.
        throw ActError(why: "several say \"\(words)\": " + all.prefix(5).map {
            "#\($0.id) \($0.kind) \($0.name.prefix(30)) at \(Int($0.center.x)),\(Int($0.center.y))"
        }.joined(separator: ", "))
    }

    /// The same element through XCTest, which works out its own hit point.
    /// Matches label, identifier, title, or placeholderValue so SwiftUI sheets,
    /// web links, and placeholder-named fields resolve reliably on fallback taps.
    private func live(_ element: Element) throws -> XCUIElement {
        let app = XCUIApplication(bundleIdentifier: screen.aim ?? screen.frontBundle())
        let matches = app.descendants(matching: .any)
            .matching(NSPredicate(
                format: "label == %@ OR identifier == %@ OR title == %@ OR placeholderValue == %@",
                element.name, element.name, element.name, element.name
            ))
        let all = matches.allElementsBoundByIndex.prefix(10)
        if let exact = all.first(where: { $0.frame.contains(element.center) }) {
            return exact
        }
        if let near = all.first(where: { $0.frame.insetBy(dx: -8, dy: -8).contains(element.center) }) {
            return near
        }
        throw ActError(why: "no accessibility element there")
    }

    /// The screen and where to touch on it. Something the keyboard covers is scrolled up first:
    /// a touch there would type a letter.
    private func aimed(_ words: [String]) throws -> (before: Look, point: CGPoint, element: Element?, used: Int, scrolled: Bool) {
        var before = try look()
        var found: (point: CGPoint, element: Element?, used: Int)?
        var jumps = 0
        // What was asked for by name may still be on its way onto the screen.
        let patience = Date(timeIntervalSinceNow: 1.5)
        while found == nil {
            do {
                found = try target(words, in: before.view)
            } catch let error as ActError where error.why.hasPrefix("nothing here says") {
                // Or further down the page, where the app already knows it is.
                if jumps < 4, let far = furtherOff(words, in: before.view), bring(far, in: before.view) {
                    jumps += 1
                    _ = try settled(since: Date(), before: nil)
                    before = try look()
                    continue
                }
                guard Date() < patience else { throw error }
                wait(Self.poll)
                screen.acted()
                before = try look()
            }
        }
        var t = found!
        // A jump has settled by now and needs no care; only the drag out from under the keyboard does.
        var scrolled = false
        for _ in 0..<3 {
            let view = before.view
            // Only what is on a page that scrolls; the keyboard's own extra keys are not.
            guard let element = t.element, let edge = Self.covered(element, at: t.point, in: view),
                  // The innermost: a split view's list sits inside a pane as wide as the screen.
                  let pane = view.panes.filter({ $0.contains(t.point) }).min(by: { $0.width * $0.height < $1.width * $1.height })
            else { break }
            // Dragged across the middle: a bar of suggestions sits just above the keys and will not scroll.
            let top = max(pane.minY, 72), bottom = edge - 60
            let distance = min(t.point.y - edge + 96, bottom - top)
            guard distance > 0 else { break }
            let start = min(bottom, (top + bottom + distance) / 2)
            try slide(from: CGPoint(x: pane.midX, y: start), to: CGPoint(x: pane.midX, y: start - distance),
                      seconds: 0.3, rest: 0.15, in: view)
            // A drag may also put the keyboard away, and the page then moves a second time.
            let after = try resting(element, near: t.point.y - distance)
            guard let moved = after.element,
                  Self.covered(moved, at: moved.center, in: after.look.view) == nil || moved.center.y < t.point.y - 8 else {
                throw ActError(why: "\"\(element.name)\" is under the keyboard or a search bar and will not scroll out: close that first")
            }
            before = after.look
            t = (moved.center, moved, t.used)
            scrolled = true
        }
        return (before, t.point, t.element, t.used, scrolled)
    }

    /// The top of whatever lies over this spot and would take the touch instead: the keyboard, or
    /// a search bar floating over the bottom of a list (Settings does this; a row under it is
    /// still listed, and a tap there opens search).
    static func covered(_ element: Element, at point: CGPoint, in view: View) -> CGFloat? {
        if view.keyboard, point.y > view.floor - 8 { return view.floor }
        return view.elements.first {
            $0.kind == "searchfield" && $0.center.y > view.size.height * 0.75 && $0.id != element.id
                && $0.frame.insetBy(dx: -4, dy: -10).contains(point) && !$0.frame.insetBy(dx: -4, dy: -4).contains(element.frame)
        }?.frame.minY
    }

    /// The screen once `element` has stopped moving: in the same place for two reads running.
    private func resting(_ element: Element, near y: CGFloat) throws -> (look: Look, element: Element?) {
        var last: Element?
        let until = Date(timeIntervalSinceNow: 1.5)
        while true {
            // Two reads can match at the far end of a bounce, so the picture has to agree as well.
            still(within: 0.5, every: 0.08)
            screen.acted()
            let now = try look()
            let found = now.view.elements.filter { $0.kind == element.kind && $0.name == element.name }
                .min { abs($0.center.y - y) < abs($1.center.y - y) }
            if let found, let last, abs(found.center.y - last.center.y) < 2 {
                // A page easing into place eats the next touch, past the point where it can be seen moving.
                wait(0.35)
                return (now, found)
            }
            if Date() > until { return (now, found) }
            last = found
        }
    }

    /// What these words name above or below the screen: a control before text, then the nearest.
    private func furtherOff(_ words: [String], in view: View) -> Beyond? {
        guard let first = words.first, !first.hasPrefix("#"), Double(first) == nil else { return nil }
        var tries = [words]
        if words.count > 1, Double(words[words.count - 1]) != nil { tries.append(Array(words.dropLast())) }
        for one in tries {
            let wanted = Self.plain(one.joined(separator: " ")).trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
            var all = view.beyond.filter { Self.plain($0.name) == wanted }
            if all.isEmpty { all = view.beyond.filter { Self.plain($0.name).contains(wanted) } }
            if all.contains(where: { $0.rank < 2 }) { all = all.filter { $0.rank < 2 } }
            let middle = view.size.height / 2
            if let near = all.min(by: { abs($0.center.y - middle) < abs($1.center.y - middle) }) { return near }
        }
        return nil
    }

    /// One jump to it, however far down it is. A native list may answer yes and move nothing, so
    /// where it ended up is checked, and failing that the page is dragged by how far away it is.
    private func bring(_ far: Beyond, in view: View) -> Bool {
        let app = XCUIApplication(bundleIdentifier: screen.aim ?? screen.frontBundle())
        let matches = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", far.label))
        // A control and the words beside it share a label, and only one of them answers.
        for one in matches.allElementsBoundByIndex.prefix(4) where HandsPrivate.scrollToVisible(one) {
            let now = one.frame.midY
            if now > 0, now < view.floor, view.opening.map({ now > $0.minY && now < $0.maxY }) ?? true {
                screen.acted()
                return true
            }
        }
        // On unfolded Duo split-view or sidebar layouts, prefer the scroll pane whose horizontal
        // span actually owns `far.center.x` instead of blindly dragging the largest pane.
        let pane = view.opening
            ?? view.panes.first(where: { $0.minX <= far.center.x && far.center.x <= $0.maxX })
            ?? view.panes.first
            ?? CGRect(origin: .zero, size: view.size)
        let away = far.center.y - pane.midY
        issues = []
        do {
            try scrollWays(CGPoint(x: 0, y: away > 0 ? 1 : -1), at: CGPoint(x: pane.midX, y: pane.midY),
                           distance: abs(away), in: view)[0].make()
        } catch { return false }
        screen.acted()
        return true
    }

    // MARK: gestures

    /// A countdown pops the island open so its buttons can be pressed, and it then sits over the
    /// top right of the screen, where it swallows the tap that follows. A short push upward shuts it.
    private func closeIsland(over point: CGPoint, in view: View) throws -> Bool {
        let open = -popped.timeIntervalSinceNow < 8
        guard open, point.y < 220, point.x > view.size.width - 400 else { return false }
        popped = .distantPast
        let x = String(Int(view.size.width) - 138)
        _ = try stroke([x, "90", x, "40", x, "2"])
        wait(0.4)
        screen.acted()
        return true
    }

    func tap(_ words: [String]) throws -> String? {
        var (before, point, element, used, scrolled) = try aimed(words)
        // A tap by coordinates lands on the smallest thing drawn there.
        let meant = element ?? before.view.elements.filter { $0.frame.contains(point) }
            .min { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }
        // A planned `hold` just now already gave the owner their say.
        if let meant, let risk = Risk.of(meant.name, kind: meant.kind), -cleared.timeIntervalSinceNow > 5 {
            try guardRisk(risk, name: meant.name)
            // The screen may have moved while it counted.
            (before, point, element, used, scrolled) = try aimed(words)
        }
        cleared = .distantPast
        if try closeIsland(over: point, in: before.view) {
            (before, point, element, used, scrolled) = try aimed(words)
        }
        let t = (point: point, element: element, used: used)
        // Well short of a long press. A second, firmer press was tried once and never rescued a tap
        // in any recorded run; it only made a tap that changes nothing take seconds longer.
        var ways = [Way(name: "a tap") { try self.hold(t.point, 0.025, in: before.view) }]
        if let element = t.element, !element.name.isEmpty {
            ways.append(Way(name: "the accessibility element") { try self.live(element).tap() })
        }
        // A page that was just scrolled may still be easing into place. XCTest waits for that and
        // taps the thing where it has got to.
        if scrolled, let element = t.element, !element.name.isEmpty {
            ways.insert(Way(name: "the element after scrolling") {
                do { try self.live(element).tap() } catch { try self.hold(t.point, 0.025, in: before.view) }
            }, at: 0)
        }
        // A switch shows for itself: its value changes. A keyboard leaving is not it flipping.
        var proof: ((View) -> Bool)?
        var patience = Self.tapPatience
        // A text field has been tapped when it holds the cursor, or else typing goes somewhere else.
        if let e = t.element, ["textfield", "securefield", "searchfield", "textarea"].contains(e.kind) {
            // The cursor shows up at once, so a tap that missed need not be waited out.
            patience = 0.8
            proof = { view in
                let holding = view.elements.filter(\.focused)
                // Some apps report no cursor at all; the keyboard being up is then the sign.
                if holding.isEmpty { return view.keyboard }
                return holding.contains { $0.name == e.name || $0.frame.intersects(e.frame.insetBy(dx: -4, dy: -4)) }
            }
        }
        if let e = t.element, e.kind == "switch" {
            proof = { view in
                let alike = view.elements.filter { $0.kind == e.kind && $0.name == e.name }
                return alike.isEmpty || !alike.contains { $0.value == e.value && abs($0.center.y - e.center.y) < 60 }
            }
        }
        // A tab or row that is already chosen has nothing to change, so one tap is enough to say so.
        let chosen = t.element?.line.contains("  [selected]") == true
        // With no second tap to wait for, a short watch cannot press anything twice.
        if chosen { (ways, patience) = ([ways[0]], 0.15) }
        let note: String?
        do {
            note = try attempt(ways, from: before, patience: patience, proof: proof)
        } catch let error as ActError where error.unchanged && chosen {
            note = "it was already selected; nothing changed"
            sameAsBefore = true
        }
        // With the keyboard up, a touch elsewhere may only put it away. Say so; a second tap could send something twice.
        if note == nil, proof == nil, before.view.keyboard {
            let after = try screen.read()
            // Only what sat well above the keyboard: its own bar and what it covered come and go with it.
            let top = before.view.floor - 80
            func said(_ view: View) -> Set<String> { Set(view.elements.filter { !$0.helper && $0.frame.maxY < top }.map { "\($0.kind)|\($0.name)|\($0.value)" }) }
            if !after.keyboard, said(after).isSubset(of: said(before.view)) { return "only the keyboard closed; tap again if that was not the aim" }
        }
        return note
    }

    func doubleTap(_ words: [String]) throws -> String? {
        let (before, p, _, _, _) = try aimed(words)
        let ways = [0.1, 0.18].map { gap in
            Way(name: "a double tap \(gap)s apart") {
                let steps: [[[Double]]] = [[[p.x, p.y, 0], [p.x, p.y, 0.04]].map { $0.map { Double($0) } },
                                           [[p.x, p.y, 0.04 + gap], [p.x, p.y, 0.08 + gap]].map { $0.map { Double($0) } }]
                try self.touch(steps, in: before.view)
            }
        }
        return try attempt(ways, from: before, patience: Self.tapPatience)
    }

    func longPress(_ words: [String]) throws -> String? {
        let (before, point, element, used, _) = try aimed(words)
        let t = (point: point, element: element, used: used)
        let seconds = min(max(Double(words.dropFirst(t.used).first ?? "") ?? 0.9, 0.2), 10)
        let longer = min(max(seconds * 2, 1.8), 10)
        var ways = [seconds, longer].map { s in Way(name: "a \(s)s press") { try self.hold(t.point, s, in: before.view) } }
        if let element = t.element, !element.name.isEmpty {
            ways.append(Way(name: "a press on the accessibility element") { try self.live(element).press(forDuration: longer) })
        }
        return try attempt(ways, from: before, patience: Self.movePatience)
    }

    /// One press just long enough for an icon's menu. A longer second try, as `press` makes,
    /// would start moving the icons about.
    func iconMenu(_ words: [String]) throws {
        let (before, point, _, _, _) = try aimed(words)
        try hold(point, 0.8, in: before.view)
        wait(0.6)
    }

    /// Press, pick up, carry, drop.
    func drag(_ words: [String]) throws -> String? {
        let before = try look()
        let a = try target(words, in: before.view)
        let b = try target(Array(words.dropFirst(a.used)), in: before.view)
        let seconds = min(max(Double(words.dropFirst(a.used + b.used).first ?? "") ?? 0.6, 0.1), 8)
        return try attempt([
            Way(name: "a drag") { try self.slide(from: a.point, to: b.point, seconds: seconds, grip: 0.6, rest: 0.2, in: before.view) },
            Way(name: "a slower drag") { try self.slide(from: a.point, to: b.point, seconds: seconds * 2.5, grip: 1.3, rest: 0.4, in: before.view) },
        ], from: before, patience: Self.movePatience)
    }

    /// Drops points that lie on the line between their neighbours. Each point costs a frame, so a
    /// densely sampled curve draws the same and much sooner without them.
    static func thinned(_ p: [CGPoint], within tolerance: CGFloat = 0.8) -> [CGPoint] {
        guard p.count > 2 else { return p }
        let a = p[0], b = p[p.count - 1]
        let dx = b.x - a.x, dy = b.y - a.y, length = hypot(dx, dy)
        var far = 0, most: CGFloat = 0
        for i in 1..<(p.count - 1) {
            // A closed loop ends where it starts, so there is no line to measure from.
            let off = length < 0.001 ? hypot(p[i].x - a.x, p[i].y - a.y) : abs(dy * (p[i].x - a.x) - dx * (p[i].y - a.y)) / length
            if off > most { far = i; most = off }
        }
        guard most > tolerance else { return [a, b] }
        return thinned(Array(p[0...far]), within: tolerance).dropLast() + thinned(Array(p[far...]), within: tolerance)
    }

    /// A corner of 45 degrees or more, not the gentle bend of a curve.
    static func turns(_ a: CGPoint, _ b: CGPoint, _ c: CGPoint) -> Bool {
        let (ux, uy, vx, vy) = (b.x - a.x, b.y - a.y, c.x - b.x, c.y - b.y)
        return ux * vx + uy * vy < 0.71 * hypot(ux, uy) * hypot(vx, vy)
    }

    /// `stroke x y x y ... [| x y ...]`: for each part one finger down, through every point, then up.
    /// To draw or sign with.
    func stroke(_ words: [String]) throws -> String? {
        var strokes: [[[Double]]] = [], time = 0.0
        for part in words.split(separator: "|") {
            let n = part.compactMap { Double($0) }
            guard n.count == part.count, n.count >= 4, n.count % 2 == 0 else { throw ActError(why: "stroke needs x y pairs, two points or more") }
            let path = Self.thinned(stride(from: 0, to: n.count, by: 2).map { CGPoint(x: n[$0], y: n[$0 + 1]) })
            var steps = [[Double(path[0].x), Double(path[0].y), time]]
            for i in 1..<path.count {
                let (from, to) = (path[i - 1], path[i])
                // Points under 20 ms apart are played at once and the curve is lost (measured in the
                // simulator: 6, 12 and 18 point steps kept 6 moves of 30, 24 point steps kept all).
                time += max(0.022, Double(hypot(to.x - from.x, to.y - from.y)) / 1200)
                steps.append([Double(to.x), Double(to.y), time])
                // The app samples the finger about 60 times a second, so a turn it passes straight
                // through comes out cut off. Rest there long enough to be seen.
                if i + 1 < path.count, Self.turns(from, to, path[i + 1]) {
                    time += 0.022
                    steps.append([Double(to.x), Double(to.y), time])
                }
            }
            strokes.append(steps)
            time += 0.03
        }
        guard !strokes.isEmpty else { throw ActError(why: "stroke needs x y pairs, two points or more") }
        let view = try screen.read()
        try Self.within(view, strokes.flatMap { $0.map { CGPoint(x: $0[0], y: $0[1]) } })
        // Fine enough for a short thin line to show. Never drawn a second time.
        let before = pixels(display: view.display, width: 384)
        try reel.easing { try touch(strokes, in: view) }
        let until = Date(timeIntervalSinceNow: Self.movePatience)
        repeat {
            let now = pixels(display: view.display, width: 384)
            if zip(now, before).filter({ abs(Int($0) - Int($1)) > 12 }).count > 3 { return nil }
            wait(Self.poll)
        } while Date() < until
        throw ActError(why: "drawn, but the screen looks the same; is a drawing tool picked and the page under these points?",
                       unchanged: true)
    }

    /// `swipe left`, `swipe x y x y [seconds]`, or `swipe #id left` across one row or card.
    func swipe(_ words: [String]) throws -> String? {
        let before = try look()
        let view = before.view
        let size = view.size
        var from: CGPoint, to: CGPoint
        var seconds = 0.15
        var further: CGPoint?
        if let word = words.first, let unit = Self.direction(word) {
            // Across the main scrolling area when there is one: a screen's edges may belong to
            // the system's own controls, and a swipe that starts on them never reaches the pages.
            let whole = CGRect(origin: .zero, size: size)
            let box = view.panes.first { $0.width * $0.height > size.width * size.height / 2 }?.intersection(whole) ?? whole
            // A folded phone keeps its dock halfway down one side, where a sideways swipe would
            // start. Home pages turn from anywhere, so take the empty part lower down.
            let low = view.bundle == Screen.springboard && unit.y == 0
            let c = CGPoint(x: box.midX, y: low ? box.minY + box.height * 0.75 : box.midY)
            let d = CGPoint(x: unit.x * box.width * 0.35, y: unit.y * box.height * 0.25)
            from = CGPoint(x: c.x - d.x, y: c.y - d.y)
            to = CGPoint(x: c.x + d.x, y: c.y + d.y)
        } else {
            let a = try target(words, in: view)
            let rest = Array(words.dropFirst(a.used))
            if let word = rest.first, let unit = Self.direction(word) {
                // Across one row or card. Short on purpose: a full swipe of a row does its first
                // action, which is often delete. Pulled further only if the short one did nothing.
                let box = a.element?.frame ?? CGRect(x: a.point.x - 120, y: a.point.y - 20, width: 240, height: 40)
                let clamp = { (p: CGPoint) in
                    CGPoint(x: min(max(p.x, 24), size.width - 24), y: min(max(p.y, 60), size.height - 40))
                }
                func across(_ length: CGFloat) -> (CGPoint, CGPoint) {
                    // Start on the far side so the travel stays on the element.
                    let start = CGPoint(x: a.point.x - unit.x * length / 2, y: a.point.y - unit.y * length / 2)
                    return (clamp(start), clamp(CGPoint(x: start.x + unit.x * length, y: start.y + unit.y * length)))
                }
                let side = max(box.width, box.height)
                (from, to) = across(min(max(side * 0.3, 100), 150))
                // Leftward that action is delete, and there is no asking first, so it is not tried.
                further = unit.x < 0 ? nil : across(min(max(side * 0.8, 200), 600)).1
                seconds = rest.dropFirst().first.flatMap(Double.init) ?? 0.3
            } else {
                let b = try target(rest, in: view)
                (from, to) = (a.point, b.point)
                seconds = rest.dropFirst(b.used).first.flatMap(Double.init) ?? 0.2
            }
        }
        seconds = min(max(seconds, 0.05), 5)
        let slow = max(seconds * 3, 0.6)
        var ways = [
            Way(name: "a swipe") { try self.slide(from: from, to: to, seconds: seconds, rest: further == nil ? 0 : 0.15, in: view) },
            Way(name: "a slower swipe") { try self.slide(from: from, to: to, seconds: slow, rest: 0.1, in: view) },
        ]
        if let further {
            ways.append(Way(name: "a longer swipe") { try self.slide(from: from, to: further, seconds: slow, in: view) })
        }
        return try attempt(ways, from: before, patience: Self.movePatience)
    }

    /// As on the Mac: `scroll x y down 3` shows what is further down.
    /// `scroll to words` and `scroll to up words` scroll until something says them.
    /// `scroll top` jumps to the top (status-bar tap with upward flick fallback);
    /// `scroll bottom` scrolls down rapidly until the list settles.
    func scroll(_ words: [String], rest: String) throws -> String? {
        if words.first == "to" { return try reveal(rest) }
        if words.first == "top" { return try scrollToEdge(top: true) }
        if words.first == "bottom" { return try scrollToEdge(top: false) }
        let before = try look()
        var words = words
        let pane = before.view.opening ?? before.view.panes.first
        var at = CGPoint(x: pane?.midX ?? before.view.size.width / 2, y: pane?.midY ?? before.view.size.height / 2)
        if let first = words.first, Self.direction(first) == nil {
            let found = try target(words, in: before.view)
            at = found.point
            words.removeFirst(found.used)
        }
        guard let direction = words.first, let unit = Self.direction(direction) else {
            throw ActError(why: "scroll needs up, down, left or right")
        }
        let times = min(max(Double(words.dropFirst().first ?? "") ?? 3, 1), 10)
        return try attempt(scrollWays(unit, at: at, distance: times * 100, in: before.view), from: before, patience: Self.movePatience)
    }

    /// Jumps to the top (iOS status-bar tap with upward flick fallback) or scrolls rapidly to the bottom.
    private func scrollToEdge(top: Bool) throws -> String? {
        var before = try look()
        let view = before.view
        guard let pane = view.opening ?? view.panes.first else {
            sameAsBefore = true
            return "nothing on screen scrolls"
        }
        if top {
            let statusTap = CGPoint(x: pane.midX, y: 14)
            try? hold(statusTap, 0.04, in: view)
            screen.acted()
            if try changed(since: before, within: 0.45) {
                still(within: 0.9, every: 0.08)
                return "scrolled to top"
            }
        }
        let unit = CGPoint(x: 0, y: top ? -1 : 1)
        let at = CGPoint(x: pane.midX, y: pane.midY)
        var movedAny = false
        for _ in 0..<8 {
            if stopRequested() { break }
            let ways = scrollWays(unit, at: at, distance: 600, in: before.view)
            do {
                _ = try attempt([ways[0]], from: before, patience: 0.45)
                movedAny = true
                still(within: 0.5, every: 0.08)
                before = try look()
            } catch let error as ActError where error.unchanged {
                break
            }
        }
        if !movedAny {
            sameAsBefore = true
            return top ? "already at the top" : "already at the bottom"
        }
        return top ? "scrolled to top" : "scrolled to bottom"
    }

    /// Bounded desktop-parity `scroll_to` (`POST /scroll_to`): scrolls `down` or `up` up to
    /// `maxFlicks` (`1..12`), stopping immediately on `stopRequested()`, match, non-scrollable screen,
    /// or repeated `frameID` edge-stuck, returning fresh `frame` + matched `label`/`element_id`/`rect`.
    func scrollTo(text rawText: String, direction rawDir: String, maxFlicks rawMax: Int) throws -> [String: Any] {
        let wanted = rawText.trimmingCharacters(in: .whitespacesAndNewlines)
        let needle = Shot.plain(wanted)
        guard !needle.isEmpty else {
            throw ActError(why: "scroll_to needs non-empty text")
        }
        let dir = rawDir.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard dir == "down" || dir == "up" else {
            throw ActError(why: "scroll_to direction must be down or up")
        }
        let cappedFlicks = min(max(rawMax, 1), 12)
        let start = Date()
        screen.acted()
        let initial = try screen.read()
        var latest = initial

        func findVisible(in view: View) -> (label: String, elementID: Int?, rect: [Int]?)? {
            for el in view.elements where !el.helper {
                if Shot.plain(el.name).contains(needle) || Shot.plain(el.value).contains(needle) {
                    let r = el.frame
                    let label = el.name.isEmpty ? String(el.value.prefix(80)) : String(el.name.prefix(80))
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
            return nil
        }

        func hitReply(_ hit: (label: String, elementID: Int?, rect: [Int]?), view: View, flicks: Int) -> [String: Any] {
            let elapsed = Int(Date().timeIntervalSince(start) * 1000)
            screen.keep(view)
            screen.deliver(view)
            var reply: [String: Any] = [
                "ok": true,
                "found": true,
                "direction": dir,
                "flicks": flicks,
                "label": hit.label,
                "frame": view.frameID,
                "elapsed_ms": elapsed,
                "now": describeNow(before: initial, after: view, ms: elapsed),
                "ms": elapsed,
            ]
            if let eid = hit.elementID { reply["element_id"] = eid }
            if let rect = hit.rect { reply["rect"] = rect }
            return reply
        }

        if let hit = findVisible(in: latest) {
            return hitReply(hit, view: latest, flicks: 0)
        }

        guard let pane = latest.opening ?? latest.panes.first else {
            let elapsed = Int(Date().timeIntervalSince(start) * 1000)
            screen.deliver(latest)
            return [
                "ok": false,
                "found": false,
                "direction": dir,
                "flicks": 0,
                "stopped_reason": "not_scrollable",
                "failed": "scroll_to: nothing on screen scrolls",
                "frame": latest.frameID,
                "elapsed_ms": elapsed,
                "now": describeNow(before: initial, after: latest, ms: elapsed),
                "ms": elapsed,
            ]
        }

        let unit = CGPoint(x: 0, y: dir == "up" ? -1 : 1)
        let at = CGPoint(x: pane.midX, y: pane.midY)
        var stuckCount = 0

        for flick in 1...cappedFlicks {
            if stopRequested() {
                let elapsed = Int(Date().timeIntervalSince(start) * 1000)
                screen.deliver(latest)
                return [
                    "ok": false,
                    "found": false,
                    "direction": dir,
                    "flicks": flick - 1,
                    "stopped_reason": "stopped",
                    "failed": "scroll_to: stopped",
                    "frame": latest.frameID,
                    "elapsed_ms": elapsed,
                    "now": describeNow(before: initial, after: latest, ms: elapsed),
                    "ms": elapsed,
                ]
            }
            let prevFrame = latest.frameID
            let prevLines = latest.lines
            let ways = scrollWays(unit, at: at, distance: 460, in: latest)
            try ways[0].make()
            screen.acted()
            still(within: 0.45, every: 0.06)
            let next = try screen.read()
            if let hit = findVisible(in: next) {
                return hitReply(hit, view: next, flicks: flick)
            }
            if next.frameID == prevFrame && next.lines == prevLines {
                stuckCount += 1
                if stuckCount >= 2 {
                    let elapsed = Int(Date().timeIntervalSince(start) * 1000)
                    screen.deliver(next)
                    return [
                        "ok": false,
                        "found": false,
                        "direction": dir,
                        "flicks": flick,
                        "stopped_reason": "edge_stuck",
                        "failed": "scroll_to reached the \(dir == "up" ? "top" : "bottom") edge without finding \"\(wanted.prefix(60))\"",
                        "frame": next.frameID,
                        "elapsed_ms": elapsed,
                        "now": describeNow(before: initial, after: next, ms: elapsed),
                        "ms": elapsed,
                    ]
                }
            } else {
                stuckCount = 0
            }
            latest = next
        }

        let elapsed = Int(Date().timeIntervalSince(start) * 1000)
        screen.deliver(latest)
        return [
            "ok": false,
            "found": false,
            "direction": dir,
            "flicks": cappedFlicks,
            "stopped_reason": "max_flicks",
            "failed": "scroll_to did not find \"\(wanted.prefix(60))\" after \(cappedFlicks) flicks",
            "frame": latest.frameID,
            "elapsed_ms": elapsed,
            "now": describeNow(before: initial, after: latest, ms: elapsed),
            "ms": elapsed,
        ]
    }

    /// Frame-bound desktop-parity `drag` / `swipe` (`POST /drag` and `POST /swipe`):
    /// resolves `from` -> `to` (by `#id`, label, or coordinates) or directional swipe,
    /// clamps duration strictly to `0.1...3.0` s, enforces initial `frame` guard before
    /// touching the screen, checks permission alerts, and honors 0 ms `stopRequested()`.
    func dragAction(
        from rawFrom: String?,
        fromX: Int?,
        fromY: Int?,
        to rawTo: String?,
        toX: Int?,
        toY: Int?,
        direction rawDir: String?,
        duration rawDuration: Double?,
        swipe isSwipe: Bool,
        frame: String?
    ) throws -> [String: Any] {
        let mode = isSwipe ? "swipe" : "drag"
        let start = Date()
        if stopRequested() {
            return [
                "ok": false,
                "mode": mode,
                "stopped_reason": "stopped",
                "failed": "\(mode): stopped",
                "changed": false,
                "done": [String](),
                "ms": Int(Date().timeIntervalSince(start) * 1000),
            ]
        }
        clearMarks()
        reel.roll(on: screen.last?.display ?? HandsPrivate.display(of: screen.litScreen()), record: false)
        defer { reel.wrap() }
        screen.acted()
        let initial = try screen.read()
        let beforeFrame = initial.frameID
        if let frame, !frame.isEmpty, beforeFrame != frame {
            let said = "stale, nothing touched: " + (screen.seen[frame].map { initial.changed(from: $0) } ?? "not one this phone has shown")
            return [
                "ok": false,
                "mode": mode,
                "stopped_reason": "stale",
                "failed": String(said.prefix(190)),
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": Int(Date().timeIntervalSince(start) * 1000),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "mode": mode,
                "stopped_reason": "permission_alert",
                "failed": "the phone is asking its owner \"\(asked.prefix(90))\". Only they may answer that: tell them what it asks and stop",
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": Int(Date().timeIntervalSince(start) * 1000),
            ]
        }
        screen.keep(initial)
        let before = try look()
        let view = before.view
        let size = view.size
        let cleanFrom = rawFrom?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cleanTo = rawTo?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let cleanDir = rawDir?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? ""

        let fromPt: CGPoint
        let toPt: CGPoint
        let fromElement: Element?
        if cleanFrom.isEmpty && fromX == nil && fromY == nil && isSwipe, let unit = Self.direction(cleanDir) {
            let whole = CGRect(origin: .zero, size: size)
            let box = view.panes.first { $0.width * $0.height > size.width * size.height / 2 }?.intersection(whole) ?? whole
            let low = view.bundle == Screen.springboard && unit.y == 0
            let center = CGPoint(x: box.midX, y: low ? box.minY + box.height * 0.75 : box.midY)
            let delta = CGPoint(x: unit.x * box.width * 0.35, y: unit.y * box.height * 0.25)
            fromPt = CGPoint(x: center.x - delta.x, y: center.y - delta.y)
            toPt = CGPoint(x: center.x + delta.x, y: center.y + delta.y)
            fromElement = nil
        } else {
            if !cleanFrom.isEmpty {
                let resolved = try target(cleanFrom.split(separator: " ").map(String.init), in: view)
                fromPt = resolved.point
                fromElement = resolved.element
            } else if let fx = fromX, let fy = fromY {
                let pt = CGPoint(x: fx, y: fy)
                try Self.within(view, [pt])
                fromPt = pt
                fromElement = nil
            } else {
                throw ActError(why: "\(mode) needs from (target or from_x/from_y)")
            }

            if !cleanTo.isEmpty {
                let resolved = try target(cleanTo.split(separator: " ").map(String.init), in: view)
                toPt = resolved.point
            } else if let tx = toX, let ty = toY {
                let pt = CGPoint(x: tx, y: ty)
                try Self.within(view, [pt])
                toPt = pt
            } else if let unit = Self.direction(cleanDir) {
                let box = fromElement?.frame ?? CGRect(x: fromPt.x - 120, y: fromPt.y - 20, width: 240, height: 40)
                let side = max(box.width, box.height)
                let travel = min(max(side * 0.45, 110), 220)
                let clampPt = { (p: CGPoint) in
                    CGPoint(x: min(max(p.x, 24), size.width - 24), y: min(max(p.y, 60), size.height - 40))
                }
                toPt = clampPt(CGPoint(x: fromPt.x + unit.x * travel, y: fromPt.y + unit.y * travel))
            } else {
                throw ActError(why: "\(mode) needs to (target, to_x/to_y, or direction)")
            }
        }

        let defaultDuration = isSwipe ? 0.2 : 0.45
        let clampedDuration: Double
        if let rawDuration, rawDuration.isFinite {
            clampedDuration = min(max(rawDuration, 0.1), 3.0)
        } else {
            clampedDuration = defaultDuration
        }

        if stopRequested() {
            return [
                "ok": false,
                "mode": mode,
                "stopped_reason": "stopped",
                "failed": "\(mode): stopped",
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "changed": false,
                "done": [String](),
                "ms": Int(Date().timeIntervalSince(start) * 1000),
            ]
        }

        Pill.say("working", isSwipe ? "Swiping" : "Dragging")
        let slowDuration = min(max(clampedDuration * 2.0, isSwipe ? 0.45 : 0.8), 3.0)
        let ways: [Way] = isSwipe
            ? [
                Way(name: "a swipe") { try self.slide(from: fromPt, to: toPt, seconds: clampedDuration, grip: 0, rest: 0.1, in: view) },
                Way(name: "a slower swipe") { try self.slide(from: fromPt, to: toPt, seconds: slowDuration, grip: 0, rest: 0.15, in: view) },
            ]
            : [
                Way(name: "a drag") { try self.slide(from: fromPt, to: toPt, seconds: clampedDuration, grip: 0.35, rest: 0.15, in: view) },
                Way(name: "a slower drag") { try self.slide(from: fromPt, to: toPt, seconds: slowDuration, grip: 0.7, rest: 0.25, in: view) },
            ]

        let label = "\(mode) \(Int(fromPt.x.rounded())),\(Int(fromPt.y.rounded())) -> \(Int(toPt.x.rounded())),\(Int(toPt.y.rounded())) (\(String(format: "%.2f", clampedDuration))s)"
        var note: String?
        var failed: String?
        var stoppedReason: String?
        do {
            note = try attempt(ways, from: before, patience: Self.movePatience)
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "\(mode): stopped"
            }
        } catch let error as ActError {
            if stopRequested() {
                stoppedReason = "stopped"
                failed = "\(mode): stopped"
            } else {
                stoppedReason = error.unchanged ? "unchanged" : "step_failed"
                failed = "\(mode): \(error.why)"
            }
        }

        let acted = Date()
        if failed == nil {
            still(within: 0.6, every: 0.06)
        }
        let after = try (failed != nil || stopRequested() ? (screen.justRead() ?? screen.read()) : settled(since: acted, before: initial))
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        let elapsed = Int(Date().timeIntervalSince(start) * 1000)
        var reply: [String: Any] = [
            "ok": failed == nil,
            "mode": mode,
            "from": [Int(fromPt.x.rounded()), Int(fromPt.y.rounded())],
            "to": [Int(toPt.x.rounded()), Int(toPt.y.rounded())],
            "duration_s": clampedDuration,
            "frame": after.frameID,
            "before_frame": beforeFrame,
            "changed": changed,
            "done": failed == nil ? [label] : [String](),
            "act_ms": Int(acted.timeIntervalSince(start) * 1000),
            "now": describeNow(before: initial, after: after, ms: Int(max(acted, after.at).timeIntervalSince(acted) * 1000)),
            "ms": elapsed,
        ]
        if let stoppedReason { reply["stopped_reason"] = stoppedReason }
        if let failed { reply["failed"] = String(failed.prefix(300)) }
        if let note, !note.isEmpty { reply["notes"] = [note] }
        if reel.count > 2 { reply["frames"] = reel.count }
        return reply
    }

    /// Bounded multi-scroll list/feed collector (`POST /collect_list`) matching desktop list harvesting.
    /// Deduplicates items across flicks, masks any secure/password field fail-closed, respects 0 ms
    /// stopRequested(), frame guard, permission alerts, app drift, and edge-stuck detection.
    func collectListAction(
        direction rawDir: String,
        maxFlicks rawMaxFlicks: Int,
        maxItems rawMaxItems: Int,
        frame: String? = nil
    ) throws -> [String: Any] {
        let dir = rawDir.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard dir == "down" || dir == "up" else {
            throw ActError(why: "collect_list direction must be down or up")
        }
        let maxFlicks = min(max(rawMaxFlicks, 1), 10)
        let maxItems = min(max(rawMaxItems, 1), 200)
        let start = Date()
        let elapsedMs = { Int(Date().timeIntervalSince(start) * 1000) }
        if stopRequested() {
            return [
                "ok": false,
                "direction": dir,
                "items": [[String: Any]](),
                "count": 0,
                "flicks": 0,
                "stopped_reason": "stopped",
                "failed": "collect_list: stopped",
                "ms": elapsedMs(),
            ]
        }
        screen.acted()
        var latest = try screen.read()
        screen.keep(latest)
        let initialBundle = latest.bundle
        let beforeFrame = latest.frameID
        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "direction": dir,
                "items": [[String: Any]](),
                "count": 0,
                "flicks": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "before_frame": expected,
                "failed": "collect_list: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": elapsedMs(),
            ]
        }
        if let asked = Risk.permission(latest.openings) {
            return [
                "ok": false,
                "direction": dir,
                "items": [[String: Any]](),
                "count": 0,
                "flicks": 0,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "before_frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": elapsedMs(),
            ]
        }

        var seenKeys: Set<String> = []
        var items: [[String: Any]] = []
        var maskedSecureFields = 0

        func collectVisible(from view: View) {
            for el in view.elements where !el.helper && el.center.y < view.floor {
                let isSecure = el.secure || el.kind == "securefield"
                if el.name.isEmpty && el.value.isEmpty && !isSecure {
                    continue
                }
                let safeVal = isSecure ? "[masked]" : String(el.value.prefix(240))
                let dedupKey = "\(el.kind)|\(el.name)|\(isSecure ? "<secure>" : safeVal)"
                guard seenKeys.insert(dedupKey).inserted else { continue }
                if isSecure {
                    maskedSecureFields += 1
                }
                guard items.count < maxItems else { continue }
                var row: [String: Any] = [
                    "id": el.id,
                    "kind": el.kind,
                    "name": String(el.name.prefix(120)),
                    "rect": [
                        Int(el.frame.minX.rounded()),
                        Int(el.frame.minY.rounded()),
                        Int(el.frame.width.rounded()),
                        Int(el.frame.height.rounded()),
                    ],
                ]
                if isSecure {
                    row["secure"] = true
                    row["value"] = "[masked]"
                } else if !safeVal.isEmpty {
                    row["value"] = safeVal
                }
                items.append(row)
            }
        }

        collectVisible(from: latest)
        if items.count >= maxItems {
            screen.deliver(latest)
            return [
                "ok": true,
                "direction": dir,
                "items": items,
                "count": items.count,
                "flicks": 0,
                "stopped_reason": "max_items",
                "masked_secure_fields": maskedSecureFields,
                "frame": latest.frameID,
                "before_frame": beforeFrame,
                "window": latest.header,
                "ms": elapsedMs(),
            ]
        }

        guard let pane = latest.opening ?? latest.panes.first else {
            screen.deliver(latest)
            return [
                "ok": true,
                "direction": dir,
                "items": items,
                "count": items.count,
                "flicks": 0,
                "stopped_reason": "not_scrollable",
                "masked_secure_fields": maskedSecureFields,
                "frame": latest.frameID,
                "before_frame": beforeFrame,
                "window": latest.header,
                "ms": elapsedMs(),
            ]
        }

        let unit = CGPoint(x: 0, y: dir == "up" ? -1 : 1)
        var flicks = 0
        var unchangedStreak = 0
        var noNewStreak = 0
        var stoppedReason = "max_flicks"

        for _ in 1...maxFlicks {
            if stopRequested() {
                screen.deliver(latest)
                return [
                    "ok": false,
                    "direction": dir,
                    "items": items,
                    "count": items.count,
                    "flicks": flicks,
                    "stopped_reason": "stopped",
                    "failed": "collect_list: stopped",
                    "masked_secure_fields": maskedSecureFields,
                    "frame": latest.frameID,
                    "before_frame": beforeFrame,
                    "window": latest.header,
                    "ms": elapsedMs(),
                ]
            }
            let activePane = latest.opening ?? latest.panes.first ?? pane
            let box = activePane.intersection(CGRect(x: 0, y: 0, width: latest.size.width, height: latest.floor))
            guard box.height >= 40 else {
                stoppedReason = "not_scrollable"
                break
            }
            issues = []
            try scrollWays(unit, at: CGPoint(x: box.midX, y: box.midY), distance: box.height * 0.68, in: latest)[0].make()
            flicks += 1
            still(within: 0.5, every: 0.06)
            let next = try settled(since: Date(), before: latest)
            if let asked = Risk.permission(next.openings) {
                screen.deliver(next)
                return [
                    "ok": false,
                    "direction": dir,
                    "items": items,
                    "count": items.count,
                    "flicks": flicks,
                    "stopped_reason": "permission_alert",
                    "failed": "permission alert open: \(asked.prefix(90))",
                    "masked_secure_fields": maskedSecureFields,
                    "frame": next.frameID,
                    "before_frame": beforeFrame,
                    "window": next.header,
                    "ms": elapsedMs(),
                ]
            }
            if next.bundle != initialBundle {
                latest = next
                screen.keep(latest)
                stoppedReason = "app_drifted"
                break
            }
            let sameScreen = next.frameID == latest.frameID && next.lines == latest.lines
            let countBefore = items.count
            collectVisible(from: next)
            latest = next
            screen.keep(latest)
            if items.count >= maxItems {
                stoppedReason = "max_items"
                break
            }
            if sameScreen {
                unchangedStreak += 1
                if unchangedStreak >= 2 {
                    stoppedReason = "edge_stuck"
                    break
                }
            } else {
                unchangedStreak = 0
            }
            if items.count == countBefore {
                noNewStreak += 1
                if noNewStreak >= 2 {
                    stoppedReason = "edge_stuck"
                    break
                }
            } else {
                noNewStreak = 0
            }
        }

        screen.deliver(latest)
        return [
            "ok": true,
            "direction": dir,
            "items": items,
            "count": items.count,
            "flicks": flicks,
            "stopped_reason": stoppedReason,
            "masked_secure_fields": maskedSecureFields,
            "frame": latest.frameID,
            "before_frame": beforeFrame,
            "window": latest.header,
            "ms": elapsedMs(),
        ]
    }

    private func scrollWays(_ unit: CGPoint, at: CGPoint, distance: Double, in view: View) -> [Way] {
        func way(_ name: String, _ length: Double, _ seconds: Double) -> Way {
            Way(name: name) {
                let size = view.size
                let room = (unit.x != 0 ? size.width : min(size.height, view.floor)) * 0.6
                let d = min(length, room)
                var from = CGPoint(x: at.x + unit.x * d / 2, y: at.y + unit.y * d / 2)
                var to = CGPoint(x: at.x - unit.x * d / 2, y: at.y - unit.y * d / 2)
                // Keep both ends away from the edges, where the system takes the gesture.
                let inside = { (a: inout CGFloat, b: inout CGFloat, limit: CGFloat) in
                    let shift = max(0, 60 - min(a, b)) - max(0, max(a, b) - (limit - 60))
                    a += shift
                    b += shift
                }
                inside(&from.x, &to.x, size.width)
                inside(&from.y, &to.y, min(size.height, view.floor + 40))
                let travel = hypot(from.x - to.x, from.y - to.y)
                let along = unit.x != 0 ? size.width : size.height
                let word = unit.y > 0 ? "down" : unit.y < 0 ? "up" : unit.x > 0 ? "right" : "left"
                // The list does not stop where the finger does: a quick swipe leaves it coasting. Measured
                // on the simulator against a list that logged its own offset, a 0.3 s swipe moved the
                // content about 2.27 times the finger travel, which fits travel * (1 + 0.38 / seconds).
                // Slower than about 500 points a second it does not coast at all, and stops a little short.
                let carried = travel / max(0.1, seconds) >= 500 ? travel * (1 + 0.38 / max(0.1, seconds)) : travel * 0.85
                self.moved = "\(word) \(Int((carried / max(1, along) * 100).rounded()))"
                // Resting before lifting stops the list from coasting on.
                try self.slide(from: from, to: to, seconds: seconds, rest: 0.15, in: view)
            }
        }
        return [way("a scroll", distance, 0.3), way("a longer, slower scroll", distance * 1.5, 0.7)]
    }

    private func reveal(_ rest: String) throws -> String? {
        var words = rest.split(separator: " ").map(String.init).dropFirst()
        var first = CGPoint(x: 0, y: 1)
        if words.count > 1, let unit = words.first.flatMap(Self.direction) {
            first = unit
            words = words.dropFirst()
        }
        let wanted = words.joined(separator: " ").lowercased()
        guard !wanted.isEmpty else { throw ActError(why: "scroll to needs the words to look for") }
        var moves = 0
        let deadline = Date(timeIntervalSinceNow: 45)
        // Nothing moved when every place on screen is as it was and nothing that stayed has shifted. Words
        // alone do not count: a page that reloads at its top writes new ones in the same places.
        func still(_ a: View, _ b: View) -> Bool {
            func places(_ view: View) -> [String: Set<String>] {
                var all: [String: Set<String>] = [:]
                for e in view.elements where e.center.y > 60 {
                    all["\(e.kind)|\(e.name)", default: []].insert("\(Int(e.center.x))|\(Int(e.center.y / 4))")
                }
                return all
            }
            let (was, now) = (places(a), places(b))
            func spots(_ all: [String: Set<String>]) -> Set<String> { all.values.reduce(into: []) { $0.formUnion($1) } }
            return spots(was) == spots(now) && now.allSatisfy { was[$0.key] == nil || was[$0.key] == $0.value }
        }
        var view = try screen.read()
        func hit(_ view: View) -> Element? {
            let hits = view.elements.filter {
                (Shot.says($0.name, wanted) || Shot.says($0.value, wanted)) && $0.center.y < view.floor
            }
            return hits.first(where: { $0.name.lowercased() == wanted }) ?? hits.first
        }
        // A page that already says where it is can be asked to go there.
        for _ in 0..<4 where hit(view) == nil {
            guard let far = furtherOff(words.map { String($0) }, in: view), bring(far, in: view) else { break }
            view = try settled(since: Date(), before: nil)
            if let there = hit(view) {
                screen.deliver(view)
                return "jumped to it: \(there.line)"
            }
        }
        let panes = view.opening.map { [$0] } ?? (view.panes.isEmpty ? [CGRect(origin: .zero, size: view.size)] : view.panes)
        for pane in panes {
            for unit in [first, CGPoint(x: -first.x, y: -first.y)] {
                while true {
                    let hits = view.elements.filter {
                        (Shot.says($0.name, wanted) || Shot.says($0.value, wanted)) && $0.center.y < view.floor
                    }
                    if let hit = hits.first(where: { $0.name.lowercased() == wanted }) ?? hits.first {
                        screen.deliver(view)
                        return "found after \(moves) scrolls: \(hit.line)"
                    }
                    guard moves < 40, Date() < deadline, !stopRequested() else { break }
                    let box = pane.intersection(CGRect(x: 0, y: 0, width: view.size.width, height: view.floor))
                    issues = []
                    try scrollWays(unit, at: CGPoint(x: box.midX, y: box.midY),
                                   distance: (unit.x == 0 ? box.height : box.width) * 0.7, in: view)[0].make()
                    moves += 1
                    let after = try settled(since: Date(), before: nil)
                    let ended = still(after, view)
                    view = after
                    // Nothing moved: this is the end this way.
                    if ended { break }
                }
            }
        }
        screen.deliver(view)
        throw ActError(why: "nothing saying \"\(wanted)\" came into view after \(moves) scrolls")
    }

    /// Drag down from near the top and hold, which is what asks a list to reload.
    func refresh() throws -> String? {
        let before = try look()
        let size = before.view.size
        func pull(_ name: String, _ top: Double, _ bottom: Double, _ seconds: Double) -> Way {
            Way(name: name) {
                try self.slide(from: CGPoint(x: size.width / 2, y: size.height * top),
                               to: CGPoint(x: size.width / 2, y: size.height * bottom),
                               seconds: seconds, rest: 0.4, in: before.view)
            }
        }
        let note = try attempt([pull("a pull", 0.3, 0.8, 0.5), pull("a longer pull", 0.22, 0.95, 1.0)],
                               from: before, patience: Self.tapPatience)
        // The page moving under the finger is not a reload. Say which of the two can be seen.
        wait(0.6)
        let same = try screen.read().lines == before.view.lines
        return same ? "pulled down and let go; the screen reads as it did, so a reload is not confirmed" : note
    }

    /// `pinch 2` spreads two fingers, `pinch 0.5` closes them; `pinch x y 2` or `pinch #id 2` says where.
    /// `rotate 90` turns two fingers clockwise.
    func twoFingers(_ words: [String], turning: Bool) throws -> String? {
        let before = try look()
        let view = before.view
        var words = words
        var centre = CGPoint(x: view.size.width / 2, y: view.size.height / 2)
        var element: Element?
        if words.count > 1 {
            let t = try target(words, in: view)
            (centre, element) = (t.point, t.element)
            words.removeFirst(t.used)
        }
        guard let amount = words.first.flatMap(Double.init), turning ? amount != 0 : amount > 0 else {
            throw ActError(why: turning ? "rotate needs degrees" : "pinch needs a scale above 0")
        }
        let reach = min(view.size.width, view.size.height) * 0.3
        let stroke = { (angle: Double, radius: Double, at: Double) -> [Double] in
            [Double(centre.x) + cos(angle) * radius, Double(centre.y) + sin(angle) * radius, at]
        }
        func fingers(_ seconds: Double) throws {
            let count = 8
            let strokes: [[[Double]]] = [0.0, Double.pi].map { side in
                var path: [[Double]] = []
                for i in 0...count {
                    let done = Double(i) / Double(count)
                    let angle = side + (turning ? amount * .pi / 180 * done : 0)
                    let wide = turning ? reach * 0.7 : (amount >= 1 ? max(reach / amount, 20) : reach)
                    let far = turning ? wide : min(max(wide * amount, 12), reach * 1.4)
                    path.append(stroke(angle, wide + (far - wide) * done, seconds * done))
                }
                path.append(path[count].enumerated().map { $0.offset == 2 ? $0.element + 0.1 : $0.element })
                return path
            }
            try touch(strokes, in: view)
        }
        let element2: () throws -> XCUIElement = {
            if let element { return try self.live(element) }
            return XCUIApplication(bundleIdentifier: self.screen.aim ?? self.screen.frontBundle())
        }
        let name = turning ? "a turn" : "a pinch"
        return try attempt([
            Way(name: name) { try fingers(0.4) },
            Way(name: "a slower one") { try fingers(1.0) },
            Way(name: "XCTest's own gesture") {
                if turning {
                    try element2().rotate(amount * .pi / 180, withVelocity: amount > 0 ? 1 : -1)
                } else {
                    try element2().pinch(withScale: amount, velocity: amount > 1 ? 1 : -1)
                }
            },
        ], from: before, patience: Self.movePatience)
    }

    // MARK: system gestures

    private func edge(_ name: String, from: CGPoint, to: CGPoint, seconds: Double, rest: Double, in view: View) -> Way {
        Way(name: name) { try self.slide(from: from, to: to, seconds: seconds, rest: rest, in: view) }
    }

    func system(_ what: String) throws -> String? {
        let before = try look()
        let view = before.view
        let (w, h) = (view.size.width, view.size.height)
        switch what {
        case "back":
            var ways = [
                edge("an edge swipe", from: CGPoint(x: 1, y: h / 2), to: CGPoint(x: w * 0.8, y: h / 2), seconds: 0.25, rest: 0, in: view),
                edge("a slower edge swipe", from: CGPoint(x: 1, y: h / 2), to: CGPoint(x: w * 0.9, y: h / 2), seconds: 0.7, rest: 0.1, in: view),
            ]
            // The standard navigation button says exactly what back means here, so it goes first.
            // Unfolded it can sit in the side toolbar under the plain name.
            if let button = view.elements.first(where: { $0.name == "BackButton" })
                ?? view.elements.first(where: { $0.kind == "button" && $0.name == "Back" }) {
                ways.insert(Way(name: "the back button") { try self.hold(button.center, 0.05, in: view) }, at: 0)
            }
            // Apps that turn the gesture off still have a button.
            ways.append(Way(name: "the navigation bar button") {
                let app = XCUIApplication(bundleIdentifier: self.screen.aim ?? self.screen.frontBundle())
                let named = app.buttons["BackButton"].firstMatch
                let button = named.exists ? named : app.navigationBars.buttons.firstMatch
                guard button.exists else { throw ActError(why: "no back button") }
                button.tap()
            })
            // Going back always changes what is listed. A moved picture alone (a banner, a swipe
            // that only nudged the page) is not it.
            return try attempt(ways, from: before, patience: Self.tapPatience) { $0.lines != view.lines || $0.bundle != view.bundle }
        case "home":
            // Bringing the home screen forward works where the simulated Home button does not.
            let up = edge("a swipe up from the bottom edge", from: CGPoint(x: w / 2, y: h - 1),
                          to: CGPoint(x: w / 2, y: h * 0.3), seconds: 0.25, rest: 0, in: view)
            let button = Way(name: "the Home button") { XCUIDevice.shared.press(.home) }
            // Over the home screen itself (switcher, a pulled down panel) there is no app to leave:
            // the swipe or bringing the home screen forward closes what is on top. The simulated
            // button alone did not on a folding phone.
            let front = Way(name: "the home screen") { try self.open(Screen.springboard) }
            // On the home screen already, one swipe closes whatever lies over it (the switcher, a
            // panel, a folder). When that changes nothing there was nothing to leave, which is no failure.
            if view.bundle == Screen.springboard {
                // A folding phone's open folder ignores the swipe. A touch beside it closes it: across
                // the screen from its title, where nothing under the blur can be pressed.
                func folder(_ v: View) -> Element? { v.elements.first { $0.name.hasSuffix(", Folder name") } }
                if let title = folder(view) {
                    let x = title.center.x < w / 2 ? w * 0.85 : w * 0.15
                    let beside = Way(name: "a tap beside the folder") { try self.hold(CGPoint(x: x, y: h * 0.75), 0.05, in: view) }
                    return try attempt([beside, up], from: before, patience: Self.movePatience) { folder($0) == nil }
                }
                do {
                    _ = try attempt([up], from: before, patience: Self.movePatience)
                } catch let error as ActError where error.unchanged {}
                return nil
            }
            return try attempt([front, up, button], from: before, patience: Self.movePatience)
        case "switcher":
            let bottom = CGPoint(x: w / 2, y: h - 1)
            return try attempt([
                edge("a swipe up and hold", from: bottom, to: CGPoint(x: w / 2, y: h * 0.55), seconds: 0.4, rest: 0.6, in: view),
                edge("a slower one", from: bottom, to: CGPoint(x: w / 2, y: h * 0.45), seconds: 0.8, rest: 1.0, in: view),
            ], from: before, patience: Self.tapPatience)
        case "notifications", "control":
            let x = what == "control" ? w - 24 : w * 0.2
            return try attempt([
                edge("a swipe from the top", from: CGPoint(x: x, y: 1), to: CGPoint(x: x, y: h * 0.75), seconds: 0.3, rest: 0, in: view),
                edge("a slower one", from: CGPoint(x: x, y: 1), to: CGPoint(x: x, y: h * 0.9), seconds: 0.8, rest: 0.1, in: view),
            ], from: before, patience: Self.tapPatience)
        default:
            throw ActError(why: "Pilot does not know this move")
        }
    }

    static func direction(_ word: String) -> CGPoint? {
        switch word {
        case "up": CGPoint(x: 0, y: -1)
        case "down": CGPoint(x: 0, y: 1)
        case "left": CGPoint(x: -1, y: 0)
        case "right": CGPoint(x: 1, y: 0)
        default: nil
        }
    }

    /// Smart Element Finder (`POST /find_element`):
    /// searches the UI tree by `query`, `role`, and/or `identifier` with optional bounded
    /// `auto_scroll` (`0..=5` flicks) to locate off-screen items in one call without downloading
    /// multiple full snapshots. Enforces fail-closed `[masked]` on `isSecureTextEntry` (never
    /// matches raw password values), `0 ms` `stopRequested()`, stale `frame`, and `permission_alert`.
    func findElementAction(
        query rawQuery: String?,
        role rawRole: String?,
        identifier rawIdentifier: String?,
        autoScroll rawAutoScroll: Int?,
        direction rawDir: String?,
        maxMatches rawMaxMatches: Int?,
        frame: String? = nil
    ) throws -> [String: Any] {
        let queryNorm = Shot.plain(rawQuery?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "")
        let roleNorm = Shot.plain(rawRole?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "")
        let idNorm = Shot.plain(rawIdentifier?.trimmingCharacters(in: .whitespacesAndNewlines) ?? "")
        guard !queryNorm.isEmpty || !roleNorm.isEmpty || !idNorm.isEmpty else {
            throw ActError(why: "find_element needs at least one of query, role, or identifier")
        }
        let dir = (rawDir ?? "down").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard dir == "down" || dir == "up" else {
            throw ActError(why: "find_element direction must be down or up")
        }
        let maxScrolls = min(max(rawAutoScroll ?? 0, 0), 5)
        let maxMatches = min(max(rawMaxMatches ?? 10, 1), 20)
        let start = Date()
        let elapsedMs = { Int(Date().timeIntervalSince(start) * 1000) }

        if stopRequested() {
            return [
                "ok": false,
                "found": false,
                "matches": [[String: Any]](),
                "count": 0,
                "scrolls_performed": 0,
                "stopped_reason": "stopped",
                "failed": "find_element: stopped",
                "ms": elapsedMs(),
            ]
        }

        screen.acted()
        var latest = try screen.read()
        screen.keep(latest)
        let initialBundle = latest.bundle
        let beforeFrame = latest.frameID

        if let expected = frame?.trimmingCharacters(in: .whitespacesAndNewlines),
           !expected.isEmpty,
           beforeFrame != expected {
            return [
                "ok": false,
                "found": false,
                "matches": [[String: Any]](),
                "count": 0,
                "scrolls_performed": 0,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "find_element: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": elapsedMs(),
            ]
        }
        if let asked = Risk.permission(latest.openings) {
            return [
                "ok": false,
                "found": false,
                "matches": [[String: Any]](),
                "count": 0,
                "scrolls_performed": 0,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": elapsedMs(),
            ]
        }

        // Fail-closed matcher: NEVER inspects raw `value` of `isSecureTextEntry` / `securefield`.
        func scan(_ view: View) -> (matches: [[String: Any]], maskedCount: Int) {
            var out: [[String: Any]] = []
            var maskedCount = 0
            for el in view.elements where !el.helper {
                let isSecure = el.secure || el.kind == "securefield"
                if isSecure { maskedCount += 1 }
                if !roleNorm.isEmpty {
                    let k = Shot.plain(el.kind)
                    if k != roleNorm && !k.contains(roleNorm) { continue }
                }
                if !idNorm.isEmpty {
                    let elID = Shot.plain(el.identifier)
                    let elName = Shot.plain(el.name)
                    if !(elID.contains(idNorm) || elName.contains(idNorm)) { continue }
                }
                if !queryNorm.isEmpty {
                    let nameHit = Shot.plain(el.name).contains(queryNorm)
                    let idHit = Shot.plain(el.identifier).contains(queryNorm)
                    let valHit = !isSecure && Shot.plain(el.value).contains(queryNorm)
                    if !(nameHit || idHit || valHit) { continue }
                }
                let r = el.frame
                let safeVal = isSecure ? "[masked]" : String(el.value.prefix(240))
                var entry: [String: Any] = [
                    "element_id": el.id,
                    "kind": el.kind,
                    "label": String(el.name.prefix(120)),
                    "identifier": String(el.identifier.prefix(120)),
                    "value": safeVal,
                    "is_secure": isSecure,
                    "rect": [
                        Int(r.origin.x.rounded()),
                        Int(r.origin.y.rounded()),
                        Int(r.size.width.rounded()),
                        Int(r.size.height.rounded()),
                    ],
                    "center": [Int(el.center.x.rounded()), Int(el.center.y.rounded())],
                    "line": isSecure ? "(\(Int(el.center.x)),\(Int(el.center.y))) securefield \"\(el.name.prefix(80))\" [id:\(el.id)] [value:\"[masked]\"]" : el.line,
                ]
                if el.focused { entry["focused"] = true }
                out.append(entry)
                if out.count >= maxMatches { break }
            }
            return (out, maskedCount)
        }

        var (matches, maskedTotal) = scan(latest)
        var scrollsPerformed = 0
        var stoppedReason: String?

        if matches.isEmpty && maxScrolls > 0 {
            // Fast path: if the target already exists off-screen in `view.beyond`, jump directly
            // via `HandsPrivate.scrollToVisible` (`bring`) before falling back to multi-flick drags.
            let needle = !queryNorm.isEmpty ? queryNorm : idNorm
            if !needle.isEmpty, !latest.beyond.isEmpty {
                var beyondHits = latest.beyond.filter { far in
                    if !roleNorm.isEmpty {
                        let fk = Shot.plain(far.kind)
                        if fk != roleNorm && !fk.contains(roleNorm) { return false }
                    }
                    let fn = Shot.plain(far.name)
                    let fl = Shot.plain(far.label)
                    return fn.contains(needle) || fl.contains(needle)
                }
                let exactHits = beyondHits.filter { Shot.plain($0.name) == needle || Shot.plain($0.label) == needle }
                if !exactHits.isEmpty { beyondHits = exactHits }
                if beyondHits.contains(where: { $0.rank < 2 }) {
                    beyondHits = beyondHits.filter { $0.rank < 2 }
                }
                let midY = latest.size.height / 2
                if let far = beyondHits.min(by: { abs($0.center.y - midY) < abs($1.center.y - midY) }),
                   !stopRequested(),
                   bring(far, in: latest) {
                    scrollsPerformed += 1
                    still(within: 0.12, every: 0.06)
                    let next = try screen.read()
                    if let asked = Risk.permission(next.openings) {
                        screen.deliver(next)
                        return [
                            "ok": false,
                            "found": false,
                            "matches": [[String: Any]](),
                            "count": 0,
                            "scrolls_performed": scrollsPerformed,
                            "masked_secure_fields": maskedTotal,
                            "stopped_reason": "permission_alert",
                            "failed": "permission alert open: \(asked.prefix(90))",
                            "bundle": next.bundle,
                            "frame": next.frameID,
                            "frame_id": next.frameID,
                            "before_frame": beforeFrame,
                            "ms": elapsedMs(),
                        ]
                    }
                    latest = next
                    screen.keep(latest)
                    if next.bundle != initialBundle {
                        stoppedReason = "app_drifted"
                    } else {
                        let scanned = scan(latest)
                        maskedTotal = max(maskedTotal, scanned.maskedCount)
                        if !scanned.matches.isEmpty {
                            matches = scanned.matches
                        }
                    }
                }
            }
        }

        if matches.isEmpty && stoppedReason == nil && scrollsPerformed < maxScrolls {
            guard let initialPane = latest.opening ?? latest.panes.first else {
                stoppedReason = "not_scrollable"
                screen.deliver(latest)
                return [
                    "ok": true,
                    "found": false,
                    "matches": matches,
                    "count": 0,
                    "scrolls_performed": scrollsPerformed,
                    "masked_secure_fields": maskedTotal,
                    "stopped_reason": stoppedReason ?? "not_found",
                    "bundle": latest.bundle,
                    "frame": latest.frameID,
                    "frame_id": latest.frameID,
                    "before_frame": beforeFrame,
                    "ms": elapsedMs(),
                ]
            }
            let unit = CGPoint(x: 0, y: dir == "up" ? -1 : 1)
            var stuckStreak = 0
            for _ in (scrollsPerformed + 1)...maxScrolls {
                if stopRequested() {
                    screen.deliver(latest)
                    return [
                        "ok": false,
                        "found": false,
                        "matches": [[String: Any]](),
                        "count": 0,
                        "scrolls_performed": scrollsPerformed,
                        "masked_secure_fields": maskedTotal,
                        "stopped_reason": "stopped",
                        "failed": "find_element: stopped",
                        "bundle": latest.bundle,
                        "frame": latest.frameID,
                        "frame_id": latest.frameID,
                        "before_frame": beforeFrame,
                        "ms": elapsedMs(),
                    ]
                }
                let activePane = latest.opening ?? latest.panes.first ?? initialPane
                let box = activePane.intersection(CGRect(x: 0, y: 0, width: latest.size.width, height: latest.floor))
                guard box.height >= 40 else {
                    stoppedReason = "not_scrollable"
                    break
                }
                issues = []
                try scrollWays(unit, at: CGPoint(x: box.midX, y: box.midY), distance: box.height * 0.68, in: latest)[0].make()
                scrollsPerformed += 1
                let next = try settled(since: Date(), before: latest)
                if let asked = Risk.permission(next.openings) {
                    screen.deliver(next)
                    return [
                        "ok": false,
                        "found": false,
                        "matches": [[String: Any]](),
                        "count": 0,
                        "scrolls_performed": scrollsPerformed,
                        "masked_secure_fields": maskedTotal,
                        "stopped_reason": "permission_alert",
                        "failed": "permission alert open: \(asked.prefix(90))",
                        "bundle": next.bundle,
                        "frame": next.frameID,
                        "frame_id": next.frameID,
                        "before_frame": beforeFrame,
                        "ms": elapsedMs(),
                    ]
                }
                if next.bundle != initialBundle {
                    latest = next
                    screen.keep(latest)
                    stoppedReason = "app_drifted"
                    break
                }
                let sameScreen = next.frameID == latest.frameID && next.lines == latest.lines
                latest = next
                screen.keep(latest)
                let scanned = scan(latest)
                maskedTotal = max(maskedTotal, scanned.maskedCount)
                if !scanned.matches.isEmpty {
                    matches = scanned.matches
                    break
                }
                if sameScreen {
                    stuckStreak += 1
                    if stuckStreak >= 2 {
                        stoppedReason = "edge_stuck"
                        break
                    }
                } else {
                    stuckStreak = 0
                }
            }
        }

        screen.deliver(latest)
        var reply: [String: Any] = [
            "ok": true,
            "found": !matches.isEmpty,
            "matches": matches,
            "count": matches.count,
            "scrolls_performed": scrollsPerformed,
            "masked_secure_fields": maskedTotal,
            "bundle": latest.bundle,
            "frame": latest.frameID,
            "frame_id": latest.frameID,
            "before_frame": beforeFrame,
            "ms": elapsedMs(),
        ]
        if matches.isEmpty {
            reply["stopped_reason"] = stoppedReason ?? "not_found"
        }
        return reply
    }

    /// Precision Gesture Parity (`POST /gesture`):
    /// bounded `double_tap`, `long_press` (`duration_ms` `200..=3000`), and `pinch`
    /// (`scale` `0.25..=4.0`) by `element_id`, `target`, or clamped point `(x, y)`.
    /// Refuses direct `isSecureTextEntry` targets (`secure_field_blocked`), stale `frame`,
    /// `permission_alert`, `guardReturn()`, and `0 ms` `stopRequested()`.
    func gestureAction(
        gesture rawGesture: String,
        elementID: Int?,
        target rawTarget: String?,
        x: Int?,
        y: Int?,
        durationMs rawDurationMs: Int?,
        scale rawScale: Double?,
        frame: String? = nil
    ) throws -> [String: Any] {
        let gesture = rawGesture.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard ["double_tap", "long_press", "pinch"].contains(gesture) else {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "invalid_gesture",
                "failed": "gesture must be double_tap, long_press, or pinch",
            ]
        }
        let durationMs = rawDurationMs ?? 800
        if gesture == "long_press" && (durationMs < 200 || durationMs > 3_000) {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "invalid_params",
                "failed": "long_press duration_ms must be between 200 and 3000",
            ]
        }
        let scale = rawScale ?? 2.0
        if gesture == "pinch" && (!scale.isFinite || scale < 0.25 || scale > 4.0) {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "invalid_params",
                "failed": "pinch scale must be between 0.25 and 4.0",
            ]
        }

        let start = Date()
        let elapsedMs = { Int(Date().timeIntervalSince(start) * 1000) }
        if stopRequested() {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "stopped",
                "failed": "gesture: stopped",
                "ms": elapsedMs(),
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
                "gesture": gesture,
                "stopped_reason": "stale",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": expected,
                "failed": "gesture: stale frame (expected \(expected), now \(beforeFrame))",
                "ms": elapsedMs(),
            ]
        }
        if let asked = Risk.permission(initial.openings) {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "permission_alert",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "before_frame": beforeFrame,
                "failed": "permission alert open: \(asked.prefix(90))",
                "ms": elapsedMs(),
            ]
        }
        try guardReturn()

        var resolvedElement: Element?
        var point: CGPoint
        var wasClamped = false

        let minX: CGFloat = 8
        let maxX = max(minX, initial.size.width - 8)
        let minY: CGFloat = 8
        let maxY = max(minY, initial.size.height - 8)
        func clampPoint(_ raw: CGPoint) -> (CGPoint, Bool) {
            let cx = min(max(raw.x, minX), maxX)
            let cy = min(max(raw.y, minY), maxY)
            return (CGPoint(x: cx, y: cy), cx != raw.x || cy != raw.y)
        }

        if let eid = elementID {
            let res = try target(["#\(eid)"], in: initial)
            resolvedElement = res.element
            point = res.point
        } else if let t = rawTarget?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty {
            let res = try target(t.split(separator: " ").map(String.init), in: initial)
            resolvedElement = res.element
            point = res.point
        } else if let x, let y {
            let (cp, clamped) = clampPoint(CGPoint(x: CGFloat(x), y: CGFloat(y)))
            point = cp
            wasClamped = clamped
            resolvedElement = initial.elements
                .filter { !$0.helper && $0.frame.contains(point) }
                .min { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }
        } else if gesture == "pinch" {
            point = CGPoint(x: initial.size.width / 2, y: initial.size.height / 2)
        } else {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "invalid_params",
                "failed": "\(gesture) needs element_id, target, or x/y point",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": elapsedMs(),
            ]
        }

        // Fail-closed: refuse direct `isSecureTextEntry` / `securefield` targets by ID, name, OR point!
        let pointOverSecure = initial.elements.first {
            ($0.secure || $0.kind == "securefield") && $0.frame.insetBy(dx: -4, dy: -4).contains(point)
        }
        if let el = resolvedElement, (el.secure || el.kind == "securefield") {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "secure_field_blocked",
                "failed": "gesture refused on secure/password field",
                "element_id": el.id,
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": elapsedMs(),
            ]
        }
        if let sec = pointOverSecure {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "secure_field_blocked",
                "failed": "gesture refused over secure/password field",
                "element_id": sec.id,
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": elapsedMs(),
            ]
        }

        if let meant = resolvedElement, let risk = Risk.of(meant.name, kind: meant.kind), -cleared.timeIntervalSinceNow > 5 {
            try guardRisk(risk, name: meant.name)
            cleared = .distantPast
        }

        if stopRequested() {
            return [
                "ok": false,
                "gesture": gesture,
                "stopped_reason": "stopped",
                "failed": "gesture: stopped",
                "frame": beforeFrame,
                "frame_id": beforeFrame,
                "ms": elapsedMs(),
            ]
        }

        Pill.say("working", gesture == "pinch" ? "Pinching" : (gesture == "long_press" ? "Pressing and holding" : "Double tapping"))
        switch gesture {
        case "double_tap":
            let gap = 0.10
            let steps: [[[Double]]] = [
                [[Double(point.x), Double(point.y), 0.0], [Double(point.x), Double(point.y), 0.04]],
                [[Double(point.x), Double(point.y), 0.04 + gap], [Double(point.x), Double(point.y), 0.08 + gap]],
            ]
            try touch(steps, in: initial)
        case "long_press":
            try hold(point, Double(durationMs) / 1000.0, in: initial)
        case "pinch":
            let reach = Double(min(initial.size.width, initial.size.height)) * 0.25
            let wide = scale >= 1.0 ? max(reach / scale, 22.0) : reach
            let far = min(max(wide * scale, 16.0), reach * 1.35)
            let stepsCount = 8
            let durationSec = 0.35
            let strokes: [[[Double]]] = [0.0, Double.pi].map { angle in
                var path: [[Double]] = []
                for i in 0...stepsCount {
                    let frac = Double(i) / Double(stepsCount)
                    let r = wide + (far - wide) * frac
                    let rawPt = CGPoint(x: point.x + CGFloat(cos(angle) * r), y: point.y + CGFloat(sin(angle) * r))
                    let (cp, _) = clampPoint(rawPt)
                    path.append([Double(cp.x), Double(cp.y), durationSec * frac])
                }
                if let last = path.last {
                    path.append([last[0], last[1], last[2] + 0.08])
                }
                return path
            }
            try touch(strokes, in: initial)
        default:
            break
        }

        let acted = Date()
        still(within: 0.45, every: 0.06)
        let after = try screen.read()
        screen.keep(after)
        screen.deliver(after)
        let changed = after.frameID != beforeFrame || after.lines != initial.lines || after.bundle != initial.bundle
        var reply: [String: Any] = [
            "ok": true,
            "gesture": gesture,
            "point": [Int(point.x.rounded()), Int(point.y.rounded())],
            "clamped": wasClamped,
            "changed": changed,
            "bundle": after.bundle,
            "frame": after.frameID,
            "frame_id": after.frameID,
            "before_frame": beforeFrame,
            "done": ["\(gesture) \(Int(point.x.rounded())),\(Int(point.y.rounded()))"],
            "now": describeNow(before: initial, after: after, ms: Int(max(acted, after.at).timeIntervalSince(acted) * 1000)),
            "ms": elapsedMs(),
        ]
        if let el = resolvedElement { reply["element_id"] = el.id }
        if gesture == "long_press" { reply["duration_ms"] = durationMs }
        if gesture == "pinch" { reply["scale"] = scale }
        return reply
    }
}
