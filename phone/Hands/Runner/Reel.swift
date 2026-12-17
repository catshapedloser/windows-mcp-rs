import UIKit

/// The screen as it goes by. Frames are taken off the main thread while something is happening,
/// so what showed between the picture before and the picture after is not lost.
final class Reel {
    private struct Frame {
        let at: TimeInterval
        let picture: UIImage
        let mark: [UInt8]
    }

    private let lock = NSLock()
    private var frames: [Frame] = []
    private var started = Date(), until = Date.distantPast
    private var display: Int64 = 0
    private var filming = false
    private var gap = 0.05
    private var idling = false
    private var changed = Date.distantPast
    private static let width: CGFloat = 220, keep = 60

    private func locked<T>(_ work: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return work()
    }

    /// Which screen the live feed shows when nothing is being filmed.
    func watch(_ display: Int64) { locked { self.display = display } }

    /// Starts a new reel. It films until `wrap`.
    func roll(on display: Int64) {
        let start: Bool = locked {
            self.display = display
            (frames, started, until) = ([], Date(), .distantFuture)
            defer { filming = true }
            return !filming
        }
        if start { Thread.detachNewThread { [self] in film() } }
    }

    /// Films a little longer, for what the last action sets off, then stops.
    func wrap(after seconds: Double = 0.4) { locked { until = Date(timeIntervalSinceNow: seconds) } }

    var count: Int { locked { frames.count } }
    var quiet: Bool { Passing.quiet(locked { frames }.map(\.mark)) }

    /// When something showed that was gone again by the end, in seconds from the start.
    var passed: Double? {
        let all = locked { frames }
        let shares = Passing.shares(all.map(\.mark))
        return shares.indices.first { shares[$0] >= Passing.least }.map { all[$0].at }
    }

    /// Films for `seconds` with nobody acting. Blocks its caller, so never the main thread.
    func watch(for seconds: Double, on display: Int64) {
        roll(on: display)
        locked { idling = true }
        defer { locked { idling = false } }
        Thread.sleep(forTimeInterval: seconds)
        wrap(after: 0)
        Thread.sleep(forTimeInterval: 0.1)
    }

    private var shown: Int64 { locked { display } }
    func watch(for seconds: Double) { watch(for: seconds, on: shown) }

    /// Frames are taken less often while a fine gesture plays: taking them costs it points.
    func easing<T>(_ work: () throws -> T) rethrows -> T {
        locked { gap = 0.6 }
        defer { locked { gap = 0.05 } }
        return try work()
    }

    private func film() {
        while true {
            let take: (Int64, Date)? = locked {
                guard Date() < until else { filming = false; return nil }
                return (display, started)
            }
            guard let (on, reel) = take else { return }
            autoreleasepool {
                if let image = HandsPrivate.frame(ofDisplay: on) { add(image, to: reel) }
            }
            // A watch with nothing moving looks four times a second, which still catches a banner or
            // a toast; photographing a still screen at full pace is most of what watching cost.
            Thread.sleep(forTimeInterval: locked { idling && Date().timeIntervalSince(changed) > 1 ? 0.25 : gap })
        }
    }

    private func add(_ image: UIImage, to reel: Date) {
        let at = -reel.timeIntervalSinceNow
        let size = CGSize(width: Self.width, height: (Self.width * image.size.height / max(1, image.size.width)).rounded())
        let small = UIGraphicsImageRenderer(size: size, format: Self.flat).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
        // The card's ripples are not something that happened in the app.
        let mark = Self.mark(Card.hole.map { hole in
            UIGraphicsImageRenderer(size: size, format: Self.flat).image { context in
                small.draw(at: .zero)
                context.fill(CGRect(x: hole.minX * size.width, y: hole.minY * size.height,
                                    width: hole.width * size.width, height: hole.height * size.height))
            }
        } ?? small)
        locked {
            // A new reel may have started while this frame was being taken.
            guard reel == started else { return }
            if let last = frames.last, !Self.differs(last.mark, mark) { return }
            changed = Date()
            frames.append(Frame(at: at, picture: small, mark: mark))
            // The first stays: it is how things were.
            if frames.count > Self.keep { frames.remove(at: 1) }
        }
    }

    private static var flat: UIGraphicsImageRendererFormat {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return format
    }

    /// A small grey picture without the status bar, so the clock alone is not a change.
    private static func mark(_ image: UIImage) -> [UInt8] {
        let width = 64
        let height = max(1, Int(Double(width) * image.size.height / max(1, image.size.width)))
        var grey = [UInt8](repeating: 0, count: width * height)
        grey.withUnsafeMutableBytes { buffer in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
                                          bitmapInfo: CGImageAlphaInfo.none.rawValue),
                  let picture = image.cgImage else { return }
            context.draw(picture, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        // The buffer's first row is the top of the picture.
        return Array(grey.dropFirst(width * (height * 7 / 100)))
    }

    private static func differs(_ a: [UInt8], _ b: [UInt8]) -> Bool {
        guard a.count == b.count else { return true }
        var changed = 0
        for i in a.indices where abs(Int(a[i]) - Int(b[i])) > 10 { changed += 1 }
        return changed > 2
    }

    /// The frames as one picture, in order, each marked with when it was: cheap to look at.
    func sheet(cells: Int = 9) -> Data? {
        let all = locked { frames }
        guard let first = all.first else { return nil }
        let picked = Passing.pick(Passing.shares(all.map(\.mark)), cells: cells).map { all[$0] }
        let cell = first.picture.size
        let columns = min(3, picked.count), rows = (picked.count + columns - 1) / columns
        let gap: CGFloat = 4
        let size = CGSize(width: CGFloat(columns) * (cell.width + gap) - gap, height: CGFloat(rows) * (cell.height + gap) - gap)
        return UIGraphicsImageRenderer(size: size, format: Self.flat).jpegData(withCompressionQuality: 0.6) { context in
            UIColor.darkGray.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            for (i, frame) in picked.enumerated() {
                let box = CGRect(x: CGFloat(i % columns) * (cell.width + gap), y: CGFloat(i / columns) * (cell.height + gap),
                                 width: cell.width, height: cell.height)
                frame.picture.draw(in: box)
                String(format: " %.2fs ", frame.at).draw(at: CGPoint(x: box.minX + 4, y: box.minY + 4), withAttributes: [
                    .font: UIFont.monospacedDigitSystemFont(ofSize: 13, weight: .semibold),
                    .foregroundColor: UIColor.white, .backgroundColor: UIColor.black.withAlphaComponent(0.75),
                ])
            }
        }
    }

    /// Feeds motion JPEG parts to `send` until it refuses or `stop` says so.
    func live(until stop: () -> Bool, send: (Data) -> Bool) {
        while !stop() {
            let going: Bool = autoreleasepool {
                guard let image = HandsPrivate.frame(ofDisplay: locked { display }),
                      let jpeg = image.jpegData(compressionQuality: 0.4) else { return true }
                var part = Data("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: \(jpeg.count)\r\n\r\n".utf8)
                part.append(jpeg)
                part.append(Data("\r\n".utf8))
                return send(part)
            }
            guard going else { return }
            Thread.sleep(forTimeInterval: 0.08)
        }
    }
}
