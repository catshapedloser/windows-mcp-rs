import UIKit
import XCTest

/// Whether something is being pointed out right now. `Acts` owns the one value of this.
enum Marking {
    case off
    case showing(Sheet)
}

/// One drawing layer: the screen as it was, what has been drawn on it, and when it goes away.
final class Sheet {
    let window: UIWindow
    let view: View
    let picture: UIImage
    /// A tap anywhere lands here. Later marks go under it.
    let catcher: UIControl
    var taken: [CGRect]
    /// The "Tap to go back" pill, which moves to the top when a mark needs the bottom.
    var back: UIView?
    var expiry: Timer?
    /// When the last of its marks has had its time. `distantFuture` waits to be cleared.
    var until = Date.distantPast

    init(window: UIWindow, view: View, picture: UIImage, catcher: UIControl, taken: [CGRect]) {
        (self.window, self.view, self.picture, self.catcher, self.taken) = (window, view, picture, catcher, taken)
    }
}

/// Pointing things out on the phone. iOS lets no app draw over another, so this shows the screen
/// as it was just now and draws on that. It stays until the next action, a tap, or its time is up.
extension Acts {
    static let markVerbs: Set<String> = ["highlight", "circle", "box", "arrow", "label", "scribble", "annotate"]

    static func marks(_ line: String) -> Bool { markVerbs.contains(String(line.prefix(while: { $0 != " " }))) }

    struct Mark {
        var path: UIBezierPath?
        var note = ""
        /// What the note belongs to. A note sits where it hides the least around this.
        var about: CGRect = .zero
        /// Set when the caller said exactly where the note goes.
        var exact = false
        var color: UIColor = Acts.ink
        var width: CGFloat = 4 * Acts.zoom
        var fill: UIColor?
        /// Marks with a tag can be taken off again on their own: `unmark that-tag`.
        var tag = ""
        /// Seconds the caller asked for; 0 is until cleared.
        var ttl: Double?
        var drawing = false
    }

    /// As long as the call's words take to read, never under 12 s (the Mac's 4 and 5 s were gone
    /// before the reply that pointed at them was; a tap here ends it sooner), ten minutes for a
    /// drawing. The phone shows one picture, so it goes with its longest mark.
    static func life(of marks: [Mark]) -> Double? {
        let letters = marks.reduce(0) { $0 + $1.note.count }
        let words = letters > 0 ? min(60, max(12, 2.5 + 0.06 * Double(letters))) : 12
        let lives = marks.map { $0.ttl ?? ($0.drawing ? 600 : words) }
        return lives.contains(0) ? nil : lives.max()
    }

    static let ink = UIColor(red: 0.78, green: 0.52, blue: 1, alpha: 1)

    /// Marks follow the screen, as on the Mac: an unfolded screen is read from further off.
    /// Set from each screen before anything is made for it. Widths the caller gave are kept.
    static var zoom: CGFloat = 1
    /// Marks grow with the screen's width, so a line and a note are as big a share of the unfolded
    /// screen as of the folded one (466 points wide is 1).
    static func zoom(for size: CGSize) -> CGFloat { min(2.4, max(1, size.width / 466)) }

