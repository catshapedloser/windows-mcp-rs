import UIKit

/// What Hands is doing, as it does it: where fingers land, what is being done, what is drawn.
/// The phone's card and the Mac's watch view both draw from this. Readable off the main thread.
final class Trace {
    static let shared = Trace()
    private let lock = NSLock()
    private var events: [[String: Any]] = []
    private var seq = 0
    private var size = CGSize.zero
    private static let keep = 200
    private var touched: CGRect?

    /// The part of the screen acted on since `forget`.
    var spot: CGRect? {
        lock.lock()
        defer { lock.unlock() }
        return touched
    }

    func forget() { mark(nil) }

    func mark(_ box: CGRect?) {
        lock.lock()
        defer { lock.unlock() }
        touched = box.map { touched?.union($0) ?? $0 }
    }

    /// `screen` is the size the event's points are on, when it has points.
    func add(_ kind: String, _ more: [String: Any] = [:], on screen: CGSize? = nil) {
        var event = more
        lock.lock()
        defer { lock.unlock() }
        if let screen { size = screen }
        seq += 1
        event["seq"] = seq
        event["kind"] = kind
        events.append(event)
        if events.count > Self.keep { events.removeFirst(events.count - Self.keep) }
    }

    /// Fingers going down, in screen points: each stroke is its points and when they are reached.
    func touch(_ strokes: [[[Double]]], on screen: CGSize) {
        for point in strokes.flatMap({ $0 }) where point.count > 1 { mark(CGRect(x: point[0], y: point[1], width: 1, height: 1)) }
        add("touch", ["strokes": strokes], on: screen)
    }

    /// Everything after `since`, and how big the screen those points are on is.
    func after(_ since: Int) -> [String: Any] {
        lock.lock()
        defer { lock.unlock() }
        // A watcher that knows a later number than any here is from before the runner restarted.
        let from = since > seq ? 0 : since
        return ["ok": true, "seq": seq, "w": Double(size.width), "h": Double(size.height),
                "events": events.filter { ($0["seq"] as? Int ?? 0) > from }]
    }
}
