import UIKit

/// The desktop's annotate shapes, read as they are there: `annotate [{"kind":"circle","x":..}]`,
/// in screen points. rect x y w h | circle x y radius | arrow x y x2 y2 | text, callout x y label |
/// draw strokes[{d, color, width, fill}]. Any shape may carry color, label and tag.
extension Acts {
    func annotations(_ json: String, on view: View) throws -> [Mark] {
        guard let shapes = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [[String: Any]], !shapes.isEmpty else {
            throw ActError(why: "annotate takes a JSON list of shapes")
        }
        var marks: [Mark] = []
        for shape in shapes {
            let kind = shape["kind"] as? String ?? shape["shape"] as? String ?? "callout"
            func number(_ key: String) throws -> CGFloat {
                guard let n = shape[key] as? NSNumber else { throw ActError(why: "\(kind) needs \(key)") }
                return CGFloat(n.doubleValue)
            }
            func here() throws -> CGPoint {
                let p = CGPoint(x: try number("x"), y: try number("y"))
                try Self.within(view, [p])
                return p
            }
            let label = shape["label"] as? String ?? ""
            let color = Self.color(shape["color"]) ?? Acts.ink
            var made: [Mark]
            switch kind {
            case "circle":
                let c = try here(), r = shape["radius"] == nil ? 28 : try number("radius")
                let around = CGRect(x: c.x - r, y: c.y - r, width: r * 2, height: r * 2)
                made = [Mark(path: Self.ring(around), note: label, about: around)]
            case "rect", "box", "highlight":
                let box = CGRect(origin: try here(), size: CGSize(width: try number("w"), height: try number("h")))
                made = [Mark(path: UIBezierPath(roundedRect: box, cornerRadius: 10), note: label, about: box)]
            case "arrow":
                let end = CGPoint(x: try number("x2"), y: try number("y2"))
                try Self.within(view, [end])
                made = [Self.arrow(from: try here(), to: end, note: label)]
            case "text", "callout", "label":
                guard !label.isEmpty else { throw ActError(why: "\(kind) needs a label") }
                made = [Mark(path: nil, note: label, about: CGRect(origin: try here(), size: .zero), exact: true)]
            case "draw":
                guard let strokes = shape["strokes"] as? [[String: Any]], !strokes.isEmpty, strokes.count <= 200 else {
                    throw ActError(why: "draw needs 1 to 200 strokes")
                }
                made = try strokes.map { stroke in
                    guard let data = stroke["d"] as? String, let path = Self.path(data) else {
                        throw ActError(why: "a stroke's d must be SVG path data using absolute M, L, C and Z")
                    }
                    var mark = Mark(path: path, about: path.bounds)
                    mark.color = Self.color(stroke["color"]) ?? color
                    mark.fill = Self.color(stroke["fill"])
                    mark.width = min(40, max(1, CGFloat((stroke["width"] as? NSNumber)?.doubleValue ?? Double(4 * Self.zoom))))
                    return mark
                }
                try Self.within(view, made.compactMap(\.path).flatMap {
                    [$0.bounds.origin, CGPoint(x: $0.bounds.maxX, y: $0.bounds.maxY)]
                })
            default: throw ActError(why: "annotate knows draw, circle, rect, arrow, text and callout, not \(kind)")
            }
            let tag = shape["tag"] as? String ?? ""
            marks += made.map { mark in
                var mark = mark
                if kind != "draw" { mark.color = color }
                mark.tag = tag
                mark.ttl = (shape["ttl_ms"] as? NSNumber).map { max(0, $0.doubleValue) / 1000 }
                mark.drawing = kind == "draw"
                return mark
            }
        }
        return marks
    }

    private static func color(_ code: Any?) -> UIColor? {
        guard let code = code as? String, code.count == 7, code.hasPrefix("#"), let rgb = UInt64(code.dropFirst(), radix: 16) else { return nil }
        return UIColor(red: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255, blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    /// Absolute M, L, C and Z, the subset the desktop draws.
    static func path(_ data: String) -> UIBezierPath? {
        let path = UIBezierPath()
        let tokens = data.replacingOccurrences(of: "([MLCZ])", with: " $1 ", options: .regularExpression)
            .split { $0 == " " || $0 == "," || $0 == "\n" }.map(String.init)
        var command = "", numbers: [CGFloat] = []
        for token in tokens {
            if ["M", "L", "C", "Z"].contains(token) {
                guard numbers.isEmpty else { return nil }
                command = token
                if token == "Z" { path.close() }
                continue
            }
            guard let value = Double(token) else { return nil }
            numbers.append(CGFloat(value))
            let p = stride(from: 0, to: numbers.count - 1, by: 2).map { CGPoint(x: numbers[$0], y: numbers[$0 + 1]) }
            switch (command, numbers.count) {
            case ("M", 2):
                path.move(to: p[0])
                // More pairs after a move are lines, as in SVG.
                command = "L"
            case ("L", 2): path.addLine(to: p[0])
            case ("C", 6): path.addCurve(to: p[2], controlPoint1: p[0], controlPoint2: p[1])
            default: continue
            }
            numbers = []
        }
        return numbers.isEmpty && !path.isEmpty ? path : nil
    }
}
