/// What showed and was gone again, judged on the small grey pictures the reel keeps.
/// A place counts when it is the same at the start and the end but not in between.
enum Passing {
    /// Share of the picture that must have come and gone. A pressed key is smaller, a banner bigger.
    static let least = 0.04
    /// With more than this changed for good the screen moved on, and what passed was on the way there.
    static let newScreen = 0.08
    /// How wide the small grey pictures are.
    static let across = 64

    /// For each frame, the share of the picture it shows that neither end does.
    static func shares(_ frames: [[UInt8]]) -> [Double] {
        guard let first = frames.first, let last = frames.last, frames.count > 2, first.count == last.count, !first.isEmpty
        else { return frames.map { _ in 0 } }
        let kept = first.indices.map { abs(Int(first[$0]) - Int(last[$0])) <= 10 }
        let changed = kept.lazy.filter { !$0 }.count
        guard Double(changed) <= newScreen * Double(first.count) else { return frames.map { _ in 0 } }
        return frames.map { frame in
            guard frame.count == first.count else { return 0 }
            let moved = frame.indices.map { kept[$0] ? abs(Int(frame[$0]) - Int(first[$0])) : 0 }
            let share = Double(moved.lazy.filter { $0 > 25 }.count) / Double(first.count)
            // A toast is far under that share, and counts for its shape instead. A white one on a
            // pale page is only a few greys off it; the screen has no noise to mistake for that.
            return share < least && strip(moved.map { $0 > 8 }) ? least : share
        }
    }

    /// A solid patch much longer than it is tall, as a banner or a toast is. A tap ripple, a
    /// pressed key, the pill's cat and a text caret are not.
    static func strip(_ odd: [Bool]) -> Bool {
        var left = odd
        for start in left.indices where left[start] {
            var stack = [start], size = 0
            var (x0, x1, y0, y1) = (across, 0, Int.max, 0)
            left[start] = false
            while let i = stack.popLast() {
                let x = i % across, y = i / across
                size += 1
                (x0, x1, y0, y1) = (min(x0, x), max(x1, x), min(y0, y), max(y1, y))
                for n in [x > 0 ? i - 1 : -1, x < across - 1 ? i + 1 : -1, i - across, i + across]
                where left.indices.contains(n) && left[n] {
                    left[n] = false
                    stack.append(n)
                }
            }
            let wide = x1 - x0 + 1, tall = y1 - y0 + 1
            // Half filled or more: letters leave holes in a light toast.
            if wide >= 10, tall >= 2, wide >= tall * 5 / 2, size * 2 >= wide * tall { return true }
        }
        return false
    }

    /// Which `cells` frames to show: the ends, what passed by, then an even spread.
    static func pick(_ shares: [Double], cells: Int) -> [Int] {
        let n = shares.count
        guard n > cells else { return Array(0..<n) }
        var picked: Set<Int> = [0, n - 1]
        for i in shares.indices.sorted(by: { shares[$0] > shares[$1] }).prefix(3) where shares[i] >= least { picked.insert(i) }
        var step = 0
        while picked.count < cells, step < cells { picked.insert(step * (n - 1) / (cells - 1)); step += 1 }
        for i in 0..<n where picked.count < cells { picked.insert(i) }
        return picked.sorted()
    }
}

extension Passing {
    /// Nothing but specks: the pill's own cat and a text caret move all the time.
    static func quiet(_ frames: [[UInt8]]) -> Bool {
        guard let first = frames.first else { return true }
        return frames.dropFirst().allSatisfy { frame in
            frame.count == first.count && frame.indices.lazy.filter { abs(Int(frame[$0]) - Int(first[$0])) > 25 }.count < 12
        }
    }
}
