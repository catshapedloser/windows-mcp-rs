import SwiftUI

/// The neckerchief Pilot's cat wears for whose model is answering and what pays for it. Same
/// colours and shape as the Mac's companion/Payer.swift. The Mac sends the phone one line,
/// "Sonnet 5.5 · high · plan", so both facts are read back out of it.
struct Kerchief: Equatable {
    enum Company { case openAI, anthropic, google }
    let company: Company
    /// True when the owner's own API key pays, false when their plan does.
    let api: Bool
    let model: String
    let effort: String

    init?(_ line: String?) {
        let parts = (line ?? "").components(separatedBy: " · ")
        guard parts.count > 1, let paid = parts.last, paid == "plan" || paid == "API key" else { return nil }
        let name = parts[0].lowercased()
        if ["gpt", "chatgpt", "o1", "o3", "o4", "codex"].contains(where: name.hasPrefix) { company = .openAI }
        else if ["claude", "opus", "sonnet", "haiku", "fable"].contains(where: name.hasPrefix) { company = .anthropic }
        else if name.hasPrefix("gemini") { company = .google }
        else { return nil }
        api = paid == "API key"
        model = parts[0]
        effort = parts.count > 2 ? parts[1] : ""
    }

    var letter: String { switch company { case .openAI: "O"; case .anthropic: "C"; case .google: "G" } }
    var color: Color {
        switch company {
        case .anthropic: Color(.sRGB, red: 0.88, green: 0.45, blue: 0.27)
        case .google: Color(.sRGB, red: 0.27, green: 0.51, blue: 0.95)
        case .openAI: Color(.sRGB, red: 0.05, green: 0.62, blue: 0.49)
        }
    }
    var spoken: String {
        "\(model), paid by your \(api ? "API key" : "plan")"
    }
}

// The drawing is for the phone and Watch. The Mac draws its own in companion/Payer.swift.
#if !os(macOS)
private let gold = Color(.sRGB, red: 0.99, green: 0.77, blue: 0.22)
private let goldDeep = Color(.sRGB, red: 0.70, green: 0.47, blue: 0.04)
private let goldInk = Color(.sRGB, red: 0.32, green: 0.20, blue: 0)
private let ink = Color(.sRGB, red: 0.077, green: 0.068, blue: 0.148)

private func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }

private func sew(_ text: String, at center: CGPoint, size: CGFloat, color: Color, on canvas: GraphicsContext) {
    canvas.draw(Text(text).font(.system(size: size, weight: .heavy)).foregroundStyle(color), at: center)
}

/// The gold coin pinned on when the owner's API key is paying for the work.
private func pin(at c: CGPoint, radius r: CGFloat, on canvas: GraphicsContext) {
    let disc = Path(ellipseIn: CGRect(x: c.x - r, y: c.y - r, width: r * 2, height: r * 2))
    canvas.fill(disc, with: .color(gold))
    canvas.stroke(disc, with: .color(goldDeep), lineWidth: r * 0.24)
    sew("$", at: c, size: r * 1.55, color: goldInk, on: canvas)
    let g = pt(c.x + r * 0.8, c.y - r * 0.8), s = r * 0.66
    var spark = Path()
    spark.move(to: pt(g.x, g.y - s))
    for end in [pt(g.x + s, g.y), pt(g.x, g.y + s), pt(g.x - s, g.y), pt(g.x, g.y - s)] {
        spark.addCurve(to: end, control1: g, control2: g)
    }
    canvas.fill(spark, with: .color(.white))
}

/// The whole kerchief, in the cat's own 40 point box. Its point hangs below that box, so put it
/// over a cat of `size` with `.overlay(alignment: .top)`.
struct KerchiefView: View {
    let worn: Kerchief
    let size: CGFloat
    static let depth: CGFloat = 49.0 / 40

