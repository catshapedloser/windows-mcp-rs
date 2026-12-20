import AppKit

/// Whose model is answering and what pays for it. The core says which; this only
/// words it and draws the kerchief Pilot's cat wears for it.
struct Payer: Equatable {
    /// "OpenAI", "Anthropic" or "Google". Empty while no provider is connected.
    var company = ""
    /// True when the owner's own API key pays, false when their plan does.
    var api = false
    /// The model of the request in flight or the last one, as the provider names it.
    var model = ""
    /// What a provider last said is left of the plan, and whose plan that is.
    private var meter: Meter?
    private struct Meter: Equatable {
        var company: String
        var left: Int
        var resets: TimeInterval?
        var windowMins: Int
    }
    /// Percent left, only while that company's plan is the one paying.
    var left: Int? { api || meter?.company != company ? nil : meter?.left }
    /// "28% of the week left, resets Sat 3:00 PM".
    var remaining: String? {
        guard let left, let meter else { return nil }
        let span: String
        switch meter.windowMins {
        case ..<60: span = "the plan"
        case ..<1440: span = "the \(meter.windowMins / 60) hour window"
        case ...10080: span = "the week"
        default: span = "the month"
        }
        guard let resets = meter.resets else { return "\(left)% of \(span) left" }
        let when = DateFormatter()
        when.setLocalizedDateFormatFromTemplate("EEE j mm")
        return "\(left)% of \(span) left, resets \(when.string(from: Date(timeIntervalSince1970: resets)))"
    }

    var known: Bool { !company.isEmpty }
    var product: String {
        switch company {
        case "Anthropic": return "Claude"
        case "Google": return "Gemini"
        case "H Company": return "Holo4"
        default: return "ChatGPT"
        }
    }
    /// "Opus 5.5" or "GPT 6.3 Astra", or the product while no model is named.
    var name: String { model.isEmpty ? product : Self.spoken(model) }
    var source: String { company == "H Company" ? "on this Mac" : api ? "API key" : "plan" }
    /// The one letter sewn on the kerchief. Claude is "C": an "A" for Anthropic would read as "API".
    var letter: String { String((company == "Anthropic" ? product : company).prefix(1)) }
    var sentence: String {
        guard known else { return "Not connected to a model yet" }
        let full = model.isEmpty || name.hasPrefix(product) || name.hasPrefix("GPT") ? name : product + " " + name
        let paying = company == "H Company" ? "\(name) by H Company, on this Mac, free"
            : "\(full) by \(company), paid by your " + (api ? "API key" : product + " plan")
        return remaining.map { paying + ". " + $0 } ?? paying
    }

    static func spoken(_ id: String) -> String {
        if id.lowercased().contains("holo-pilot-4b") { return "Holo-Pilot-4B" }
        var words: [String] = []
        var numberLast = false
        for part in id.split(separator: "-") {
            // A trailing release date says nothing the owner needs.
            if part == "claude" || part == "latest" || (part.count >= 6 && part.allSatisfy(\.isNumber)) { continue }
            let number = part.allSatisfy { $0.isNumber || $0 == "." }
            if number && numberLast { words[words.count - 1] += "." + part }
            else if part == "gpt" { words.append("GPT") }
            else { words.append(part.prefix(1).uppercased() + part.dropFirst()) }
            numberLast = number
        }
        return words.joined(separator: " ")
    }

    /// Reads any packet from the core. True when something on the badge changed.
    mutating func read(_ packet: [String: Any]) -> Bool {
        let before = self
        let phase = packet["phase"] as? String ?? ""
        if let payer = packet["payer"] as? [String: Any], let company = payer["company"] as? String {
            if company != self.company { model = "" }
            self.company = company
            api = payer["api"] as? Bool ?? false
        }
        if phase == "model_used", let id = packet["model"] as? String { model = id }
        if phase == "meter", let company = packet["company"] as? String, let left = packet["left"] as? Int {
            meter = Meter(company: company, left: left, resets: packet["resets_at"] as? TimeInterval,
                          windowMins: packet["window_mins"] as? Int ?? 0)
        }
        if (phase == "codex" || phase == "provider_status") && packet["state"] as? String == "offline" { self = Payer() }
        return self != before
    }

