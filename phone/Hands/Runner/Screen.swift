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
    let frame: CGRect
    /// Part of the system's typing helper above the keys.
    let helper: Bool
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
    var header: String { "Window: \(bundle) | \(title) | screen \(Int(size.width))x\(Int(size.height))" }
    var text: String { text(further: 240) }
    func text(further limit: Int) -> String { (["\(header)"] + lines + [further(limit: limit)].compactMap { $0 }).joined(separator: "\n") }
    var focus: Element? { elements.first { $0.focused } }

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
    static func screenSize(_ screen: XCUIScreen) -> CGSize {
        let id = HandsPrivate.display(of: screen)
        if let known = sizes[id] { return known }
        var size = CGSize.zero
        if screen.responds(to: NSSelectorFromString("bounds")), let pixels = screen.value(forKey: "bounds") as? CGRect {
            let scale = UIScreen.main.scale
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

    /// The view the caller was last given. Kept apart from the reads used to wait for the screen.
    func deliver(_ view: View) { last = view }

    func read() throws -> View {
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
        var walk = Walk(bounds: bounds)
        // The home screen's own windows on the other display are laid out as that panel is built,
        // sideways to what is shown. Their frames are turned the right way up as they are read.
        if display != HandsPrivate.display(of: XCUIScreen.main) { walk.panel = picture?.imageOrientation }
        // Windows left over from the display that is off would list everything twice.
        walk.stale = folding ? XCUIScreen.screens.filter { HandsPrivate.display(of: $0) != display }.map(Self.screenSize) : []
        walk.visit(root, named: [])
        var seen: Set<String> = []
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
                                    name: found.name, frame: found.frame, helper: found.helper))
        }
        let label = root.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = [label.isEmpty ? nil : label, walk.navigationTitle].compactMap { $0 }.joined(separator: " - ")
        var view = View(bundle: bundle, title: title, heading: walk.navigationTitle ?? "", openings: walk.openings,
                        lines: lines, elements: elements, keyboard: walk.keyboard,
                        size: bounds.size, orientation: HandsPrivate.orientation(of: app),
                        display: display,
                        panes: walk.scrollable(), floor: walk.floor ?? bounds.maxY, at: Date(),
                        beyond: walk.beyond, page: walk.page)
        view.opening = walk.opening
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
    let head: String
    var tail: String
    let center: CGPoint
    let value: String
    let focused: Bool
    let secure: Bool
    let kind: String
    let name: String
    let frame: CGRect
    let helper: Bool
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
    var rows: [Row] = []
    var keyboard = false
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

    mutating func visit(_ node: any XCUIElementSnapshot, named: [String]) {
        let type = node.elementType
        if type == .window {
            if stale.contains(where: { Screen.same($0, node.frame.size) }) { return }
            let sideways = abs(node.frame.width - bounds.height) < 2 && abs(node.frame.height - bounds.width) < 2
            turned = sideways && (panel == .right || panel == .left)
        }
        if type == .keyboard {
            // Keys are noise: text goes through `type` and `key`.
            keyboard = true
            floor = min(floor ?? bounds.maxY, upright(node.frame).minY)
            rows.append(Row(text: "keyboard shown, top y \(Int(upright(node.frame).minY))", element: nil))
            return
        }
        let outsidePage = web
        defer { web = outsidePage }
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
        for child in node.children { visit(child, named: named) }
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
        let frame = upright(node.frame)
        // Off screen means it cannot be touched without scrolling first.
        guard frame.width > 1, frame.height > 1 else { return nil }
        guard (clip ?? bounds).contains(CGPoint(x: frame.midX, y: frame.midY)) else {
            note(node, at: CGPoint(x: frame.midX.rounded(), y: frame.midY.rounded()))
            return nil
        }
        let placeholder = clean(node.placeholderValue ?? "")
        var name = clean(node.label)
        var value = node.value.map { clean("\($0)", limit: 2000) } ?? ""
        if value == placeholder { value = "" }
        let interactive: Set<XCUIElement.ElementType> = [
            .button, .cell, .textField, .secureTextField, .searchField, .textView, .switch, .toggle, .slider,
            .link, .icon, .menuItem, .checkBox, .radioButton, .picker, .pickerWheel, .stepper, .datePicker,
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
                     secure: type == .secureTextField, kind: kind(type), name: name, frame: frame, helper: helping)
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
        guard turned else { return f }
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
        case .image: "image"
        case .icon: "icon"
        case .menuItem: "menuitem"
        case .picker, .pickerWheel, .datePicker: "picker"
        case .segmentedControl: "segments"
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

/// The Mac's Now section (src/live_view.rs `describe`), so the model reads one format everywhere.
func describeNow(before: View?, after: View, ms: Int) -> String {
    let fullLimit = 8_000, deltaLimit = 2_000, goneLines = 12
    func clip(_ text: String) -> String {
        guard text.utf8.count > fullLimit else { return text }
        var cut = text
        while cut.utf8.count > fullLimit { cut.removeLast() }
        return "\(cut)\n[cut at \(fullLimit) bytes]"
    }
    let tail = after.further.map { "\n" + $0 } ?? ""
    let full = { "Now: settled \(ms) ms after the action. All earlier ids are void. \(after.header)\n\(clip(after.lines.joined(separator: "\n")))" + tail }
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
    let addedText = added.joined(separator: "\n")
    if added.count * 10 > after.lines.count * 3 || addedText.utf8.count > deltaLimit { return full() }
    var out = "Now: settled \(ms) ms after the action. \(after.header)\n"
    if !added.isEmpty { out += "New or changed:\n\(addedText)\n" }
    if !gone.isEmpty {
        out += "Gone:\n\(gone.prefix(goneLines).joined(separator: "\n"))\n"
        if gone.count > goneLines { out += "and \(gone.count - goneLines) more\n" }
    }
    return out + "Other ids unchanged." + arrived
}
