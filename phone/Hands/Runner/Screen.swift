import XCTest
import UIKit

/// One readable element. `line` matches the Mac outline: `(x,y) kind "name"  [id:N]  [value:"..."]`.
struct Element {
    let id: Int
    let line: String
    let center: CGPoint
    let value: String
    let focused: Bool
    let secure: Bool
    let kind: String
    let name: String
    var frame: CGRect
    /// Part of the system's typing helper above the keys.
    let helper: Bool
    /// Raw accessibility identifier when provided by UIKit/SwiftUI.
    var identifier: String = ""
}

/// One of two apps held side by side on an unfolded screen.
struct Half {
    let bundle: String
    let name: String
    /// Where its window really is. The app itself believes it starts at the corner.
    let frame: CGRect
}

struct View {
    let bundle: String
    let title: String
    /// The navigation bar's title, and the names of alerts, sheets and menus that are open.
    let heading: String
    let openings: [String]
    let lines: [String]
    let elements: [Element]
    let keyboard: Bool
    /// The keyboard's return key says Send, so Return is a send.
    let returnSends: Bool
    let size: CGSize
    let orientation: Int
    let display: Int64
    /// Lists and pages that can be scrolled, largest first. Side by side ones are each their own.
    let panes: [CGRect]
    /// The frame of the popover or sheet on top. What it holds beyond that frame has to be scrolled in.
    var opening: CGRect?
    /// The top edge of the keyboard, or the bottom of the screen.
    let floor: CGFloat
    let at: Date
    /// Named things the page holds above or below the screen. Kept out of `lines`, which say
    /// whether the screen moved: something ticking far down a page is not that.
    var beyond: [Beyond] = []
    /// Something inside a web page is listed, so the page has arrived.
    var page = false
    /// Both apps, left first, when two are side by side.
    var halves: [Half] = []
    var folds = false
    var unfolded = false

    /// One short line naming what is further down, controls first, in page order.
    var further: String? { further(limit: 240) }

    func further(limit: Int) -> String? {
        let shown = Set(elements.map(\.name))
        var seen: Set<String> = []
        let below = beyond.filter { $0.center.y > size.height / 2 && !shown.contains($0.name) }
        let picked = below.enumerated().sorted { ($0.element.rank, $0.offset) < ($1.element.rank, $1.offset) }
            .filter { seen.insert($0.element.name).inserted }
        var used = 0, kept: [(Int, String)] = [], left = 0
        for (at, one) in picked {
            let part = "\"\(one.name.prefix(40))\"" + (one.rank < 2 ? " \(one.kind)" : "")
            if used + part.utf8.count > limit { left += 1; continue }
            used += part.utf8.count + 2
            kept.append((at, part))
        }
        guard !kept.isEmpty else { return nil }
        let names = kept.sorted { $0.0 < $1.0 }.map(\.1).joined(separator: ", ")
        return "Further down (tap or scroll to by its words): \(names)" + (left > 0 ? ", +\(left) more" : "")
    }

    /// The size is here so that folding or turning the phone is seen by whoever reads it.
    var header: String {
        var line = "Window: \(bundle) | \(title) | screen \(Int(size.width))x\(Int(size.height))"
        if folds { line += unfolded ? " unfolded" : " folded" }
        line += " | frame \(frameID)"
        if halves.count == 1 {
            line += " | \(halves[0].name) holds half the screen and the Home Screen the other: open a second app to fill it"
        }
        if halves.count == 2 {
            let other = halves.first { $0.bundle != bundle } ?? halves[1]
            line += " | side by side: \(halves[0].name) left, \(halves[1].name) right; this lists only \(halves.first { $0.bundle == bundle }?.name ?? title), `in \(other.name)` reads the other"
        }
        return line
    }
    var text: String { text(further: 240) }
    func text(further limit: Int) -> String { (["\(header)"] + (limit == .max ? lines : packed(lines)) + [further(limit: limit)].compactMap { $0 }).joined(separator: "\n") }
    var focus: Element? { elements.first { $0.focused } }

