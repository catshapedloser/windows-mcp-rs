// Offline checks for PilotHands Screen.frameKey colon-time guard (no Xcode/Simulator required).
// Verifies the exact normalization rule used by phone/Hands/Runner/Screen.swift.
import Foundation

private enum FrameKeyRef {
    static let hmsClockRegex = try! NSRegularExpression(pattern: #"\b\d{1,2}:\d{2}:\d{2}(?:\.\d+)?\b"#)
    static let hmClockRegex = try! NSRegularExpression(pattern: #"\b\d{1,2}:\d{2}(?:\.\d+)?\b"#)

    static func frameKey(kind: String, name: String) -> String {
        guard kind == "text" else { return "\(kind)|\(name)" }
        guard name.contains(":") else { return "\(kind)|\(name)" }
        let full = NSRange(name.startIndex..<name.endIndex, in: name)
        let pass1 = hmsClockRegex.stringByReplacingMatches(in: name, range: full, withTemplate: "##:##:##")
        let pass1Range = NSRange(pass1.startIndex..<pass1.endIndex, in: pass1)
        let normalized = hmClockRegex.stringByReplacingMatches(in: pass1, range: pass1Range, withTemplate: "##:##")
        return "\(kind)|\(normalized)"
    }
}

@main struct FrameKeyChecks {
    static var failures = 0
    static func check(_ ok: Bool, _ what: String) {
        if !ok {
            failures += 1
            print("FAILED: \(what)")
        }
    }

    static func main() {
        // 1. Ticking clocks in text labels normalize to identical keys
        check(
            FrameKeyRef.frameKey(kind: "text", name: "Time one 12:03:41.5")
                == FrameKeyRef.frameKey(kind: "text", name: "Time one 12:03:42.0"),
            "HH:mm:ss.S ticking clock masks identically"
        )
        check(
            FrameKeyRef.frameKey(kind: "text", name: "3:45 PM")
                == FrameKeyRef.frameKey(kind: "text", name: "3:46 PM"),
            "H:mm clock masks identically"
        )
        check(
            FrameKeyRef.frameKey(kind: "text", name: "Stopwatch 00:01.23")
                == FrameKeyRef.frameKey(kind: "text", name: "Stopwatch 00:02.99"),
            "mm:ss.SS stopwatch masks identically"
        )

        // 2. Different screens with clocks stay distinct
        check(
            FrameKeyRef.frameKey(kind: "text", name: "Time one 12:03:41.5")
                != FrameKeyRef.frameKey(kind: "text", name: "Time two 12:03:41.5"),
            "different screen labels with identical times stay distinct"
        )

        // 3. Prices, distances, page counters, dates stay distinct (colon required!)
        check(
            FrameKeyRef.frameKey(kind: "text", name: "$12.50")
                != FrameKeyRef.frameKey(kind: "text", name: "$14.50"),
            "prices stay distinct"
        )
        check(
            FrameKeyRef.frameKey(kind: "text", name: "3.45 mi")
                != FrameKeyRef.frameKey(kind: "text", name: "4.45 mi"),
            "decimal distances stay distinct"
        )
        check(
            FrameKeyRef.frameKey(kind: "text", name: "Page 1 of 3")
                != FrameKeyRef.frameKey(kind: "text", name: "Page 2 of 3"),
            "page counters stay distinct"
        )
        check(
            FrameKeyRef.frameKey(kind: "text", name: "Day 19")
                != FrameKeyRef.frameKey(kind: "text", name: "Day 20"),
            "calendar day labels stay distinct"
        )

        // 4. Interactive controls NEVER mask digits or times (e.g. alarm/keypad buttons)
        check(
            FrameKeyRef.frameKey(kind: "button", name: "7:30 AM")
                != FrameKeyRef.frameKey(kind: "button", name: "8:00 AM"),
            "interactive button times stay distinct"
        )
        check(
            FrameKeyRef.frameKey(kind: "button", name: "1")
                != FrameKeyRef.frameKey(kind: "button", name: "2"),
            "keypad digit buttons stay distinct"
        )

        // 5. Fast-path performance sanity check (10k labels)
        let start = Date()
        var acc = 0
        for i in 0..<10_000 {
            let label = (i % 20 == 0) ? "Elapsed 00:12:\(String(format: "%02d", i % 60))" : "Settings row \(i)"
            acc &+= FrameKeyRef.frameKey(kind: "text", name: label).utf8.count
        }
        let elapsedMs = Date().timeIntervalSince(start) * 1000.0
        check(acc > 0 && elapsedMs < 500.0, "10k frameKey calls fast: \(String(format: "%.1f", elapsedMs)) ms")

        if failures > 0 {
            print("FrameKeyChecks: \(failures) failure(s)")
            exit(1)
        }
        print("FrameKey checks passed (10k calls in \(String(format: "%.1f", elapsedMs)) ms)")
    }
}
