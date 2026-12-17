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
    static let tapPatience = 1.2, movePatience = 0.8

    func look() throws -> Look {
        let view = try screen.justRead() ?? screen.read()
        return Look(view: view, pixels: pixels(display: view.display))
    }

    /// A small grey picture without the status bar, so the clock alone is not a change.
    private func pixels(display: Int64) -> [UInt8] {
        // Asking for the frame directly takes a third of the time XCTest's screenshot does.
        let image = HandsPrivate.frame(ofDisplay: display) ?? Screen.lit(display).screenshot().image
        let width = 96
        let height = max(1, Int(Double(width) * image.size.height / max(1, image.size.width)))
        var grey = [UInt8](repeating: 0, count: width * height)
        grey.withUnsafeMutableBytes { buffer in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
                                          bitmapInfo: CGImageAlphaInfo.none.rawValue),
                  let picture = image.cgImage else { return }
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        return Array(grey.dropFirst(width * (height * 7 / 100)))
    }

    /// A list still coasting swallows the next touch, and its motion passes for that touch's effect.
    /// Wait for the picture to stop moving. Something that never stops is given up on.
    func still(within seconds: Double = 2, every gap: Double = 0.15) {
        let display = screen.last?.display ?? HandsPrivate.display(of: screen.litScreen())
        var last = pixels(display: display)
        let until = Date(timeIntervalSinceNow: seconds)
        while Date() < until {
            wait(gap)
            let now = pixels(display: display)
            if zip(now, last).filter({ abs(Int($0) - Int($1)) > 4 }).count <= 2 { return }
            last = now
        }
    }

    /// The picture first, as it is quick to ask for; then the outline, for what does not show.
    private func changed(since before: Look, within patience: Double, proof: ((View) -> Bool)? = nil) throws -> Bool {
        let until = Date(timeIntervalSinceNow: patience)
        repeat {
            if let proof {
                if try proof(screen.read()) { return true }
                wait(Self.poll)
                continue
            }
            let now = pixels(display: before.view.display)
            if now.count != before.pixels.count || zip(now, before.pixels).filter({ abs(Int($0) - Int($1)) > 12 }).count > 8 {
                return true
            }
            let view = try screen.read()
            if view.lines != before.view.lines || view.bundle != before.view.bundle || view.size != before.view.size {
                return true
            }
            wait(Self.poll)
        } while Date() < until
        return false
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
            if try changed(since: before, within: patience, proof: proof) {
                return tried.count == 1 ? nil : "\(tried[0]) changed nothing; \(way.name) did"
            }
        }
        return "no change seen after trying \(tried.joined(separator: ", "))"
    }

    // MARK: touches

    func touch(_ strokes: [[[Double]]], in view: View) throws {
        var strokes = strokes
        var orientation = view.orientation
        // XCTest turns points for the main display only. For the other one they are given as the
        // panel is built, and the screenshot says how that panel is turned.
        if view.display != HandsPrivate.display(of: XCUIScreen.main) {
            let turn = Screen.lit(view.display).screenshot().image.imageOrientation
            orientation = 1
            strokes = strokes.map { $0.map { step in
                let (x, y) = (step[0], step[1])
                let (w, h) = (Double(view.size.width), Double(view.size.height))
                switch turn {
                case .right: return [y, w - x, step[2]]
                case .left: return [h - y, x, step[2]]
                case .down: return [w - x, h - y, step[2]]
                default: return [x, y, step[2]]
                }
            } }
        }
        let steps = strokes.map { $0.map { $0.map { NSNumber(value: $0) } } }
        defer { screen.acted() }
        if let why = HandsPrivate.touch(steps, display: view.display, orientation: orientation) {
            throw ActError(why: why)
        }
    }

    private func hold(_ p: CGPoint, _ seconds: Double, in view: View) throws {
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
        if let first = words.first, first.hasPrefix("#"), let id = Int(first.dropFirst()) {
            if let found = view.elements.first(where: { $0.id == id }) { return (found.center, found, 1) }
            // It may only have moved: a keyboard coming up shifts everything, and new ids go with it.
            if let old = held.first(where: { $0.id == id }),
               let found = Self.followed(old, from: held, to: view.elements) { return (found.center, found, 1) }
            throw ActError(why: "#\(id) is not on the screen any more")
        }
        if words.count >= 2, let x = Double(words[0]), let y = Double(words[1]) {
            return (CGPoint(x: x, y: y), nil, 2)
        }
        guard !words.isEmpty, Double(words[0]) == nil else { throw ActError(why: "needs #id, x y, or the words it says") }
        // A number at the end may be the seconds or the scale, unless something is really called that.
        var used = words.count
        if used > 1, Double(words[used - 1]) != nil, Self.saying(words.joined(separator: " "), in: view.elements).isEmpty { used -= 1 }
        let element = try named(words.prefix(used).joined(separator: " "), in: view)
        return (element.center, element, used)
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
        let controls = all.filter { !["text", "image", "other"].contains($0.kind) }
        if controls.count == 1 { return controls[0] }
        // Something open over the screen is the likeliest reason, so it is named with the failure.
        let over = view.openings.first.map { " (\"\($0.prefix(90))\" is open over the screen)" } ?? ""
        if all.isEmpty { throw ActError(why: "nothing here says \"\(words)\"" + over) }
        // Where each one is tells them apart without another look.
        throw ActError(why: "several say \"\(words)\": " + all.prefix(5).map {
            "#\($0.id) \($0.kind) \($0.name.prefix(30)) at \(Int($0.center.x)),\(Int($0.center.y))"
        }.joined(separator: ", "))
    }

    /// The same element through XCTest, which works out its own hit point.
    private func live(_ element: Element) throws -> XCUIElement {
        let app = XCUIApplication(bundleIdentifier: screen.aim ?? screen.frontBundle())
        let matches = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == %@ OR identifier == %@", element.name, element.name))
        let all = matches.allElementsBoundByIndex.prefix(8)
        guard let found = all.first(where: { $0.frame.contains(element.center) }) else {
            throw ActError(why: "no accessibility element there")
        }
        return found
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
            guard view.keyboard, let element = t.element, t.point.y > view.floor - 8,
                  let pane = view.panes.first(where: { $0.contains(t.point) }) else { break }
            // Dragged across the middle: a bar of suggestions sits just above the keys and will not scroll.
            let top = max(pane.minY, 72), bottom = view.floor - 60
            let distance = min(t.point.y - view.floor + 96, bottom - top)
            guard distance > 0 else { break }
            let start = min(bottom, (top + bottom + distance) / 2)
            try slide(from: CGPoint(x: pane.midX, y: start), to: CGPoint(x: pane.midX, y: start - distance),
                      seconds: 0.3, rest: 0.15, in: view)
            // A drag may also put the keyboard away, and the page then moves a second time.
            let after = try resting(element, near: t.point.y - distance)
            guard let moved = after.element, !after.look.view.keyboard || moved.center.y < t.point.y - 8 else {
                throw ActError(why: "\"\(element.name)\" is under the keyboard and will not scroll out: close it first (key return)")
            }
            before = after.look
            t = (moved.center, moved, t.used)
            scrolled = true
        }
        return (before, t.point, t.element, t.used, scrolled)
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
            if now > 0, now < view.floor {
                screen.acted()
                return true
            }
        }
        let pane = view.panes.first ?? CGRect(origin: .zero, size: view.size)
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

    func tap(_ words: [String]) throws -> String? {
        let (before, point, element, used, scrolled) = try aimed(words)
        let t = (point: point, element: element, used: used)
        // Both presses stay well short of a long press, so a slow screen is not given a different gesture.
        var ways = [Way(name: "a tap") { try self.hold(t.point, 0.05, in: before.view) },
                    Way(name: "a firmer tap") { try self.hold(t.point, 0.25, in: before.view) }]
        if let element = t.element, !element.name.isEmpty {
            ways.append(Way(name: "the accessibility element") { try self.live(element).tap() })
        }
        // A page that was just scrolled may still be easing into place. XCTest waits for that and
        // taps the thing where it has got to.
        if scrolled, let element = t.element, !element.name.isEmpty {
            ways.insert(Way(name: "the element after scrolling") {
                do { try self.live(element).tap() } catch { try self.hold(t.point, 0.05, in: before.view) }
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
        let note = try attempt(ways, from: before, patience: patience, proof: proof)
        // With the keyboard up, a touch elsewhere may only put it away. Say so; a second tap could send something twice.
        if note == nil, proof == nil, before.view.keyboard {
            let after = try screen.read()
            func said(_ view: View) -> [String] { view.elements.filter { !$0.helper }.map { "\($0.kind)|\($0.name)|\($0.value)" }.sorted() }
            if !after.keyboard, said(after) == said(before.view) { return "only the keyboard closed; tap again if that was not the aim" }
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
        try reel.easing { try touch(strokes, in: view) }
        return nil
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
            let c = CGPoint(x: box.midX, y: box.midY)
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
                further = across(min(max(side * 0.8, 200), 600)).1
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
    func scroll(_ words: [String], rest: String) throws -> String? {
        if words.first == "to" { return try reveal(rest) }
        let before = try look()
        var words = words
        let pane = before.view.panes.first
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
        // Where things sit, without ids, so a list that only bounced back reads as unmoved.
        func layout(_ view: View) -> Set<String> {
            Set(view.elements.filter { $0.center.y > 60 }.map { "\($0.name)|\(Int($0.center.x))|\(Int($0.center.y / 4))" })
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
        let panes = view.panes.isEmpty ? [CGRect(origin: .zero, size: view.size)] : view.panes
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
                                   distance: (unit.x == 0 ? box.height : box.width) * 0.55, in: view)[0].make()
                    moves += 1
                    let after = try settled(since: Date(), before: nil)
                    let still = layout(after) == layout(view)
                    view = after
                    // Nothing moved: this is the end this way.
                    if still { break }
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
        return try attempt([pull("a pull", 0.3, 0.8, 0.5), pull("a longer pull", 0.22, 0.95, 1.0)],
                           from: before, patience: Self.tapPatience)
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
            if let button = view.elements.first(where: { $0.name == "BackButton" }) {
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
            return try attempt(ways, from: before, patience: Self.tapPatience)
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
                _ = try attempt([up], from: before, patience: Self.movePatience)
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
}