    /// Lines that follow each other are one picture, and marks asked for while it is up join it.
    /// Says so if an alert is now in front of the drawing.
    func show(_ lines: [String]) throws -> String? {
        let view = try underMarks ?? screen.read()
        Self.zoom = Self.zoom(for: view.size)
        let marks = try lines.flatMap { line in
            try line.hasPrefix("annotate ") ? annotations(String(line.dropFirst("annotate ".count)), on: view) : [mark(line, on: view)]
        }
        let sheet = try underMarks.flatMap { _ -> Sheet? in
            guard case let .showing(sheet) = marking else { return nil }
            return sheet
        } ?? lay(over: view)
        let canvas = sheet.window.rootViewController!.view!
        var at = CACurrentMediaTime() + 0.25
        let grain = Grain(sheet.picture, size: view.size)
        // The way back gives up its place to a mark: it goes to the other end of the screen.
        if let back = sheet.back, marks.contains(where: { $0.about.intersects(back.frame) || $0.path?.bounds.intersects(back.frame) == true }) {
            sheet.taken.removeAll { $0 == back.frame }
            back.center = CGPoint(x: back.center.x, y: back.center.y > view.size.height / 2 ? 34 : view.size.height - 34)
            sheet.taken.append(back.frame)
        }
        // Notes keep off each other, off what is being pointed at, and off the way back.
        var taken = sheet.taken + marks.filter { !$0.exact && $0.about != .zero }.map(\.about)
        // A long drawing is hurried so that it never takes more than a few seconds.
        let natural = marks.compactMap(\.path).reduce(0) { $0 + Self.time(Self.length($1)) }
        let pace = min(1, 6 / max(0.001, natural))
        var told: [[String: Any]] = [], notes: [[String: Any]] = []
        for mark in marks {
            if let path = mark.path {
                let time = Self.time(Self.length(path)) * pace
                let drawn = Self.stroke(path, mark, at: at, for: time)
                drawn.name = mark.tag
                canvas.layer.addSublayer(drawn)
                at += time
                told.append(["d": Self.data(path), "color": Self.hex(mark.color), "width": Double(mark.width),
                             "fill": mark.fill.map(Self.hex) ?? "", "time": time, "tag": mark.tag])
            }
            if !mark.note.isEmpty {
                var pill = Self.pill(mark.note)
                pill.layer.borderColor = mark.color.cgColor
                if mark.exact {
                    pill.center = CGPoint(x: mark.about.midX, y: mark.about.midY)
                    pill.frame = Self.kept(pill.frame, within: view.size)
                } else {
                    var best = grain.quietest(pill.frame.size, around: mark.about, avoiding: taken)
                    // Wrapped, it may fit a blank patch that one long line cannot.
                    let beside = max(mark.about.minX, view.size.width - mark.about.maxX) - 14 * Self.zoom
                    let wrapped = min(beside, max(96 * Self.zoom, pill.frame.width * 0.7))
                    if wrapped >= 96 * Self.zoom, wrapped < pill.frame.width {
                        let narrow = Self.pill(mark.note, within: wrapped)
                        let tried = grain.quietest(narrow.frame.size, around: mark.about, avoiding: taken)
                        if tried.score + 2 < best.score { (pill, best) = (narrow, tried) }
                    }
                    pill.frame = best.box
                }
                taken.append(pill.frame)
                notes.append(["x": Double(pill.frame.midX), "y": Double(pill.frame.midY), "text": mark.note,
                              "color": Self.hex(mark.color), "tag": mark.tag])
                pill.alpha = 0
                pill.layer.name = mark.tag
                canvas.insertSubview(pill, belowSubview: sheet.catcher)
                UIView.animate(withDuration: 0.25, delay: at - CACurrentMediaTime()) { pill.alpha = 1 }
                at += 0.15
            }
        }
        for mark in marks { Trace.shared.mark(mark.path?.bounds ?? (mark.about == .zero ? nil : mark.about)) }
        for note in notes { if let x = note["x"] as? Double, let y = note["y"] as? Double { Trace.shared.mark(CGRect(x: x - 60, y: y - 20, width: 120, height: 40)) } }
        Trace.shared.add("draw", ["strokes": told, "notes": notes], on: view.size)
        sheet.taken = taken
        sheet.expiry?.invalidate()
        // Counted from when it has all drawn.
        let ends = Self.life(of: marks).map { Date(timeIntervalSinceNow: $0 + max(0, at - CACurrentMediaTime())) }
        sheet.until = max(sheet.until, ends ?? .distantFuture)
        if sheet.until != .distantFuture {
            sheet.expiry = Timer.scheduledTimer(withTimeInterval: max(1, sheet.until.timeIntervalSinceNow), repeats: false) { [weak self] _ in self?.later { self?.clearMarks() } }
        }
        marking = .showing(sheet)
        // Until it has all drawn, so the film and any picture show the whole thing.
        wait(at - CACurrentMediaTime() + 0.2)
        screen.acted()
        return screen.alertUp ? "an alert is in front of your marks; answer it, then draw again" : nil
    }

