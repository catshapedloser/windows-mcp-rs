import AppKit

/// The timer that rides beside the pointer before something that cannot be
/// taken back. It never takes a click, and it runs out on its own.
@MainActor final class CursorCountdown {
    private enum State { case idle, counting, released, held }
    static let size = CGSize(width: 224, height: 52)
    private var state = State.idle
    private var panel: Glass?
    let frost = Frost(radius: 26)
    private var follow: Timer?
    private var total = 1, left = 0
    /// When the number on show began, when the timer appeared, when it goes away.
    private var stepped = 0.0, born = 0.0, until = 0.0
    private var verb = "Going", what = ""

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

    /// Below and right of the pointer, flipped where the screen runs out.
    private func place() {
        let mouse = NSEvent.mouseLocation
        let screen = (NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main)?.visibleFrame ?? .zero
        var at = CGPoint(x: mouse.x + 16, y: mouse.y - Self.size.height - 12)
        if at.x + Self.size.width > screen.maxX { at.x = mouse.x - Self.size.width - 12 }
        if at.y < screen.minY { at.y = mouse.y + 16 }
        panel?.setFrameOrigin(at)
    }

    func paint(_ area: CGRect) {
        let now = CACurrentMediaTime()
        NSColor.pilotInk.withAlphaComponent(0.55).setFill()
        NSBezierPath(roundedRect: area.insetBy(dx: 1, dy: 1), xRadius: 25, yRadius: 25).fill()
        // The ring empties smoothly, not in one second jumps.
        let gone = min(1, now - stepped)
        let share = state == .counting ? max(0, (Double(left) - gone) / Double(total)) : state == .released ? 0 : 1
        let tint: NSColor = state == .held ? .pilotSecondary : total >= 10 ? .pilotRose : .pilotSky
        let center = CGPoint(x: 27, y: area.midY)
        ring(center, share: 1, color: NSColor.white.withAlphaComponent(0.16))
        ring(center, share: share, color: tint)
        var cat = Pip()
        cat.began = born
        cat.mode = state == .released ? .done : state == .held ? .paused : .puzzled
        cat.motion = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        cat.draw(in: CGRect(x: center.x - 13, y: center.y - 13, width: 26, height: 26), time: now)
        let title = state == .held ? "Held" : state == .released ? "Going" : "\(verb) in \(left)"
        let say = verb == "Sending" ? "say send or wait" : "say go or wait"
        let line = state == .held ? "Nothing was done" : what.isEmpty ? say : state == .counting ? "\(what)  ·  say wait" : what
        write(title, y: 9, font: .monospacedDigitSystemFont(ofSize: 13.5, weight: .semibold), color: .pilotText)
        write(line, y: 28, font: .systemFont(ofSize: 11), color: .pilotSecondary)
    }

    /// Clockwise from the top, in a view that counts downward.
    private func ring(_ center: CGPoint, share: Double, color: NSColor) {
        guard share > 0.001 else { return }
        let path = NSBezierPath()
        path.appendArc(withCenter: center, radius: 20, startAngle: -90, endAngle: -90 + 360 * share, clockwise: false)
        path.lineWidth = 3
        path.lineCapStyle = .round
        color.setStroke()
        path.stroke()
    }

    private func write(_ text: String, y: CGFloat, font: NSFont, color: NSColor) {
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = .byTruncatingMiddle
        (text as NSString).draw(
            in: CGRect(x: 56, y: y, width: Self.size.width - 68, height: 17),
            withAttributes: [.font: font, .foregroundColor: color, .paragraphStyle: style])
    }
}