    var body: some View {
        Canvas { context, _ in
            var canvas = context
            canvas.scaleBy(x: size / 40, y: size / 40)
            let round = StrokeStyle(lineWidth: 1.1, lineJoin: .round)
            // The knot's two ends peek out by the cheeks.
            for side: CGFloat in [-1, 1] {
                var end = Path()
                end.move(to: pt(20 + side * 13.4, 30))
                end.addLine(to: pt(20 + side * 19.8, 28))
                end.addLine(to: pt(20 + side * 17.8, 34.2))
                end.closeSubpath()
                canvas.fill(end, with: .color(worn.color))
                canvas.stroke(end, with: .color(ink), style: round)
            }
            var cloth = Path()
            cloth.move(to: pt(5.6, 29.4))
            cloth.addCurve(to: pt(34.4, 29.4), control1: pt(12.5, 35.4), control2: pt(27.5, 35.4))
            cloth.addCurve(to: pt(21.8, 47.4), control1: pt(31, 37), control2: pt(25, 45))
            cloth.addCurve(to: pt(18.2, 47.4), control1: pt(21, 48.5), control2: pt(19, 48.5))
            cloth.addCurve(to: pt(5.6, 29.4), control1: pt(15, 45), control2: pt(9, 37))
            cloth.closeSubpath()
            canvas.fill(cloth, with: .color(worn.color))
            canvas.stroke(cloth, with: .color(ink), style: round)
            var stitch = Path()
            stitch.move(to: pt(9.6, 35.4))
            stitch.addCurve(to: pt(20, 45.4), control1: pt(13, 39.6), control2: pt(17, 43))
            stitch.addCurve(to: pt(30.4, 35.4), control1: pt(23, 43), control2: pt(27, 39.6))
            canvas.stroke(stitch, with: .color(worn.api ? gold : .white.opacity(0.85)),
                          style: StrokeStyle(lineWidth: 0.85, dash: [1.7, 1.5]))
            // The rolled edge around the neck, a shade darker than the cloth.
            var roll = Path()
            roll.move(to: pt(6.4, 30))
            roll.addCurve(to: pt(33.6, 30), control1: pt(12.8, 35.6), control2: pt(27.2, 35.6))
            let edge = StrokeStyle(lineWidth: 2.4, lineCap: .round)
            canvas.stroke(roll, with: .color(worn.color), style: edge)
            canvas.stroke(roll, with: .color(.black.opacity(0.28)), style: edge)
            sew(worn.letter, at: pt(20, 39.4), size: 10, color: .white, on: canvas)
            if worn.api { pin(at: pt(31.6, 35), radius: 5, on: canvas) }
        }
        .frame(width: size, height: size * Self.depth)
        .allowsHitTesting(false)
    }
}

/// The same kerchief, small, beside words that say who is paying.
struct KerchiefMark: View {
    let worn: Kerchief
    var size: CGFloat = 16

    var body: some View {
        Canvas { context, _ in
            var canvas = context
            canvas.scaleBy(x: size / 16, y: size / 16)
            var cloth = Path()
            cloth.move(to: pt(0.7, 2.8))
            cloth.addCurve(to: pt(15.3, 2.8), control1: pt(5, 0.6), control2: pt(11, 0.6))
            cloth.addCurve(to: pt(9.3, 14.3), control1: pt(14.8, 7.4), control2: pt(12, 11.8))
            cloth.addCurve(to: pt(6.7, 14.3), control1: pt(8.6, 15.5), control2: pt(7.4, 15.5))
            cloth.addCurve(to: pt(0.7, 2.8), control1: pt(4, 11.8), control2: pt(1.2, 7.4))
            cloth.closeSubpath()
            canvas.fill(cloth, with: .color(worn.color))
            canvas.stroke(cloth, with: .color(worn.api ? gold : .white.opacity(0.9)), lineWidth: 1)
            sew(worn.letter, at: pt(8, 6.7), size: 8.6, color: .white, on: canvas)
            if worn.api { pin(at: pt(12.8, 11.8), radius: 3.6, on: canvas) }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}
#endif