    /// A window over everything showing the screen as it is, ready to be drawn on.
    private func lay(over view: View) throws -> Sheet {
        clearMarks()
        // The card is tucked away for the picture, or it would be frozen into it.
        guard let picture = withoutCard({ HandsPrivate.frame(ofDisplay: view.display) }) else { throw ActError(why: "could not picture the screen to draw on") }
        XCUIApplication(bundleIdentifier: Bundle.main.bundleIdentifier ?? "").activate()
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first else {
            throw ActError(why: "nowhere to draw: the runner has no window")
        }
        let window = UIWindow(windowScene: scene)
        window.windowLevel = .alert + 1
        window.rootViewController = Bare()
        let canvas = window.rootViewController!.view!
        canvas.backgroundColor = .black
        let shown = UIImageView(image: picture)
        shown.frame = CGRect(origin: .zero, size: view.size)
        canvas.addSubview(shown)
        window.isHidden = false
        let back = Self.pill("Tap to go back")
        back.center = CGPoint(x: view.size.width / 2, y: view.size.height - 34)
        back.alpha = 0.75
        canvas.addSubview(back)
        let catcher = UIControl(frame: shown.frame)
        catcher.addAction(UIAction { [weak self] _ in self?.later { self?.clearMarks() } }, for: .touchDown)
        canvas.addSubview(catcher)
        let sheet = Sheet(window: window, view: view, picture: picture, catcher: catcher, taken: [back.frame])
        sheet.back = back
        return sheet
    }

    /// Back to where the phone was, unless the owner has already gone somewhere else themselves.
    func clearMarks() {
        guard case let .showing(sheet) = marking else { return }
        let (window, view) = (sheet.window, sheet.view)
        marking = .off
        Trace.shared.add("clear")
        sheet.expiry?.invalidate()
        // Drawn over the hosting app itself, there is nowhere to go back to: the window just closes.
        if UIApplication.shared.applicationState == .active, view.bundle != Bundle.main.bundleIdentifier {
            // The picture stays up while iOS switches, so there is no black flash on the way.
            // The Home Screen is brought forward like any app: the simulated Home button does nothing
            // over a folding phone's own apps.
            XCUIApplication(bundleIdentifier: view.bundle).activate()
            let gone = Date(timeIntervalSinceNow: 3)
            while UIApplication.shared.applicationState == .active, Date() < gone { wait(0.05) }
            screen.acted()
            still(within: 1.2, every: 0.1)
        }
        window.isHidden = true
        screen.acted()
    }

    /// While marks are up the screen underneath is the one they were drawn on.
    var underMarks: View? {
        guard case let .showing(sheet) = marking, UIApplication.shared.applicationState == .active else { return nil }
        return sheet.view
    }

    /// The pen's speed, as on the desktop: 2600 points a second, no stroke quicker than 0.08 s or slower than 0.7 s.
    private static func time(_ length: CGFloat) -> Double { min(0.7, max(0.08, Double(length) / 2600)) }

    private static func length(_ path: UIBezierPath) -> CGFloat {
        var total: CGFloat = 0, at = CGPoint.zero, start = CGPoint.zero
        func reach(_ points: [CGPoint]) {
            for p in points {
                total += hypot(p.x - at.x, p.y - at.y)
                at = p
            }
        }
        path.cgPath.applyWithBlock { element in
            let p = element.pointee.points
            switch element.pointee.type {
            case .moveToPoint: (at, start) = (p[0], p[0])
            case .addLineToPoint: reach([p[0]])
            case .addQuadCurveToPoint: reach([p[0], p[1]])
            case .addCurveToPoint: reach([p[0], p[1], p[2]])
            case .closeSubpath: reach([start])
            @unknown default: break
            }
        }
        return max(1, total)
    }

