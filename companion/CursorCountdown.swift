import AppKit

/// The timer that rides beside the pointer before something that cannot be
/// taken back. It never takes a click, and it runs out on its own.
@MainActor final class CursorCountdown {
    private enum State { case idle, counting, released, held, running, done, failed }
    static let size = CGSize(width: 224, height: 52)
    private var state = State.idle
    private var panel: Glass?
    let frost = Frost(radius: 26)
    private var follow: Timer?
    private var total = 1, left = 0
    /// When the number on show began, when the timer appeared, when it goes away.
    private var stepped = 0.0, born = 0.0, until = 0.0
    private var verb = "Going", what = ""
    /// The same growth with screen size as the marks.
    private var scale: CGFloat = 1

    init() {
        frost.frame = CGRect(origin: .zero, size: Self.size)
        frost.face.paint = { [weak self] area in
            MainActor.assumeIsolated { self?.paint(area) }
        }
    }

    func tell(_ packet: [String: Any]) {
        let now = CACurrentMediaTime()
        switch packet["state"] as? String ?? "" {
        case "counting":
            if state != .counting { born = now; total = 1 }
            left = (packet["left"] as? NSNumber)?.intValue ?? 0
            total = max(total, (packet["total"] as? NSNumber)?.intValue ?? left)
            verb = packet["verb"] as? String ?? "Going"
            what = packet["what"] as? String ?? ""
            state = .counting
            stepped = now
            // Words arriving pause the clock, so it outlasts a long sentence.
            until = now + 25
            show()
        case "released": end(.released, after: 0.5)
        case "held": end(.held, after: 1.6)
        // What a command did, which nothing else on screen shows. A countdown
        // or its "Held" keeps the card.
        case "running" where state != .counting && state != .held:
            what = packet["what"] as? String ?? ""
            state = .running
            born = now
            until = now + 120
            show()
        case "ran" where state != .counting && state != .held:
            what = packet["what"] as? String ?? ""
            state = packet["ok"] as? Bool == false ? .failed : .done
            born = now
            until = now + 3.5
            show()
        case "running", "ran": break
        default: hide()
        }
    }

    func hide() {
        follow?.invalidate()
        follow = nil
        state = .idle
        panel?.orderOut(nil)
    }

    private func end(_ next: State, after seconds: Double) {
        guard state == .counting else { return }
        state = next
        born = CACurrentMediaTime()
        until = born + seconds
        frost.face.needsDisplay = true
    }

    private func show() {
        let panel = self.panel ?? make()
        self.panel = panel
        place()
        panel.orderFrontRegardless()
        frost.face.needsDisplay = true
        guard follow == nil else { return }
        let timer = Timer(timeInterval: 1.0 / 60, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.beat() }
        }
        RunLoop.main.add(timer, forMode: .common)
        follow = timer
    }

    private func make() -> Glass {
        let panel = Glass(clickThrough: true)
        // Above the marks Pilot draws, so nothing it drew can cover it.
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.popUpMenu.rawValue + 2)
        panel.setContentSize(Self.size)
        panel.contentView = frost
        return panel
    }

    private func beat() {
        if CACurrentMediaTime() > until { hide(); return }
        place()
        frost.face.needsDisplay = true
    }

    /// The second line: what is at stake, or how to stop it.
    private var line: String {
        let say = verb == "Sending" ? "say send or wait" : "say go or wait"
        return state == .held ? "Nothing was done" : what.isEmpty ? say : state == .counting ? "\(what)  ·  say wait" : what
    }

    /// Wide enough to read what is about to happen, within reason.
    var width: CGFloat {
        let words = (line as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 11)]).width
        return min(400, max(Self.size.width, words.rounded(.up) + 70))
    }

    /// Below and right of the pointer, flipped where the screen runs out.
    private func place() {
        let mouse = NSEvent.mouseLocation
        let screen = (NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main)?.visibleFrame ?? .zero
        let next = GuideMark.scale(for: screen)
        let base = CGSize(width: width, height: Self.size.height)
        let size = CGSize(width: (base.width * next).rounded(), height: (base.height * next).rounded())
        if let panel, next != scale || panel.frame.size != size {
            scale = next
            panel.setContentSize(size)
            frost.cornerRadius = 26 * next
            // Drawing stays in the base size, the view stretches it.
            frost.face.setFrameSize(size)
            frost.face.setBoundsSize(base)
        }
        var at = CGPoint(x: mouse.x + 16, y: mouse.y - size.height - 12)
        if at.x + size.width > screen.maxX { at.x = mouse.x - size.width - 12 }
        if at.y < screen.minY { at.y = mouse.y + 16 }
        panel?.setFrameOrigin(at)
    }

    func paint(_ area: CGRect) {
        let now = CACurrentMediaTime()
        NSColor.pilotInk.withAlphaComponent(0.55).setFill()
        NSBezierPath(roundedRect: area.insetBy(dx: 1, dy: 1), xRadius: 25, yRadius: 25).fill()
        // The ring empties smoothly, not in one second jumps.
        let gone = min(1, now - stepped)
        let share: Double
        switch state {
        case .counting: share = max(0, (Double(left) - gone) / Double(total))
        case .released: share = 0
        case .running: share = 0.3
        default: share = 1
        }
        let tint: NSColor
        switch state {
        case .held: tint = .pilotSecondary
        case .failed: tint = .pilotRose
        case .running, .done: tint = .pilotSky
        default: tint = total >= 10 ? .pilotRose : .pilotSky
        }
        let center = CGPoint(x: 27, y: area.midY)
        ring(center, share: 1, color: NSColor.white.withAlphaComponent(0.16))
        ring(center, share: share, color: tint, turn: state == .running ? (now - born) * 300 : 0)
        var cat = Pip()
        cat.began = born
        switch state {
        case .released, .done: cat.mode = .done
        case .held: cat.mode = .paused
        case .running: cat.mode = .following
        default: cat.mode = .puzzled
        }
        cat.motion = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        cat.draw(in: CGRect(x: center.x - 13, y: center.y - 13, width: 26, height: 26), time: now)
        let title: String
        switch state {
        case .held: title = "Held"
        case .released: title = "Going"
        case .running: title = "Running"
        case .done: title = "Done"
        case .failed: title = "Did not work"
        default: title = "\(verb) in \(left)"
        }
        write(title, y: 9, font: .monospacedDigitSystemFont(ofSize: 13.5, weight: .semibold), color: .pilotText)
        write(line, y: 28, font: .systemFont(ofSize: 11), color: .pilotSecondary)
    }

    /// Clockwise from the top, in a view that counts downward.
    private func ring(_ center: CGPoint, share: Double, color: NSColor, turn: Double = 0) {
        guard share > 0.001 else { return }
        let path = NSBezierPath()
        let start = -90 + turn.truncatingRemainder(dividingBy: 360)
        path.appendArc(withCenter: center, radius: 20, startAngle: start, endAngle: start + 360 * share, clockwise: false)
        path.lineWidth = 3
        path.lineCapStyle = .round
        color.setStroke()
        path.stroke()
    }

    private func write(_ text: String, y: CGFloat, font: NSFont, color: NSColor) {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingMiddle
        (text as NSString).draw(
            in: CGRect(x: 56, y: y, width: width - 68, height: 17),
            withAttributes: [.font: font, .foregroundColor: color, .paragraphStyle: style])
    }
}
