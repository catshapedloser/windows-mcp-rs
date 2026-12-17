import AVKit
import UIKit
import XCTest

/// The card is off, or up. `Acts` owns the one value of this.
enum CardState {
    case off
    case up(Card)
}

/// A small live copy of the screen that floats over whatever app is in front, with a ripple where
/// each touch lands and a line saying what is being done. iOS lets an app draw over another in
/// exactly one place, Picture in Picture, so that is where this lives. It takes the touches that
/// land on it, so it is moved out of the way before a finger would.
final class Card: NSObject, AVPictureInPictureControllerDelegate {
    private static let window = "PIP-SBInteractionPassThroughView"
    private static let springboard = "com.apple.springboard"
    private static let lock = NSLock()
    private static var holeNow: CGRect?

    /// The part of the screen the card covers, as fractions of it, so that pictures compared to see
    /// whether something happened leave the card's own ripples out.
    static var hole: CGRect? {
        get { lock.lock(); defer { lock.unlock() }; return holeNow }
        set { lock.lock(); defer { lock.unlock() }; holeNow = newValue }
    }

    private let host: UIWindow
    private let controller: AVPictureInPictureController
    private let mirror = UIImageView()
    private let ink = CALayer()
    private let caption = UILabel()
    private let content = AVPictureInPictureVideoCallViewController()
    private let screen: CGSize
    /// Where the card is, in screen points. Read again at the start of each batch, as the owner may move it.
    private(set) var frame = CGRect.zero
    private var takingDown = false
    /// The owner closed it on the phone, which is their way to stop what is running.
    var closed: () -> Void = {}