    var color: NSColor {
        switch company {
        case "Anthropic": return NSColor(srgbRed: 0.88, green: 0.45, blue: 0.27, alpha: 1)
        case "Google": return NSColor(srgbRed: 0.27, green: 0.51, blue: 0.95, alpha: 1)
        case "H Company": return NSColor(srgbRed: 0.36, green: 0.41, blue: 0.47, alpha: 1)
        default: return NSColor(srgbRed: 0.05, green: 0.62, blue: 0.49, alpha: 1)
        }
    }
    static let gold = NSColor(srgbRed: 0.99, green: 0.77, blue: 0.22, alpha: 1)
    private static let goldDeep = NSColor(srgbRed: 0.70, green: 0.47, blue: 0.04, alpha: 1)
    private static let goldInk = NSColor(srgbRed: 0.32, green: 0.20, blue: 0, alpha: 1)

    private static func sew(_ text: String, at center: CGPoint, size: CGFloat, color: NSColor) {
        let attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: size, weight: .heavy), .foregroundColor: color]
        let measured = (text as NSString).size(withAttributes: attributes)
        (text as NSString).draw(at: CGPoint(x: center.x - measured.width / 2, y: center.y - measured.height / 2),
                                withAttributes: attributes)
    }

    /// The gold coin pinned on when the owner's API key is paying for the work.
    private static func pin(at c: CGPoint, radius r: CGFloat) {
        let disc = NSBezierPath(ovalIn: CGRect(x: c.x - r, y: c.y - r, width: r * 2, height: r * 2))
        gold.setFill(); disc.fill()
        goldDeep.setStroke(); disc.lineWidth = r * 0.24; disc.stroke()
        sew("$", at: c, size: r * 1.55, color: goldInk)
        // One still glint, so it reads as gold and not as a yellow dot.
        let g = CGPoint(x: c.x + r * 0.8, y: c.y - r * 0.8), s = r * 0.66
        let spark = NSBezierPath()
        spark.move(to: CGPoint(x: g.x, y: g.y - s))
        for end in [CGPoint(x: g.x + s, y: g.y), CGPoint(x: g.x, y: g.y + s), CGPoint(x: g.x - s, y: g.y), CGPoint(x: g.x, y: g.y - s)] {
            spark.curve(to: end, controlPoint1: g, controlPoint2: g)
        }
        NSColor.white.setFill(); spark.fill()
    }

    /// The cat's neckerchief, drawn in the cat's own 40 point space so it hops and
    /// tilts with her. The company picks the colour and the letter. White stitching
    /// means the plan pays; gold stitching and a coin mean the API key does.
    /// `sway` swings the point, for the flutter when the model changes.
    func drawKerchief(sway: CGFloat = 0) {
        guard known else { return }
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: x, y: y) }
        let ink = NSColor.pilotInk
        // The knot's two ends peek out by the cheeks.
        for side: CGFloat in [-1, 1] {
            let end = NSBezierPath()
            end.move(to: pt(20 + side * 13.4, 30))
            end.line(to: pt(20 + side * 19.8, 28))
            end.line(to: pt(20 + side * 17.8, 34.2))
            end.close()
            end.lineJoinStyle = .round
            color.setFill(); end.fill()
            ink.setStroke(); end.lineWidth = 1.1; end.stroke()
        }
        let cloth = NSBezierPath()
        cloth.move(to: pt(5.6, 29.4))
        cloth.curve(to: pt(34.4, 29.4), controlPoint1: pt(12.5, 35.4), controlPoint2: pt(27.5, 35.4))
        cloth.curve(to: pt(21.8 + sway, 47.4), controlPoint1: pt(31, 37), controlPoint2: pt(25 + sway / 2, 45))
        cloth.curve(to: pt(18.2 + sway, 47.4), controlPoint1: pt(21 + sway, 48.5), controlPoint2: pt(19 + sway, 48.5))
        cloth.curve(to: pt(5.6, 29.4), controlPoint1: pt(15 + sway / 2, 45), controlPoint2: pt(9, 37))
        cloth.close()
        color.setFill(); cloth.fill()
        ink.setStroke(); cloth.lineWidth = 1.1; cloth.stroke()
        let stitch = NSBezierPath()
        stitch.move(to: pt(9.6, 35.4))
        stitch.curve(to: pt(20 + sway * 0.9, 45.4), controlPoint1: pt(13, 39.6), controlPoint2: pt(17 + sway / 2, 43))
        stitch.curve(to: pt(30.4, 35.4), controlPoint1: pt(23 + sway / 2, 43), controlPoint2: pt(27, 39.6))
        stitch.setLineDash([1.7, 1.5], count: 2, phase: 0)
        stitch.lineWidth = 0.85
        (api ? Self.gold : NSColor.white.withAlphaComponent(0.85)).setStroke(); stitch.stroke()
        // The rolled edge around the neck, a shade darker than the cloth.
        let roll = NSBezierPath()
        roll.move(to: pt(6.4, 30))
        roll.curve(to: pt(33.6, 30), controlPoint1: pt(12.8, 35.6), controlPoint2: pt(27.2, 35.6))
        roll.lineCapStyle = .round
        (color.blended(withFraction: 0.28, of: .black) ?? color).setStroke(); roll.lineWidth = 2.4; roll.stroke()
        Self.sew(letter, at: pt(20 + sway * 0.35, 39.4), size: 10, color: .white)
        if api { Self.pin(at: pt(31.6, 35), radius: 5) }
    }

    /// The same kerchief, small, for the pill and the menus. Fills a square in flipped space.
    func drawMark(in rect: CGRect) {
        guard known else { return }
        let u = rect.width / 16
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: rect.minX + x * u, y: rect.minY + y * u) }
        let cloth = NSBezierPath()
        cloth.move(to: pt(0.7, 2.8))
        cloth.curve(to: pt(15.3, 2.8), controlPoint1: pt(5, 0.6), controlPoint2: pt(11, 0.6))
        cloth.curve(to: pt(9.3, 14.3), controlPoint1: pt(14.8, 7.4), controlPoint2: pt(12, 11.8))
        cloth.curve(to: pt(6.7, 14.3), controlPoint1: pt(8.6, 15.5), controlPoint2: pt(7.4, 15.5))
        cloth.curve(to: pt(0.7, 2.8), controlPoint1: pt(4, 11.8), controlPoint2: pt(1.2, 7.4))
        cloth.close()
        color.setFill(); cloth.fill()
        (api ? Self.gold : NSColor.white.withAlphaComponent(0.9)).setStroke(); cloth.lineWidth = u; cloth.stroke()
        Self.sew(letter, at: pt(8, 6.7), size: 8.6 * u, color: .white)
        if api { Self.pin(at: pt(12.8, 11.8), radius: 3.6 * u) }
    }

    /// For menu rows. Nil while nothing is connected.
    func icon() -> NSImage? {
        guard known else { return nil }
        let worn = self
        return NSImage(size: .init(width: 16, height: 16), flipped: true) { rect in worn.drawMark(in: rect); return true }
    }

    private static let nameFont = NSFont.systemFont(ofSize: 11, weight: .bold)
    private static let paidFont = NSFont.systemFont(ofSize: 9.5, weight: .semibold)
    private var paid: String { api ? "API" : left.map { "\($0)% left" } ?? "plan" }
    /// Warm once the plan is nearly used up.
    private var paidColor: NSColor {
        if api { return Self.gold }
        return (left ?? 100) <= 15 ? NSColor(srgbRed: 1, green: 0.56, blue: 0.36, alpha: 1) : .pilotSecondary
    }
    private func wide(_ text: String, _ font: NSFont) -> CGFloat { ceil((text as NSString).size(withAttributes: [.font: font]).width) }
    /// Mark, model, who pays.
    var chipWidth: CGFloat { known ? min(184, 22 + wide(name, Self.nameFont) + 5 + wide(paid, Self.paidFont) + 9) : 0 }

    /// The pill's chip: tinted glass in the company's colour, gold when the API key pays.
    func drawChip(in rect: CGRect) {
        guard known else { return }
        let tint = api ? Self.gold : color
        let shape = NSBezierPath(roundedRect: rect, xRadius: rect.height / 2, yRadius: rect.height / 2)
        tint.withAlphaComponent(0.24).setFill(); shape.fill()
        tint.withAlphaComponent(0.85).setStroke(); shape.lineWidth = 1; shape.stroke()
        drawMark(in: CGRect(x: rect.minX + 3, y: rect.midY - 8, width: 16, height: 16))
        let paidWidth = wide(paid, Self.paidFont)
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineBreakMode = .byTruncatingMiddle
        (name as NSString).draw(in: CGRect(x: rect.minX + 22, y: rect.minY + 3, width: max(0, rect.width - 22 - 5 - paidWidth - 8), height: 15),
            withAttributes: [.font: Self.nameFont, .foregroundColor: NSColor.white, .paragraphStyle: paragraph])
        (paid as NSString).draw(at: CGPoint(x: rect.maxX - 9 - paidWidth, y: rect.minY + 4.6),
            withAttributes: [.font: Self.paidFont, .foregroundColor: paidColor])
    }
}