    /// The path as SVG path data, which is what a watcher on the Mac draws.
    private static func data(_ path: UIBezierPath) -> String {
        var out = ""
        func say(_ command: String, _ points: [CGPoint]) {
            out += command + points.map { String(format: "%.1f %.1f", $0.x, $0.y) }.joined(separator: " ")
        }
        path.cgPath.applyWithBlock { element in
            let p = element.pointee.points
            switch element.pointee.type {
            case .moveToPoint: say("M", [p[0]])
            case .addLineToPoint: say("L", [p[0]])
            case .addQuadCurveToPoint: say("Q", [p[0], p[1]])
            case .addCurveToPoint: say("C", [p[0], p[1], p[2]])
            case .closeSubpath: out += "Z"
            @unknown default: break
            }
        }
        return out
    }

    private static func hex(_ color: UIColor) -> String {
        var (r, g, b, a): (CGFloat, CGFloat, CGFloat, CGFloat) = (0, 0, 0, 0)
        color.getRed(&r, green: &g, blue: &b, alpha: &a)
        return String(format: "#%02x%02x%02x", Int(r * 255), Int(g * 255), Int(b * 255))
    }

    /// A stroke as the desktop draws it: a dark edge under the colour, a pen tip that rides along,
    /// and any fill washing in once the outline is closed.
    private static func stroke(_ path: UIBezierPath, _ mark: Mark, at begin: CFTimeInterval, for time: Double) -> CALayer {
        let group = CALayer()
        func line(_ color: UIColor, _ width: CGFloat, _ fill: UIColor?) -> CAShapeLayer {
            let layer = CAShapeLayer()
            layer.path = path.cgPath
            layer.fillColor = fill?.cgColor
            layer.strokeColor = color.cgColor
            layer.lineWidth = width
            layer.lineCap = .round
            layer.lineJoin = .round
            let draw = CABasicAnimation(keyPath: "strokeEnd")
            (draw.fromValue, draw.toValue, draw.duration, draw.beginTime) = (0, 1, time, begin)
            draw.fillMode = .backwards
            draw.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
            layer.add(draw, forKey: "draw")
            if let fill {
                let wash = CABasicAnimation(keyPath: "fillColor")
                (wash.fromValue, wash.toValue) = (UIColor.clear.cgColor, fill.cgColor)
                (wash.beginTime, wash.duration, wash.fillMode) = (begin + time, 0.18, .backwards)
                layer.add(wash, forKey: "wash")
            }
            return layer
        }
        group.addSublayer(line(UIColor.black.withAlphaComponent(0.4), mark.width + 2.5, nil))
        group.addSublayer(line(mark.color, mark.width, mark.fill))
        let size = max(12, mark.width + 8)
        let tip = CALayer()
        tip.bounds = CGRect(x: 0, y: 0, width: size, height: size)
        tip.cornerRadius = size / 2
        tip.backgroundColor = mark.color.cgColor
        tip.borderColor = UIColor.white.cgColor
        tip.borderWidth = 2
        tip.opacity = 0
        let travel = CAKeyframeAnimation(keyPath: "position")
        (travel.path, travel.calculationMode) = (path.cgPath, .paced)
        travel.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        let visible = CABasicAnimation(keyPath: "opacity")
        (visible.fromValue, visible.toValue) = (1, 1)
        let ride = CAAnimationGroup()
        (ride.animations, ride.beginTime, ride.duration) = ([travel, visible], begin, time)
        tip.add(ride, forKey: "ride")
        group.addSublayer(tip)
        return group
    }