    /// Only a foreground app may start this, so the runner comes forward for a moment.
    init(screen: CGSize, then back: String) throws {
        self.screen = screen
        XCUIApplication(bundleIdentifier: Bundle.main.bundleIdentifier ?? "").activate()
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }).first else {
            throw ActError(why: "the runner has no window to start the card from")
        }
        try AVAudioSession.sharedInstance().setCategory(.playback, mode: .moviePlayback, options: .mixWithOthers)
        try AVAudioSession.sharedInstance().setActive(true)
        host = UIWindow(windowScene: scene)
        host.rootViewController = UIViewController()
        host.rootViewController!.view.backgroundColor = .black
        let source = UIView(frame: CGRect(x: 80, y: 80, width: 360, height: 360 * screen.height / screen.width))
        host.rootViewController!.view.addSubview(source)
        host.isHidden = false
        content.preferredContentSize = source.frame.size
        content.view.backgroundColor = .black
        mirror.contentMode = .scaleToFill
        caption.font = .systemFont(ofSize: 11, weight: .semibold)
        caption.textColor = .white
        caption.backgroundColor = UIColor(white: 0.08, alpha: 0.88)
        caption.textAlignment = .center
        content.view.addSubview(mirror)
        content.view.layer.addSublayer(ink)
        content.view.addSubview(caption)
        controller = AVPictureInPictureController(contentSource: .init(activeVideoCallSourceView: source, contentViewController: content))
        super.init()
        controller.delegate = self
        Self.pause(0.6)
        controller.startPictureInPicture()
        Self.wait(3) { self.controller.isPictureInPictureActive }
        XCUIApplication(bundleIdentifier: back).activate()
        host.isHidden = true
        Self.pause(0.8)
        guard controller.isPictureInPictureActive, locate() != nil else {
            throw ActError(why: "iOS did not put the card up")
        }
    }

    /// Only the foreground app can take it down.
    func stop(then back: String) {
        takingDown = true
        host.isHidden = false
        XCUIApplication(bundleIdentifier: Bundle.main.bundleIdentifier ?? "").activate()
        controller.stopPictureInPicture()
        Self.wait(3) { !self.controller.isPictureInPictureActive }
        host.isHidden = true
        Self.hole = nil
        XCUIApplication(bundleIdentifier: back).activate()
    }

    func pictureInPictureControllerDidStopPictureInPicture(_ controller: AVPictureInPictureController) {
        Self.hole = nil
        frame = .zero
        if !takingDown { closed() }
    }

    /// Where it is now, or nil when the owner has closed it.
    @discardableResult
    func locate() -> CGRect? {
        let shown = XCUIApplication(bundleIdentifier: Self.springboard).windows[Self.window]
        guard shown.exists else {
            frame = .zero
            Self.hole = nil
            return nil
        }
        frame = shown.frame
        Self.hole = CGRect(x: frame.minX / screen.width, y: frame.minY / screen.height,
                           width: frame.width / screen.width, height: frame.height / screen.height)
            .intersection(CGRect(x: 0, y: 0, width: 1, height: 1))
        return frame
    }

    /// The part of the card that is actually on the screen; tucked away, only its tab is.
    private var shown: CGRect { frame.intersection(CGRect(origin: .zero, size: screen)) }

    private var tucked: Bool { !frame.isEmpty && shown.width < frame.width / 2 }

    func covers(_ points: [CGPoint]) -> Bool {
        !frame.isEmpty && points.contains { shown.insetBy(dx: -10, dy: -10).contains($0) }
    }

    /// Where to fling it from where it is so that none of `points` are under it: a path for one finger.
    func out(of points: [CGPoint]) -> [CGPoint]? {
        let size = frame.size, edge: CGFloat = 16
        let spots = [CGPoint(x: edge, y: edge + 60), CGPoint(x: screen.width - size.width - edge, y: edge + 60),
                     CGPoint(x: edge, y: screen.height - size.height - edge),
                     CGPoint(x: screen.width - size.width - edge, y: screen.height - size.height - edge)]
        let free = spots.first { spot in
            let box = CGRect(origin: spot, size: size).insetBy(dx: -24, dy: -24)
            return !points.contains(where: box.contains)
        }
        guard let free else { return nil }
        return Self.line(from: CGPoint(x: shown.midX, y: shown.midY), to: CGPoint(x: free.x + size.width / 2, y: free.y + size.height / 2))
    }

    /// The fling that tucks it off the nearer side, leaving only a tab, and the tap that brings it back.
    var tuck: [CGPoint]? {
        guard !frame.isEmpty, !tucked else { return nil }
        return Self.line(from: CGPoint(x: shown.midX, y: shown.midY),
                         to: CGPoint(x: frame.midX < screen.width / 2 ? 1 : screen.width - 1, y: shown.midY))
    }

    var tab: CGPoint? { tucked ? CGPoint(x: shown.midX, y: shown.midY) : nil }

    private static func line(from a: CGPoint, to b: CGPoint) -> [CGPoint] {
        (0...6).map { CGPoint(x: a.x + (b.x - a.x) * CGFloat($0) / 6, y: a.y + (b.y - a.y) * CGFloat($0) / 6) }
    }

    /// The screen as it is now. The card's own place in it is left dark, or it would hold a copy of itself.
    func show(_ picture: UIImage) {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let size = CGSize(width: 480, height: (480 * screen.height / screen.width).rounded())
        mirror.image = UIGraphicsImageRenderer(size: size, format: format).image { context in
            picture.draw(in: CGRect(origin: .zero, size: size))
            guard let hole = Self.hole else { return }
            UIColor(white: 0.12, alpha: 1).setFill()
            context.fill(CGRect(x: hole.minX * size.width, y: hole.minY * size.height,
                                width: hole.width * size.width, height: hole.height * size.height).insetBy(dx: -1, dy: -1))
        }
        layout()
    }

    func say(_ words: String) {
        caption.text = words
        layout()
    }

    private func layout() {
        let box = content.view.bounds
        mirror.frame = box
        ink.frame = box
        caption.frame = CGRect(x: 0, y: box.height - 20, width: box.width, height: 20)
        caption.isHidden = caption.text?.isEmpty != false
        CATransaction.flush()
    }

    /// A ripple where each finger lands, and the way it goes if it moves.
    func touched(_ strokes: [[[Double]]]) {
        layout()
        let box = content.view.bounds
        guard box.width > 0 else { return }
        let scale = box.width / screen.width
        for stroke in strokes {
            let points = stroke.map { CGPoint(x: $0[0] * scale, y: $0[1] * scale) }
            guard let first = points.first else { continue }
            ripple(at: first)
            guard let last = points.last, hypot(last.x - first.x, last.y - first.y) > 4 else { continue }
            let path = UIBezierPath()
            path.move(to: first)
            points.dropFirst().forEach(path.addLine)
            let trail = CAShapeLayer()
            trail.path = path.cgPath
            trail.fillColor = nil
            trail.strokeColor = Acts.ink.cgColor
            trail.lineWidth = 3
            trail.lineCap = .round
            trail.lineJoin = .round
            let draw = CABasicAnimation(keyPath: "strokeEnd")
            (draw.fromValue, draw.toValue, draw.duration) = (0, 1, 0.35)
            trail.add(draw, forKey: "draw")
            fade(trail, after: 1.2)
        }
        CATransaction.flush()
    }

    private func ripple(at point: CGPoint) {
        let dot = CAShapeLayer()
        dot.path = UIBezierPath(ovalIn: CGRect(x: -7, y: -7, width: 14, height: 14)).cgPath
        dot.position = point
        dot.fillColor = Acts.ink.withAlphaComponent(0.55).cgColor
        dot.strokeColor = UIColor.white.cgColor
        dot.lineWidth = 1.5
        let grow = CABasicAnimation(keyPath: "transform.scale")
        (grow.fromValue, grow.toValue, grow.duration) = (2.6, 1, 0.3)
        grow.timingFunction = CAMediaTimingFunction(name: .easeOut)
        dot.add(grow, forKey: "grow")
        fade(dot, after: 1.4)
    }

    private func fade(_ layer: CALayer, after: Double) {
        let out = CABasicAnimation(keyPath: "opacity")
        (out.fromValue, out.toValue, out.duration) = (1, 0, 0.4)
        out.beginTime = CACurrentMediaTime() + after
        out.fillMode = .forwards
        out.isRemovedOnCompletion = false
        layer.add(out, forKey: "out")
        ink.addSublayer(layer)
        DispatchQueue.main.asyncAfter(deadline: .now() + after + 0.45) { layer.removeFromSuperlayer() }
    }

    private static func pause(_ seconds: Double) {
        RunLoop.current.run(until: Date(timeIntervalSinceNow: seconds))
    }

    private static func wait(_ seconds: Double, until done: () -> Bool) {
        let limit = Date(timeIntervalSinceNow: seconds)
        while !done(), Date() < limit { pause(0.05) }
    }
}