    /// Precompiled colon-time regexes so `frameKey` never recompiles regex engines per label.
    private static let hmsClockRegex = try! NSRegularExpression(pattern: #"\b\d{1,2}:\d{2}:\d{2}(?:\.\d+)?\b"#)
    private static let hmClockRegex = try! NSRegularExpression(pattern: #"\b\d{1,2}:\d{2}(?:\.\d+)?\b"#)

    /// Normalizes one control's identity for `frameID`. Only clock/timer/timestamp
    /// substrings inside non-interactive `text` labels have digits masked, so ticking
    /// clocks do not cause false stale-frame refusals while numeric buttons, keypads,
    /// page counters ("Page 1 of 3"), calendar dates, prices, and IDs stay distinct.
    static func frameKey(kind: String, name: String) -> String {
        guard kind == "text" else { return "\(kind)|\(name)" }
        guard name.contains(":") else { return "\(kind)|\(name)" }
        let full = NSRange(name.startIndex..<name.endIndex, in: name)
        let pass1 = hmsClockRegex.stringByReplacingMatches(in: name, range: full, withTemplate: "##:##:##")
        let pass1Range = NSRange(pass1.startIndex..<pass1.endIndex, in: pass1)
        let normalized = hmClockRegex.stringByReplacingMatches(in: pass1, range: pass1Range, withTemplate: "##:##")
        return "\(kind)|\(normalized)"
    }

    /// A short name for how the screen is arranged: the app, the heading and every control's kind and name,
    /// never their values or places, so a clock, a slider or a scroll does not make it another screen.
    var frameID: String {
        var h: UInt64 = 0xcbf29ce484222325
        for part in ([bundle, heading] + elements.filter { !$0.helper }.map { Self.frameKey(kind: $0.kind, name: $0.name) }.sorted()) {
            for b in part.utf8 { h = (h ^ UInt64(b)) &* 0x100000001b3 }
            h = (h ^ 0x1f) &* 0x100000001b3
        }
        return String(format: "%08x", UInt32(truncatingIfNeeded: h ^ (h >> 32)))
    }

    /// Value-sensitive semantic digest for `POST /screen_delta` (excludes ticking clocks and secure field values).
    var deltaID: String {
        var h: UInt64 = 0xcbf29ce484222325
        let parts = [bundle, heading] + elements.filter { !$0.helper }.map { el in
            let base = Self.frameKey(kind: el.kind, name: el.name)
            let val = el.secure ? "<secure>" : el.value
            return "\(base)|\(val)|\(el.focused ? 1 : 0)"
        }.sorted()
        for part in parts {
            for b in part.utf8 { h = (h ^ UInt64(b)) &* 0x100000001b3 }
            h = (h ^ 0x1f) &* 0x100000001b3
        }
        return String(format: "%08x", UInt32(truncatingIfNeeded: h ^ (h >> 32)))
    }

    /// What differs between this screen and an older one, in a few words.
    func changed(from old: View) -> String {
        let (a, b) = (Set(old.shot.items.map(\.name)), Set(shot.items.map(\.name)))
        let short = { (names: Set<String>) in names.sorted().prefix(2).map { String($0.prefix(14)) }.joined(separator: ", ") }
        var said: String = heading != old.heading ? "now \(heading.prefix(24))" : "same heading"
        let added = b.subtracting(a), removed = a.subtracting(b)
        if !added.isEmpty { said += "; new: " + short(added) }
        if !removed.isEmpty { said += "; gone: " + short(removed) }
        return said
    }

    /// The words on it, for proving a step.
    var shot: Shot {
        // What the keyboard suggests is not something the app said.
        let controls = elements.filter { !$0.helper }.map { Shot.Item(kind: $0.kind, name: $0.name, value: $0.value, at: $0.center) }
        return Shot(app: bundle, heading: heading, items: controls + openings.map { Shot.Item(kind: "open", name: $0) })
    }
}

/// Reads whatever is in front. Ids stay with an element for as long as it looks and sits the same.
final class Screen {
    static let springboard = "com.apple.springboard"
    /// Set by `in BUNDLE`: read and act on this app instead of the front one.
    var aim: String?
    private(set) var last: View?
    /// Told of every read, so what shows only between two looks is not lost.
    var onRead: ((View) -> Void)?
    private var ids: [String: Int] = [:]
    private var nextID = 1

    /// What is in front, remembered for a moment: finding out costs a fifth of a second when the
    /// system is listed as active beside an app, and one action reads the screen several times.
    private var recent: (pids: [Int], bundle: String, at: Date)?
    private static let recentFor = 0.6

    /// Anything that was just done may have changed what is in front.
    func acted() { (recent, kept) = (nil, nil) }

    /// A settled view, so the next line need not read what was only just read.
    private var kept: View?
    func keep(_ view: View) { kept = view }
    func justRead() -> View? { kept.flatMap { -$0.at.timeIntervalSinceNow < 0.5 ? $0 : nil } }

    func frontBundle() -> String {
        // Opening or leaving the hosting app changes no process, so it is part of the key.
        let pids = HandsPrivate.activePIDs().map(\.intValue).sorted() + (Self.hostInFront ? [-1] : [])
        if let recent, recent.pids == pids, -recent.at.timeIntervalSinceNow < Self.recentFor { return recent.bundle }
        let bundle = front(of: HandsPrivate.activePIDs().map(\.intValue))
        recent = (pids, bundle, Date())
        return bundle
    }

    /// Hosted in Pilot Remote, this process can be the app on screen. A test runner never is.
    private static var hostInFront: Bool {
        !(Bundle.main.bundleIdentifier ?? "").hasSuffix(".xctrunner") && UIApplication.shared.applicationState == .active
    }

    /// Whether this app is what the screen shows now, asked afresh.
    func shows(_ bundle: String) -> Bool {
        recent = nil
        return frontBundle() == bundle
    }

    var alertUp: Bool {
        guard let board = try? XCUIApplication(bundleIdentifier: Self.springboard).snapshot() else { return false }
        return Self.holds(.alert, in: board)
    }

    private func front(of pids: [Int]) -> String {
        var bundles: [(pid: Int, bundle: String)] = []
        for pid in pids {
            if let bundle = HandsPrivate.bundleID(forPID: pid) { bundles.append((pid, bundle)) }
        }
        // This process is often listed as active too. It is only in front when an app hosts it and is open.
        if !Self.hostInFront { bundles.removeAll { $0.bundle == Bundle.main.bundleIdentifier } }
        if bundles.count > 1 {
            // Several are active, for example an app under a system alert.
            let app = bundles.first { $0.bundle != Self.springboard }
            // One snapshot when the system has to be looked at: asking window by window takes seconds.
            let board = { try? XCUIApplication(bundleIdentifier: Self.springboard).snapshot() }
            // The last read says which display is lit, without taking another picture.
            if XCUIScreen.screens.count > 1 {
                // Asking what is at a point only looks at the main display, and on a folding phone it
                // names the home screen over a full screen app once the app is turned. There the app
                // drops out of the active list when the system covers it, so only an alert is left.
                if let board = board(), Self.holds(.alert, in: board) { return Self.springboard }
            } else if let size = last?.size ?? board().map({ Self.bounds(of: $0).size }) {
                let hit = HandsPrivate.pid(at: CGPoint(x: size.width / 2, y: size.height / 2))
                if let found = bundles.first(where: { $0.pid == hit }) { return found.bundle }
            }
            if let app { return app.bundle }
        }
        return bundles.first?.bundle ?? Self.springboard
    }

    /// An app's own frame can keep the other screen's size after a fold or turn. Its windows do not.
    static func largest(of windows: [CGRect]) -> CGRect? {
        windows.max { $0.width * $0.height < $1.width * $1.height }.flatMap { $0.width > 1 && $0.height > 1 ? $0 : nil }
    }

    static func holds(_ type: XCUIElement.ElementType, in node: any XCUIElementSnapshot) -> Bool {
        node.elementType == type || node.children.contains { holds(type, in: $0) }
    }

    static func bounds(of root: any XCUIElementSnapshot) -> CGRect {
        if let window = largest(of: root.children.filter { $0.elementType == .window }.map(\.frame)) {
            return CGRect(origin: .zero, size: window.size)
        }
        return root.frame
    }

    /// The lit display. A folding phone has two. An app's window has the size of the one it is on.
    /// The home screen keeps windows for both, so there the one that is not black is lit.
    static func lit(fitting size: CGSize?) -> XCUIScreen {
        let screens = XCUIScreen.screens
        guard screens.count > 1 else { return XCUIScreen.main }
        if let size {
            let exact = screens.filter { same(screenSize($0), size) }
            if exact.count == 1 {
                lastLit = HandsPrivate.display(of: exact[0])
                return exact[0]
            }
        }
        // The one that was lit last time first: on an unchanged phone that is one screenshot.
        for screen in [lit(lastLit)] + screens.filter({ HandsPrivate.display(of: $0) != lastLit }) {
            let id = HandsPrivate.display(of: screen)
            // The frame asked for directly is the same picture many times sooner. Only the main
            // display's has been compared with XCTest's, turn and all.
            let quick = id == HandsPrivate.display(of: XCUIScreen.main) ? HandsPrivate.frame(ofDisplay: id) : nil
            let picture = quick ?? screen.screenshot().image
            guard !dark(picture) else { continue }
            lastPicture = picture
            lastLit = HandsPrivate.display(of: screen)
            return screen
        }
        return lit(lastLit)
    }

    private static var lastLit = HandsPrivate.display(of: XCUIScreen.main)
    /// The picture that showed it was lit. Taking one costs a tenth of a second on a large screen.
    private static var lastPicture: UIImage?

    static func same(_ a: CGSize, _ b: CGSize) -> Bool {
        abs(min(a.width, a.height) - min(b.width, b.height)) < 2 && abs(max(a.width, a.height) - max(b.width, b.height)) < 2
    }

    private static func dark(_ image: UIImage) -> Bool {
        var pixels = [UInt8](repeating: 0, count: 48 * 48)
        pixels.withUnsafeMutableBytes { bytes in
            guard let cg = image.cgImage, let context = CGContext(
                data: bytes.baseAddress, width: 48, height: 48, bitsPerComponent: 8, bytesPerRow: 48,
                space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return }
            context.draw(cg, in: CGRect(x: 0, y: 0, width: 48, height: 48))
        }
        return (pixels.max() ?? 0) < 8
    }

    /// A display's size in points. Asked without a picture where possible: photographing the
    /// display that is off fails on a real phone.
    private static var sizes: [Int64: CGSize] = [:]
    static func currentDisplayScale() -> CGFloat {
        for scene in UIApplication.shared.connectedScenes {
            if let ws = scene as? UIWindowScene, ws.screen.scale >= 1.0 {
                return ws.screen.scale
            }
        }
        let preferred = UIGraphicsImageRendererFormat.preferred().scale
        if preferred >= 1.0 {
            return preferred
        }
        return 3.0
    }

    static func screenSize(_ screen: XCUIScreen) -> CGSize {
        let id = HandsPrivate.display(of: screen)
        if let known = sizes[id] { return known }
        var size = CGSize.zero
        if screen.responds(to: NSSelectorFromString("bounds")), let pixels = screen.value(forKey: "bounds") as? CGRect {
            let scale = currentDisplayScale()
            size = CGSize(width: pixels.width / scale, height: pixels.height / scale)
        }
        if size.width < 1 { size = screen.screenshot().image.size }
        if size.width >= 1 { sizes[id] = size }
        return size
    }

    static func lit(_ display: Int64) -> XCUIScreen {
        XCUIScreen.screens.first { HandsPrivate.display(of: $0) == display } ?? XCUIScreen.main
    }

    /// The display to photograph, from a fresh look at what is in front.
    func litScreen() -> XCUIScreen {
        let bundle = aim ?? frontBundle()
        guard bundle != Self.springboard else { return Self.lit(fitting: nil) }
        let root = try? XCUIApplication(bundleIdentifier: bundle).snapshot()
        return Self.lit(fitting: root.map { Self.bounds(of: $0).size })
    }

    /// The system names each window it is showing "card:<bundle>:sceneID:..".
    func halves(on screen: XCUIScreen) -> (apps: [Half], whole: CGSize) {
        guard let root = try? XCUIApplication(bundleIdentifier: Self.springboard).snapshot() else { return ([], .zero) }
        var found: [Half] = [], cards: [any XCUIElementSnapshot] = []
        func gather(_ node: any XCUIElementSnapshot) {
            if node.identifier.hasPrefix("card:") { cards.append(node) }
            node.children.forEach(gather)
        }
        gather(root)
        guard !cards.isEmpty else { return ([], .zero) }
        // The system lays these out as the panel is built, often on their side. The picture says
        // which way round, and how big the screen is as it is being held.
        let picture = screen.screenshot().image
        let (turn, whole) = (picture.imageOrientation, picture.size)
        for card in cards {
            var f = card.frame
            if abs(f.width - whole.height) < 2 || f.maxX > whole.width + 1 || f.maxY > whole.height + 1 {
                f = turn == .right
                    ? CGRect(x: whole.width - f.maxY, y: f.minX, width: f.height, height: f.width)
                    : CGRect(x: f.minY, y: whole.height - f.maxX, width: f.height, height: f.width)
            }
            let parts = card.identifier.split(separator: ":")
            guard parts.count > 1, f.width < whole.width * 0.75, f.minX > -1, f.maxX < whole.width + 1,
                  !found.contains(where: { $0.bundle == parts[1] }) else { continue }
            found.append(Half(bundle: String(parts[1]), name: card.label, frame: f))
        }
        return (found.count < 3 ? found.sorted { $0.frame.minX < $1.frame.minX } : [], whole)
    }

    /// The view the caller was last given. Kept apart from the reads used to wait for the screen.
    /// The last few screens by frame id, so a refusal can say what changed since the one an act was meant for.
    private(set) var seen: [String: View] = [:]
    private var seenOrder: [String] = []
    /// Semantic delta baselines keyed by `frameID` and `deltaID`, updated explicitly by read endpoints
    /// (`/outline`, `/screen_delta`) so in-place value edits on the same `frameID` still produce accurate diffs.
    private(set) var deltaSnapshots: [String: View] = [:]
    private var deltaOrder: [String] = []

    func deliver(_ view: View) {
        last = view
        let key = view.frameID
        if seen[key] == nil {
            if seenOrder.count >= 12, let oldest = seenOrder.first {
                seenOrder.removeFirst()
                seen.removeValue(forKey: oldest)
            }
            seenOrder.append(key)
        }
        seen[key] = view
        if deltaSnapshots[key] == nil {
            storeDeltaSnapshot(key, view)
        }
    }

    func recordDeltaBaseline(_ view: View) {
        storeDeltaSnapshot(view.frameID, view)
        storeDeltaSnapshot(view.deltaID, view)
    }

    private func storeDeltaSnapshot(_ key: String, _ view: View) {
        if deltaSnapshots[key] == nil {
            if deltaOrder.count >= 24, let oldest = deltaOrder.first {
                deltaOrder.removeFirst()
                deltaSnapshots.removeValue(forKey: oldest)
            }
            deltaOrder.append(key)
        }
        deltaSnapshots[key] = view
    }

    /// An act tied to a frame: the first read it makes, which comes before anything is touched, must
    /// find that screen, or the act stops there. Costs no read of its own for taps, scrolls and typing.
    var bound: String?
    func read() throws -> View {
        let view = try readLive()
        if let want = bound {
            bound = nil
            if view.frameID != want { throw ActError(why: "stale, nothing touched: " + (seen[want].map { view.changed(from: $0) } ?? "not one this phone has shown")) }
        }
        return view
    }

    private func readLive() throws -> View {
        let bundle = aim ?? frontBundle()
        let app = XCUIApplication(bundleIdentifier: bundle)
        let root = try app.snapshot()
        var bounds = Self.bounds(of: root)
        if bounds.isEmpty { bounds = CGRect(origin: .zero, size: last?.size ?? CGSize(width: 390, height: 844)) }
        let folding = XCUIScreen.screens.count > 1
        Self.lastPicture = nil
        let screen = Self.lit(fitting: bundle == Self.springboard ? nil : bounds.size)
        // The home screen's window sizes belong to both displays and to pixels. Its picture does not lie.
        let picture = folding && bundle == Self.springboard ? Self.lastPicture ?? screen.screenshot().image : nil
        if let size = picture?.size {
            bounds = CGRect(x: 0, y: 0, width: size.width.rounded(), height: size.height.rounded())
        }
        let display = HandsPrivate.display(of: screen)
        // A window clearly narrower than the lit screen is one of two side by side. Only then is
        // the system asked where each one is, which a full screen app never pays for.
        var halves: [Half] = []
        var size = bounds.size
        var shift = CGPoint.zero
        if folding, bundle != Self.springboard {
            // The display's own size may be on its side, so the longer edge is what is compared.
            let panel = Self.screenSize(screen)
            // Any window of it, not the largest: a keyboard brings one as wide as the screen.
            let long = max(panel.width, panel.height)
            let narrow = root.children.first { $0.elementType == .window && $0.frame.width > 1 && $0.frame.width < long * 0.6 && $0.frame.height > long * 0.5 }
            if let narrow {
                let both = self.halves(on: screen)
                if let mine = both.apps.first(where: { $0.bundle == bundle }) {
                    (halves, size, shift) = (both.apps, both.whole, mine.frame.origin)
                    bounds = CGRect(origin: shift, size: narrow.frame.size)
                }
            }
        }
        var walk = Walk(bounds: bounds)
        walk.shift = shift
        // The home screen's own windows can be laid out as the panel is built, sideways to what is
        // shown, on either display. Their frames are turned the right way up as they are read.
        walk.panel = picture?.imageOrientation
        // Windows left over from the display that is off would list everything twice.
        walk.stale = folding ? XCUIScreen.screens.filter { HandsPrivate.display(of: $0) != display }.map(Self.screenSize) : []
        walk.visit(root, named: [])
        var seen: Set<String> = []
        let found = walk.rows.compactMap(\.element)
        // Every icon and the page dots: a swipe or a rearranged page changes one of them.
        let layout = found.filter { ["icon", "pages"].contains($0.kind) }.map { "\($0.key)|\($0.value)" }.joined(separator: ",")
        let placed = Labels.places(found.filter(\.local).map { Labels.Icon(name: $0.name, reported: $0.frame, stays: $0.stays) },
                                   layout: layout, on: bundle == Self.springboard ? picture : nil)
        var lines: [String] = []
        var elements: [Element] = []
        if ids.count > 4000 { ids = [:] }
        // Where something with a name can already be touched, and what it reads as there.
        var named: [CGPoint: Set<String>] = [:]
        for found in walk.rows.compactMap(\.element) where !found.name.isEmpty {
            named[found.center, default: []].insert(found.value)
        }
        for row in walk.rows {
            guard var found = row.element else {
                // The suggestions bar may have been met after the keys, so the covered edge is said here.
                lines.append(row.text.hasPrefix("keyboard shown") ? "keyboard shown, top y \(Int(walk.floor ?? bounds.maxY))" : row.text)
                continue
            }
            // The same thing at the same spot twice is one thing to touch.
            guard seen.insert(found.key).inserted else { continue }
            if found.local {
                // A page beside this one is placed past the edge: not on screen.
                let read = placed[Labels.Icon(name: found.name, reported: found.frame, stays: found.stays)]
                guard let spot = read ?? (found.stays ? found.center : nil), bounds.contains(spot) else { continue }
                if let close = found.head.firstIndex(of: ")") {
                    found.head = "(\(Int(spot.x)),\(Int(spot.y))" + found.head[close...]
                }
                found.center = spot
                found.frame = found.frame.offsetBy(dx: spot.x - found.frame.midX, dy: spot.y - found.frame.midY)
            }
            // A second, nameless listing of it adds nothing. Fields stay: typing is proved on them.
            if found.name.isEmpty, ["button", "item", "image", "cell"].contains(found.kind),
               let there = named[found.center], found.value.isEmpty || there.contains(found.value) { continue }
            let key = "\(bundle)|\(found.key)"
            let id = ids[key] ?? nextID
            if ids[key] == nil { ids[key] = id; nextID += 1 }
            found.tail = "  [id:\(id)]" + found.tail
            let line = found.head + found.tail
            lines.append(line)
            elements.append(Element(id: id, line: line, center: found.center, value: found.value,
                                    focused: found.focused, secure: found.secure, kind: found.kind,
                                    name: found.name, frame: found.frame, helper: found.helper,
                                    identifier: found.identifier))
        }
        let label = root.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = [label.isEmpty ? nil : label, walk.navigationTitle].compactMap { $0 }.joined(separator: " - ")
        var view = View(bundle: bundle, title: title, heading: walk.navigationTitle ?? "", openings: walk.openings,
                        lines: lines, elements: elements, keyboard: walk.keyboard, returnSends: walk.returnSends,
                        size: size, orientation: HandsPrivate.orientation(of: app),
                        display: display,
                        panes: walk.scrollable(), floor: walk.floor ?? bounds.maxY, at: Date(),
                        beyond: walk.beyond, page: walk.page)
        view.opening = walk.opening
        (view.halves, view.folds) = (halves, folding)
        view.unfolded = folding && min(Self.screenSize(screen).width, Self.screenSize(screen).height) > 600
        onRead?(view)
        return view
    }
}

/// Something the page holds that is not on the screen.
struct Beyond {
    let name: String
    /// As the app gives it, which is what finds it again.
    let label: String
    let kind: String
    /// Buttons and fields, then other controls, then text.
    let rank: Int
    let center: CGPoint
}

private struct Found {
    let key: String
    var head: String
    var tail: String
    var center: CGPoint
    let value: String
    let focused: Bool
    let secure: Bool
    let kind: String
    let name: String
    var frame: CGRect
    let helper: Bool
    let identifier: String
    var local = false
    var stays = false
}

private struct Row {
    let text: String
    let element: Found?
}

private struct Walk {
    let bounds: CGRect
    var stale: [CGSize] = []
    /// Set when windows may be given in panel coordinates; `turned` while inside one.
    var panel: UIImage.Orientation?
    private var turned = false
    /// Set inside a view drawn by another process (a widget), which counts from its own corner.
    private var hosted: CGPoint?
    /// Inside the dock, whose icons have no names under them to be placed by.
    private var docked = false
    /// iOS keeps every Home page in the tree, each in its own holder with no size, and counts the
    /// places in it from that page: one not showing reads as on screen. These count the holders.
    private var shown: Int?
    private var holder = 0
    /// Where the window starts when the app does not know: the right hand one of two.
    var shift = CGPoint.zero
    var rows: [Row] = []
    var keyboard = false
    var returnSends = false
    var floor: CGFloat?
    private var panes: [CGRect] = []
    var navigationTitle: String?
    var openings: [String] = []
    var beyond: [Beyond] = []
    var page = false
    var opening: CGRect?
    private var clip: CGRect?
    private var web = false
    private var helping = false
    private var flipping = false
    private var bytes = 0

    init(bounds: CGRect) { self.bounds = bounds }

    func scrollable() -> [CGRect] { panes.sorted { $0.width * $0.height > $1.width * $1.height }.prefix(3).map { $0 } }

    /// The page showing, from the dots, when there is a holder for every dot. Nil when the two do
    /// not match, and then nothing is left out.
    private static func shownPage(_ home: any XCUIElementSnapshot) -> Int? {
        var holders = 0
        var dots: [Int] = []
        func find(_ node: any XCUIElementSnapshot) {
            if holds(node) { holders += 1; return }
            if node.elementType == .pageIndicator, let said = node.value as? String {
                dots = said.split { !$0.isNumber }.compactMap { Int($0) }
            }
            node.children.forEach(find)
        }
        find(home)
        guard dots.count == 2, dots[1] == holders, (1...holders).contains(dots[0]) else { return nil }
        return dots[0]
    }
    private static func holds(_ node: any XCUIElementSnapshot) -> Bool {
        node.elementType == .icon && node.frame.isEmpty && !node.children.isEmpty
    }

    private static func saysSend(_ node: any XCUIElementSnapshot) -> Bool {
        if node.elementType == .button, node.identifier.lowercased() == "send" || node.label.lowercased() == "send" { return true }
        return node.children.contains(where: saysSend)
    }

    mutating func visit(_ node: any XCUIElementSnapshot, named: [String]) {
        let type = node.elementType
        // The clock and the radios: nothing to press there, and they would be in every reply.
        if type == .statusBar { return }
        // An unfolded phone shows two pages side by side, so only an upright screen is filtered.
        if node.identifier == "Home screen icons" { (shown, holder) = (bounds.width < bounds.height ? Self.shownPage(node) : nil, 0) }
        if let shown, Self.holds(node) {
            holder += 1
            if holder != shown { return }
        }
        if type == .window {
            if stale.contains(where: { Screen.same($0, node.frame.size) }) { return }
            let sideways = abs(node.frame.width - bounds.height) < 2 && abs(node.frame.height - bounds.width) < 2
            turned = sideways && (panel == .right || panel == .left)
        }
        if type == .keyboard {
            // Keys are noise: text goes through `type` and `key`.
            keyboard = true
            returnSends = returnSends || Self.saysSend(node)
            floor = min(floor ?? bounds.maxY, upright(node.frame).minY)
            rows.append(Row(text: "keyboard shown, top y \(Int(upright(node.frame).minY))", element: nil))
            return
        }
        let outsidePage = web
        defer { web = outsidePage }
        let outsideDock = docked
        defer { docked = outsideDock }
        if node.identifier.hasSuffix("Dock") { docked = true }
        if type == .webView { web = true }
        if type == .navigationBar, navigationTitle == nil, !node.identifier.isEmpty { navigationTitle = node.identifier }
        if type == .scrollView || type == .table || type == .collectionView || type == .webView {
            let seen = upright(node.frame).intersection(bounds)
            // A wrapper and the list inside it are one pane.
            if seen.width > 80, seen.height > 120,
               !panes.contains(where: { abs($0.midX - seen.midX) < 40 && abs($0.midY - seen.midY) < 80 }) {
                panes.append(seen)
            }
        }
        let outside = helping
        // iOS 27 gives the suggestions bar no identifier, only this name. In another language a covered
        // tap still gets there, by the slower retry.
        if node.identifier == "SystemInputAssistantView" || (type == .other && node.label == "Typing Predictions") {
            helping = true
            // The bar of suggestions covers what is under it, the same as the keys do.
            let bar = upright(node.frame)
            if bar.height > 10, bar.minY > bounds.midY { floor = min(floor ?? bounds.maxY, bar.minY) }
        }
        defer { helping = outside }
        let within = flipping
        defer { flipping = within }
        var named = named
        // A popover or sheet shows only what is inside it; the rest of its list is off screen.
        let outsideClip = clip
        defer { clip = outsideClip }
        if type == .sheet || type == .popover || type == .menu {
            let frame = upright(node.frame).intersection(bounds)
            if frame.width > 80, frame.height > 80 { (clip, opening) = (frame, frame) }
        }
        if type == .alert || type == .sheet || type == .popover || type == .menu {
            let name = clean(node.label.isEmpty ? node.identifier : node.label)
            rows.append(Row(text: "\(kind(type)) open \(quote(name))", element: nil))
            openings.append(name)
        } else if let found = element(node, named: named) {
            rows.append(Row(text: "", element: found))
            if web { page = true }
            named.append(clean(node.label))
            if type == .switch || type == .toggle { flipping = true }
        }
        // A page control's dots are its own drawing; its line already says which page.
        if type == .pageIndicator { return }
        let around = hosted
        for child in node.children {
            // In a turned window a widget's content restarts at 0,0, already upright, its sides swapped.
            let own = child.frame, outer = node.frame
            if turned, around == nil, own.origin == .zero, outer.origin != .zero, own.width > 0, own.height > 0,
               abs(own.width - outer.height) < 2, abs(own.height - outer.width) < 2 {
                hosted = upright(outer).origin
            }
            visit(child, named: named)
            hosted = around
        }
    }

    /// Above or below only: what lies off to a side is another page, and takes a swipe.
    private mutating func note(_ node: any XCUIElementSnapshot, at center: CGPoint) {
        guard center.x >= 0, center.x <= bounds.maxX, beyond.count < 300 else { return }
        let type = node.elementType
        let rank: Int
        switch type {
        case .button, .textField, .secureTextField, .searchField, .textView: rank = 0
        case .switch, .toggle, .link, .cell, .checkBox, .radioButton, .slider, .menuItem, .segmentedControl: rank = 1
        case .staticText: rank = 2
        default: return
        }
        let label = node.label
        let name = clean(label)
        guard !name.isEmpty, !assetName(name) else { return }
        beyond.append(Beyond(name: name, label: label, kind: kind(type), rank: rank, center: center))
    }

    private func assetName(_ name: String) -> Bool {
        let parts = name.split(separator: ".", omittingEmptySubsequences: false)
        return parts.count > 1 && parts.allSatisfy { part in
            !part.isEmpty && part.allSatisfy { $0.isASCII && ($0.isLowercase || $0.isNumber || $0 == "_") }
        }
    }

    private mutating func element(_ node: any XCUIElementSnapshot, named: [String]) -> Found? {
        let type = node.elementType
        // The unnamed switch inside a switch row is the row's own thumb, not a second switch.
        if flipping, type == .switch || type == .toggle, node.label.isEmpty { return nil }
        // Some Home icons in a turned window arrive already upright, placed within their own page.
        // The image in an app's icon tells which: taller than wide when upright, however long the
        // name is. A folder holds no such image, and its own shape only suggests an answer, so the
        // name printed under it decides. The picture places them.
        let own = node.frame
        let image = type == .icon ? node.children.first.map(\.frame).flatMap { $0.width > 0 ? $0 : nil } : nil
        let tall = image.map { $0.height > $0.width } ?? (own.width < own.height * 1.2)
        let asked = turned && hosted == nil && !docked && type == .icon && own.height < 120
        // A folded phone can report some icons and small widgets turned, in an upright window: the sideways image
        // shows it. Their row is then right and their column is off by an unknown amount, the same
        // for all of them, so their names on the screen place them.
        // A widget that is meant to be wide is about twice as wide as tall.
        let crossed = !turned && hosted == nil && !docked && type == .icon
            && image.map { $0.width > $0.height + 4 && $0.width < $0.height * 1.5 } == true
        let local = crossed || asked && (image == nil || tall)
        // Where an unsure one stays if its name is not read.
        let stays = local && !crossed && !tall
        let frame = crossed ? CGRect(x: -own.maxY, y: own.minX, width: own.height, height: own.width)
            : local && !stays ? own : upright(own)
        // Off screen means it cannot be touched without scrolling first.
        guard frame.width > 1, frame.height > 1 else { return nil }
        guard local || (clip ?? bounds).contains(CGPoint(x: frame.midX, y: frame.midY)) else {
            note(node, at: CGPoint(x: frame.midX.rounded(), y: frame.midY.rounded()))
            return nil
        }
        let placeholder = clean(node.placeholderValue ?? "")
        var name = clean(node.label)
        // Our own pill: it says an agent is here, which the agent knows.
        if name.hasPrefix("Pilot is "), type != .button { return nil }
        var value = node.value.map { clean("\($0)", limit: 2000) } ?? ""
        if value == placeholder { value = "" }
        let interactive: Set<XCUIElement.ElementType> = [
            .button, .cell, .textField, .secureTextField, .searchField, .textView, .switch, .toggle, .slider,
            .link, .tab, .icon, .menuItem, .checkBox, .radioButton, .picker, .pickerWheel, .stepper, .datePicker,
            .segmentedControl, .pageIndicator,
        ]
        let editable = type == .textField || type == .secureTextField || type == .searchField || type == .textView
        if name.isEmpty { name = placeholder.isEmpty ? clean(node.title) : placeholder }
        if interactive.contains(type) {
            // An unnamed row whose text is listed under it adds nothing.
            if name.isEmpty, value.isEmpty, type == .cell { return nil }
            // Some identifiers are records, not names (Safari's tabs carry a long one): noise to a reader.
            if name.isEmpty, !(node.identifier.contains("?") && node.identifier.contains("=")) { name = clean(node.identifier) }
        } else {
            if name.isEmpty, value.isEmpty { return nil }
            // An icon's file name ("wifi.statusbar") is decoration, not something written there.
            if type == .image, value.isEmpty, assetName(name) { return nil }
            // Page sized wrappers and scroll bars are layout, not things to press.
            if type != .staticText, type != .image,
               frame.width * frame.height > bounds.width * bounds.height * 0.5 { return nil }
            if value.hasSuffix("%"), min(frame.width, frame.height) <= 40,
               max(frame.width, frame.height) > 5 * min(frame.width, frame.height) { return nil }
            // A label repeating the control it sits in is not a second thing to press.
            if value.isEmpty, named.contains(where: { !$0.isEmpty && $0.contains(name) }) { return nil }
        }
        // The suggestion slots with nothing in them are noise.
        if helping, node.label.isEmpty, value.isEmpty { return nil }
        if bytes > 24_000 { return nil }
        var center = CGPoint(x: frame.midX.rounded(), y: frame.midY.rounded())
        // A switch is often listed as its whole row, where only the far end answers a touch.
        if type == .switch || type == .toggle, frame.width > 120 {
            let part = thumb(in: node, narrower: frame.width * 0.6)
            center = CGPoint(x: (part?.midX ?? frame.maxX - 45).rounded(), y: (part?.midY ?? frame.midY).rounded())
        }
        let head = "(\(Int(center.x)),\(Int(center.y))) \(kind(type))" + (name.isEmpty ? "" : " \(quote(name))")
        var tail = ""
        if !value.isEmpty, value != name { tail += "  [value:\(quote(String(value.prefix(500))))]" }
        if editable, !placeholder.isEmpty, placeholder != name { tail += "  [hint:\(quote(placeholder))]" }
        let focused = editable && ((node as? NSObject)?.value(forKey: "hasKeyboardFocus") as? Bool ?? false)
        if focused { tail += "  [focused]" }
        if node.isSelected { tail += "  [selected]" }
        if !node.isEnabled { tail += "  [disabled]" }
        bytes += head.utf8.count + tail.utf8.count
        return Found(key: "\(type.rawValue)|\(name)|\(node.identifier)|\(Int(center.x)),\(Int(center.y))",
                     head: head, tail: tail, center: center, value: value, focused: focused,
                     secure: type == .secureTextField, kind: kind(type), name: name, frame: frame, helper: helping, identifier: clean(node.identifier), local: local, stays: stays)
    }

    private func thumb(in node: any XCUIElementSnapshot, narrower width: CGFloat) -> CGRect? {
        for child in node.children {
            let frame = upright(child.frame)
            if child.elementType == .switch || child.elementType == .toggle, frame.width > 1, frame.width < width { return frame }
            if let found = thumb(in: child, narrower: width) { return found }
        }
        return nil
    }

    private func upright(_ f: CGRect) -> CGRect {
        if let hosted { return f.offsetBy(dx: hosted.x, dy: hosted.y) }
        guard turned else { return f.offsetBy(dx: shift.x, dy: shift.y) }
        return panel == .right
            ? CGRect(x: bounds.width - f.maxY, y: f.minX, width: f.height, height: f.width)
            : CGRect(x: f.minY, y: bounds.height - f.maxX, width: f.height, height: f.width)
    }

    private func clean(_ text: String, limit: Int = 200) -> String {
        let flat = text.replacingOccurrences(of: "\n", with: " ").replacingOccurrences(of: "\"", with: "'")
        return String(flat.trimmingCharacters(in: .whitespaces).prefix(limit))
    }

    private func quote(_ text: String) -> String { "\"\(text)\"" }

    private func kind(_ type: XCUIElement.ElementType) -> String {
        switch type {
        case .button: "button"
        case .staticText: "text"
        case .textField: "textfield"
        case .secureTextField: "securefield"
        case .searchField: "searchfield"
        case .textView: "textarea"
        case .switch, .toggle: "switch"
        case .slider: "slider"
        case .cell: "cell"
        case .link: "link"
        case .tab: "tab"
        case .image: "image"
        case .icon: "icon"
        case .menuItem: "menuitem"
        case .picker, .pickerWheel, .datePicker: "picker"
        case .segmentedControl: "segments"
        case .stepper: "stepper"
        case .pageIndicator: "pages"
        case .checkBox: "checkbox"
        case .radioButton: "radio"
        case .alert: "alert"
        case .sheet: "sheet"
        case .popover: "popover"
        case .menu: "menu"
        default: "item"
        }
    }
}

/// What a reply says of a screen. The lines themselves stay whole: they are what a step is
/// checked and searched against. Here a row iOS lists two or three times is said once, layout is
/// left out, and plain buttons share a line, since they are pressed by name or #id.
func packed(_ lines: [String]) -> [String] {
    struct Row { let line: String; let kind: String; let name: String; let id: String; let rest: String }
    let shape = #/^\(-?\d+,-?\d+\) (\w+)(?: "(.*?)")?  \[id:(\d+)\](.*)$/#
    let rows = lines.map { line -> Row in
        guard let m = line.wholeMatch(of: shape) else { return Row(line: line, kind: "", name: "", id: "", rest: "") }
        return Row(line: line, kind: String(m.1), name: m.2.map(String.init) ?? "", id: String(m.3), rest: String(m.4))
    }
    let pressed: Set<String> = ["button", "cell", "switch", "link", "icon"]
    let switches = Set(rows.filter { $0.kind == "switch" }.map(\.name))
    let buttons = Set(rows.filter { $0.kind == "button" }.map(\.name))
    func words(_ text: String) -> Set<Substring> { Set(text.split { $0 == " " || $0 == "," }) }
    func place(_ line: String) -> (x: Int, y: Int) {
        let n = line.dropFirst().prefix { $0 != ")" }.split(separator: ",").compactMap { Int($0) }
        return n.count == 2 ? (n[0], n[1]) : (0, 0)
    }
    let controls = rows.filter { pressed.contains($0.kind) }.map { (words: words($0.name), at: place($0.line)) }
    var said: Set<String> = []
    // One value on four or more buttons ("Page 1 of 3") says where they are, not what each is.
    let same = Dictionary(grouping: rows.filter { $0.kind == "button" && $0.rest.contains("[value:") }, by: \.rest)
        .filter { $0.value.count >= 4 }
    let kept = rows.map { row in
        row.kind == "button" && same[row.rest] != nil ? Row(line: row.line, kind: row.kind, name: row.name, id: row.id, rest: "") : row
    }.filter { row in
        if row.kind.isEmpty { return true }
        // A class name ("ExpandingLabelTextView") is not what a thing is called.
        let name = row.name.hasSuffix("TextView") ? "" : row.name
        if name.contains("scroll bar") || (row.kind == "item" && (name.hasSuffix("oolbar") || name == "Sidebar")) { return false }
        if name == "chevron" || (row.kind == "image" && name == "Forward") { return false }
        if row.kind == "cell", buttons.contains(name) || switches.contains(name) { return false }
        if row.kind == "button", switches.contains(name) { return false }
        // Words a control already carries ("9:09 AM" under its note) are not a second thing.
        if ["text", "item", "textarea"].contains(row.kind), name.count > 2, !row.rest.contains("[value:"),
           // Only where that control is: a card's title beside a list row of the same name stays.
           controls.contains(where: { words(name).isSubset(of: $0.words) && abs($0.at.x - place(row.line).x) <= 220
               && abs($0.at.y - place(row.line).y) <= 44 }) { return false }
        // One long text is often listed twice, once by name and once as a value.
        if row.kind == "textarea" {
            let words = name.isEmpty ? String(row.rest.drop { $0 != "\"" }.dropFirst()) : name
            return said.insert("textarea|\(words.prefix(60))").inserted
        }
        return name.isEmpty || said.insert("\(row.kind)|\(name)|\(row.rest)").inserted
    }
    // A name two things share needs its place to be told apart.
    let shared = Dictionary(grouping: kept.filter { !$0.name.isEmpty }, by: \.name).filter { $0.value.count > 1 }
    var out: [String] = [], names: [String] = [], labels: [String] = [], flips: [String] = [], icons: [String] = []
    // A month grid is one line per day; the day, how much is on it and its id say the same.
    let day = #/(?:Today, )?\w+day, (\w{3})\w* (\d{1,2})/#
    let grid = kept.filter { $0.name.wholeMatch(of: day) != nil }.count >= 14
    var days: [String] = [], month = ""
    // Four or more of one name, told apart by value (tabs): the name once, then each value and id.
    let value = #/  \[value:"(.*)"\](  \[selected\])?/#
    let alike = Dictionary(grouping: kept.filter { !$0.name.isEmpty && $0.rest.wholeMatch(of: value) != nil }) { "\($0.kind) \"\($0.name)\"" }
        .filter { $0.value.count >= 4 }
    var grouped: Set<String> = []
    for (head, rows) in alike.sorted(by: { $0.key < $1.key }) {
        let each = rows.map { row -> String in
            grouped.insert(row.id)
            let m = row.rest.wholeMatch(of: value)!
            return "\(m.1.prefix(24)) #\(row.id)\(m.2 == nil ? "" : " (selected)")"
        }
        out.append("\(rows.count) x \(head) (tap by #id): " + each.joined(separator: "; "))
    }
    for row in kept where !grouped.contains(row.id) {
        if grid, row.kind == "button", let date = row.name.wholeMatch(of: day) {
            let count = row.rest.firstMatch(of: #/(\d+) events?/#).map { "(\($0.1))" } ?? ""
            let said = month == date.1 ? String(date.2) : "\(date.1) \(date.2)"
            month = String(date.1)
            days.append("\(said)\(count)=#\(row.id)\(row.rest.contains("[selected]") ? "*" : "")")
            continue
        }
        let plain = !row.name.isEmpty && shared[row.name] == nil && (row.rest.isEmpty || row.rest == "  [selected]")
        let mark = row.rest.isEmpty ? "" : " (selected)"
        if row.kind == "switch", !row.name.isEmpty, shared[row.name] == nil,
           let on = row.rest.wholeMatch(of: #/  \[value:"([01])"\](  \[disabled\])?/#) {
            flips.append("\(row.name.prefix(40)) #\(row.id) \(on.1 == "1" ? "on" : "off")\(on.2 == nil ? "" : " (disabled)")")
        } else if row.kind == "icon", !row.name.isEmpty, shared[row.name] == nil {
            // An icon's value only says what it is: its badge is all that is worth keeping.
            let badge = row.rest.firstMatch(of: #/(\d[\d,]*) (new|unread)/#).map { " (\($0.1))" } ?? ""
            icons.append("\(row.name.replacingOccurrences(of: " folder", with: "/"))\(badge)")
        } else if plain, ["button", "cell", "link"].contains(row.kind) {
            names.append("\(cut(row.name, 40)) #\(row.id)\(mark)")
        } else if plain, ["text", "item", "image"].contains(row.kind) {
            labels.append("\(cut(row.name, 120)) #\(row.id)\(mark)")
        } else if row.kind == "pages", row.name.isEmpty {
            continue
        } else if row.kind.isEmpty {
            out.append(row.line)
        } else {
            // A screenful of someone's article is not needed to act on it; `look` reads it whole.
            out.append(row.line.replacing(#/"([^"]{80})[^"]+"/#) { "\"\($0.1)...\"" })
        }
    }
    if !names.isEmpty { out.append("buttons (tap by name or #id): " + names.joined(separator: "; ")) }
    if !days.isEmpty { out.append("days (tap by #id; (n) events, * selected): " + days.joined(separator: " ")) }
    if !labels.isEmpty { out.append("also shown: " + labels.joined(separator: "; ")) }
    if !flips.isEmpty { out.append("switches: " + flips.joined(separator: "; ")) }
    if !icons.isEmpty { out.append("icons, tap by name (folders end in /, (n) is its badge): " + icons.joined(separator: "; ")) }
    return out
}

/// Says when it has been cut, so a half sentence is not reported as the whole one.
private func cut(_ name: String, _ most: Int) -> String {
    name.count > most ? "\(name.prefix(most))..." : name
}

/// Keeps a dense screen's reply short. The shared lines give up their oldest ids first: what
/// has been there since before (a sidebar) goes before what just appeared.
func fitted(_ lines: [String], to budget: Int) -> [String] {
    var out = lines, lists: [Int: [String]] = [:], dropped: [Int: Int] = [:]
    for (at, line) in lines.enumerated() where line.hasPrefix("buttons (") || line.hasPrefix("also shown: ") {
        guard let colon = line.range(of: ": ") else { continue }
        lists[at] = line[colon.upperBound...].components(separatedBy: "; ")
    }
    func precious(_ entry: String) -> Bool { entry.firstMatch(of: #/^(?i:new|add|done|save|create|next|continue|search|compose)\b/#) != nil }
    func id(_ entry: String) -> Int { entry.firstMatch(of: #/#(\d+)(?: \(selected\))?$/#).flatMap { Int($0.1) } ?? .max }
    var size = out.reduce(0) { $0 + $1.count + 1 }
    while size > budget {
        // Read-only words are what gets reported back, so buttons are not spared for them or they for buttons.
        // The buttons that start or finish the job (New, Add, Done...) are the last to go: the model needs them most.
        let oldest = lists.compactMap { at, entries in (entries.count > 6 ? entries.indices.filter { !precious(entries[$0]) }.min { id(entries[$0]) < id(entries[$1]) } : nil).map { (at, $0, id(entries[$0])) } }
        guard let (at, index, _) = oldest.min(by: { $0.2 < $1.2 }), let entry = lists[at]?.remove(at: index) else { break }
        size -= entry.count + 2
        dropped[at, default: 0] += 1
    }
    for (at, count) in dropped {
        let head = lines[at].prefix { $0 != ":" }
        out[at] = "\(head): \((lists[at] ?? []).joined(separator: "; ")); +\(count) more (tap by name, or look)"
    }
    // Still too long: it is element rows with long words. Shorten those, then leave out the oldest.
    for most in [40, 24] where size > budget {
        out = out.map { $0.replacing(try! Regex(#""([^"]{\#(most)})[^"]+""#, as: (Substring, Substring).self)) { "\"\($0.1)...\"" } }
        size = out.reduce(0) { $0 + $1.count + 1 }
    }
    let row = #/^\(-?\d+,-?\d+\) (\w+).*?\[id:(\d+)\]/#
    var left = 0
    while size > budget {
        // What can be typed in stays: it cannot be reached by guessing its words.
        let oldest = out.indices.compactMap { at -> (Int, Int)? in
            guard let m = out[at].firstMatch(of: row), !["textfield", "textarea", "searchfield"].contains(String(m.1)) else { return nil }
            return (at, Int(m.2) ?? .max)
        }.min { $0.1 < $1.1 }
        guard let (at, _) = oldest else { break }
        size -= out.remove(at: at).count + 1
        left += 1
    }
    if left > 0 { out.append("+\(left) more rows (tap by name, or look with find)") }
    return out
}

func describeNow(before: View?, after: View, ms: Int) -> String {
    let fullLimit = 8_000, deltaLimit = 2_000, goneLines = 12
    func clip(_ text: String) -> String {
        guard text.utf8.count > fullLimit else { return text }
        var cut = text
        while cut.utf8.count > fullLimit { cut.removeLast() }
        return "\(cut)\n[cut at \(fullLimit) bytes]"
    }
    let tail = after.further(limit: 80).map { "\n" + $0 } ?? ""
    let full = { "Now: settled \(ms) ms after the action. All earlier ids are void. \(after.header)\n\(clip(fitted(packed(after.lines), to: 520).joined(separator: "\n")))" + tail }
    guard let before, before.bundle == after.bundle else { return full() }
    // What turned up off the screen (a result under the button) is worth a line: nothing else shows it.
    let had = Set(before.beyond.map(\.name) + before.elements.map(\.name))
    let fresh = after.beyond.map(\.name).filter { !had.contains($0) }.prefix(4).map { "\"\($0.prefix(80))\"" }
    let arrived = fresh.isEmpty || before.beyond.isEmpty ? "" : "\nNew off screen: \(fresh.joined(separator: ", "))"
    if before.lines == after.lines {
        // An alert or sheet in the way is usually why nothing changed, so it is named again.
        let over = after.openings.first.map { " Still open over the screen: \"\($0.prefix(90))\"." } ?? ""
        return "Now: no change seen in \(ms) ms. Ids unchanged.\(over)\(arrived)"
    }
    let old = Set(before.lines), new = Set(after.lines)
    let added = after.lines.filter { !old.contains($0) }
    let gone = before.lines.filter { !new.contains($0) }
    let addedText = packed(added).joined(separator: "\n")
    if added.count * 10 > after.lines.count * 3 || addedText.utf8.count > deltaLimit { return full() }
    var out = "Now: settled \(ms) ms after the action. \(after.header)\n"
    if !added.isEmpty { out += "New or changed:\n\(addedText)\n" }
    if !gone.isEmpty {
        // Their names are enough: they cannot be pressed any more.
        let names = gone.prefix(goneLines).compactMap { $0.firstMatch(of: #/"(.*?)"/#).map { String($0.1.prefix(30)) } }
        out += "Gone: \(names.joined(separator: "; "))\n"
        if gone.count > goneLines { out += "and \(gone.count - goneLines) more\n" }
    }
    return out + "Other ids unchanged." + arrived
}