    /// Takes off the marks carrying this tag, leaving the rest.
    func unmark(_ tag: String) throws {
        guard case let .showing(sheet) = marking, let canvas = sheet.window.rootViewController?.view else {
            throw ActError(why: "nothing is marked")
        }
        let drawn = canvas.layer.sublayers?.filter { $0.name == tag } ?? []
        guard !drawn.isEmpty else { throw ActError(why: "no mark is tagged \(tag)") }
        for view in canvas.subviews where view.layer.name == tag { view.removeFromSuperview() }
        drawn.forEach { $0.removeFromSuperlayer() }
        Trace.shared.add("clear", ["tag": tag])
    }

    static func kept(_ box: CGRect, within size: CGSize) -> CGRect {
        CGRect(x: min(max(8, box.minX), size.width - box.width - 8),
               y: min(max(8, box.minY), size.height - box.height - 8),
               width: box.width, height: box.height)
    }

    /// The picture, small and grey, to tell blank patches from ones with something on them.
    private struct Grain {
        private static let shrink = 3
        private let width: Int, height: Int
        private let size: CGSize
        private var grey: [UInt8]

        init(_ picture: UIImage, size: CGSize) {
            self.size = size
            let width = max(1, Int(size.width) / Self.shrink), height = max(1, Int(size.height) / Self.shrink)
            (self.width, self.height) = (width, height)
            var grey = [UInt8](repeating: 0, count: width * height)
            grey.withUnsafeMutableBytes { bytes in
                let context = CGContext(data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                                        space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)
                guard let context else { return }
                // Through UIKit, which turns the picture the way it is shown; its raw pixels lie the panel's way.
                context.translateBy(x: 0, y: CGFloat(height))
                context.scaleBy(x: 1, y: -1)
                UIGraphicsPushContext(context)
                picture.draw(in: CGRect(x: 0, y: 0, width: width, height: height))
                UIGraphicsPopContext()
            }
            self.grey = grey
        }

        /// How much changes from dot to dot inside `box`: near nothing over a blank patch.
        private func busy(_ box: CGRect) -> Double {
            let s = CGFloat(Self.shrink)
            let x0 = max(0, Int(box.minX / s)), x1 = min(width - 1, Int(box.maxX / s))
            let y0 = max(0, Int(box.minY / s)), y1 = min(height - 1, Int(box.maxY / s))
            guard x1 > x0, y1 >= y0 else { return 255 }
            var sum = 0
            for y in y0...y1 {
                for x in x0..<x1 { sum += abs(Int(grey[y * width + x + 1]) - Int(grey[y * width + x])) }
            }
            return Double(sum) / Double((x1 - x0) * (y1 - y0 + 1))
        }

        /// The busiest slice of `box`, so a note with one end on words is not passed for being blank elsewhere.
        private func crowded(_ box: CGRect) -> Double {
            let slices = max(1, Int((box.width / 24).rounded()))
            let width = box.width / CGFloat(slices)
            return (0..<slices).map { busy(CGRect(x: box.minX + CGFloat($0) * width, y: box.minY, width: width, height: box.height)) }.max() ?? 255
        }

        /// The places a person would put a note, best first; the blankest free one wins.
        func quietest(_ note: CGSize, around mark: CGRect, avoiding taken: [CGRect]) -> (box: CGRect, score: Double) {
            let w = note.width, h = note.height
            let spots = [CGPoint(x: mark.midX - w / 2, y: mark.maxY + 6), CGPoint(x: mark.midX - w / 2, y: mark.minY - h - 6),
                         CGPoint(x: mark.maxX - w - 44, y: mark.midY - h / 2), CGPoint(x: mark.maxX - w, y: mark.maxY + 6),
                         CGPoint(x: mark.maxX - w, y: mark.minY - h - 6), CGPoint(x: mark.minX, y: mark.maxY + 6),
                         CGPoint(x: mark.maxX + 6, y: mark.midY - h / 2), CGPoint(x: mark.minX - w - 6, y: mark.midY - h / 2)]
            let scored = spots.enumerated().map { index, spot -> (box: CGRect, score: Double) in
                let box = Acts.kept(CGRect(origin: spot, size: note), within: size)
                // Inside its own mark a note is fine as long as that part is blank; over another note it is not.
                let covered = taken.filter { $0 != mark }.contains { $0.intersects(box) }
                // On top of what it is pointing at it hides the very thing, so that is a last choice.
                let own = mark.width > 0 && mark.intersects(box.insetBy(dx: 2, dy: 2)) ? 12.0 : 0
                return (box, crowded(box) + Double(index) * 0.3 + own + (covered ? 1000 : 0))
            }
            return scored.min { $0.score < $1.score }!
        }
    }

    private static func pill(_ text: String, within: CGFloat? = nil) -> UIView {
        let within = within ?? 344 * zoom
        let label = UILabel()
        label.text = text
        label.font = .systemFont(ofSize: 15 * zoom, weight: .semibold)
        label.textColor = .white
        label.numberOfLines = 0
        let fit = label.sizeThatFits(CGSize(width: within - 24 * zoom, height: 600))
        let box = UIView()
        box.backgroundColor = UIColor(white: 0.08, alpha: 0.92)
        box.layer.cornerRadius = 12 * zoom
        box.layer.borderWidth = 1.5
        box.layer.borderColor = ink.cgColor
        box.frame = CGRect(x: 0, y: 0, width: fit.width + 24 * zoom, height: fit.height + 14 * zoom)
        label.frame = CGRect(x: 12 * zoom, y: 7 * zoom, width: fit.width, height: fit.height)
        box.addSubview(label)
        return box
    }

    private func mark(_ line: String, on view: View) throws -> Mark {
        let words = line.split(separator: " ").map(String.init)
        let verb = words[0], rest = Array(words.dropFirst())
        let numbers = rest.prefix { Double($0) != nil }.compactMap(Double.init).map { CGFloat($0) }
        let said = rest.dropFirst(numbers.count).joined(separator: " ")
        func need(_ n: Int, _ how: String) throws {
            if numbers.count < n { throw ActError(why: "\(verb) needs \(how)") }
        }
        // A thing said by id or by its words is found where it is now. A place read earlier may
        // have moved since, so this is the sure way to point at something.
        // Fewer numbers than a place needs means they are its words ("circle 7" is the key).
        let needed = ["circle": 2, "box": 4, "arrow": 4][verb]
        if verb == "highlight" || (needed.map { numbers.count < $0 } == true && !rest.isEmpty) {
            return try point(verb, at: rest, on: view)
        }
        // The radius of a circle and the size of a box are not places.
        let places = verb == "circle" || verb == "box" ? Array(numbers.prefix(2)) : numbers
        try Self.within(view, stride(from: 0, to: places.count - 1, by: 2).map { CGPoint(x: places[$0], y: places[$0 + 1]) })
        switch verb {
        case "circle":
            try need(2, "x y [radius]")
            let r = numbers.count > 2 ? numbers[2] : 30 * Self.zoom
            let around = CGRect(x: numbers[0] - r, y: numbers[1] - r, width: r * 2, height: r * 2)
            return Mark(path: Self.ring(around), note: said, about: around)
        case "box":
            try need(4, "x y width height")
            let box = CGRect(x: numbers[0], y: numbers[1], width: numbers[2], height: numbers[3])
            return Mark(path: UIBezierPath(roundedRect: box, cornerRadius: 10), note: said, about: box)
        case "arrow":
            try need(4, "from x y to x y")
            let a = CGPoint(x: numbers[0], y: numbers[1]), b = CGPoint(x: numbers[2], y: numbers[3])
            return Self.arrow(from: a, to: b, note: said)
        case "label":
            try need(2, "x y words")
            return Mark(path: nil, note: said, about: CGRect(x: numbers[0], y: numbers[1], width: 0, height: 0), exact: true)
        default:
            try need(4, "x y pairs")
            let path = UIBezierPath()
            path.move(to: CGPoint(x: numbers[0], y: numbers[1]))
            for i in stride(from: 2, to: numbers.count - 1, by: 2) { path.addLine(to: CGPoint(x: numbers[i], y: numbers[i + 1])) }
            return Mark(path: path, drawing: true)
        }
    }

    /// highlight, circle, box or arrow at a thing: `#12 [as note]` or `General [as note]`.
    private func point(_ verb: String, at words: [String], on view: View) throws -> Mark {
        var parts = words.joined(separator: " ").components(separatedBy: " as ")
        var name = parts.removeFirst().split(separator: " ").map(String.init)
        var note = parts.joined(separator: " as ")
        // After an id, whatever else is said is the note, with or without "as".
        if name.count > 1, name[0].hasPrefix("#") {
            note = (name.dropFirst() + (note.isEmpty ? [] : [note])).joined(separator: " ")
            name = [name[0]]
        }
        let t = try target(name, in: view)
        let frame = t.element?.frame ?? CGRect(x: t.point.x - 24, y: t.point.y - 24, width: 48, height: 48)
        let around = frame.insetBy(dx: -7, dy: -6).intersection(CGRect(origin: .zero, size: view.size).insetBy(dx: 3, dy: 3))
        switch verb {
        case "box": return Mark(path: UIBezierPath(roundedRect: around, cornerRadius: 10), note: note, about: around)
        case "arrow":
            // It comes in from whichever way the middle of the screen is, where there is room.
            let tail = CGPoint(x: around.midX + (around.midX < view.size.width / 2 ? 70 : -70),
                               y: around.midY + (around.midY < view.size.height / 2 ? 70 : -70))
            let head = CGPoint(x: min(max(tail.x, around.minX), around.maxX), y: min(max(tail.y, around.minY), around.maxY))
            return Self.arrow(from: tail, to: head, note: note)
        default:
            let ring = Self.ring(around)
            return Mark(path: ring, note: note, about: ring.bounds)
        }
    }

    /// The note goes by the tail; the head is on the thing itself.
    static func arrow(from a: CGPoint, to b: CGPoint, note: String) -> Mark {
        let path = UIBezierPath()
        path.move(to: a)
        path.addLine(to: b)
        let heading = atan2(b.y - a.y, b.x - a.x)
        for side in [CGFloat.pi * 0.82, -CGFloat.pi * 0.82] {
            path.move(to: b)
            path.addLine(to: CGPoint(x: b.x + cos(heading + side) * 14 * zoom, y: b.y + sin(heading + side) * 14 * zoom))
        }
        return Mark(path: path, note: note, about: CGRect(x: a.x - 6, y: a.y - 6, width: 12, height: 12))
    }

    /// A loop drawn by hand: it starts a little before it ends.
    static func ring(_ box: CGRect) -> UIBezierPath {
        let path = UIBezierPath()
        // A long, flat thing gets rounded corners; an ellipse would cut through it.
        if box.width > box.height * 2.5 { return UIBezierPath(roundedRect: box, cornerRadius: min(16, box.height / 2)) }
        let c = CGPoint(x: box.midX, y: box.midY)
        let steps = 48
        for i in 0...(steps + 4) {
            let t = CGFloat(i) / CGFloat(steps) * 2 * .pi - .pi * 0.6
            let lean = 1 + 0.035 * sin(t * 1.3)
            let p = CGPoint(x: c.x + box.width / 2 * lean * cos(t), y: c.y + box.height / 2 * lean * sin(t))
            if i == 0 { path.move(to: p) } else { path.addLine(to: p) }
        }
        return path
    }
}

/// The picture under the marks already has the status bar and home bar in it.
private final class Bare: UIViewController {
    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
}
