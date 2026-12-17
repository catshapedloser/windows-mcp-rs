import UIKit

/// The small picture of where a run of lines acted, so the model need not take a whole screenshot
/// to check its work. 360 points square at least (about 170 tokens), 640 on the long side at most
/// (about 550), which are the Mac's sizes.
extension Acts {
    /// Drawings bring one back unless told not to.
    static func drawn(_ lines: [String]) -> Bool {
        lines.contains { $0.hasPrefix("stroke ") || $0.hasPrefix("scribble ") || ($0.hasPrefix("annotate ") && $0.contains("\"draw\"")) }
    }

    /// JPEG as base64, or nil when nothing was touched or drawn.
    func seen() -> String? {
        guard let spot = Trace.shared.spot else { return nil }
        let image = withoutCard { screen.litScreen().screenshot().image }
        let all = CGRect(origin: .zero, size: image.size)
        let box = spot.insetBy(dx: -max(24, (360 - spot.width) / 2), dy: -max(24, (360 - spot.height) / 2))
        // Slid back inside the screen before being cut, so an edge does not shrink it.
        let kept = CGRect(x: min(max(box.minX, 0), max(all.width - box.width, 0)), y: min(max(box.minY, 0), max(all.height - box.height, 0)),
                          width: box.width, height: box.height).intersection(all).integral
        guard kept.width > 1, kept.height > 1 else { return nil }
        let scale = min(1, 640 / max(kept.width, kept.height))
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let size = CGSize(width: (kept.width * scale).rounded(), height: (kept.height * scale).rounded())
        return UIGraphicsImageRenderer(size: size, format: format).jpegData(withCompressionQuality: 0.6) { _ in
            image.draw(in: CGRect(x: -kept.minX * scale, y: -kept.minY * scale, width: all.width * scale, height: all.height * scale))
        }.base64EncodedString()
    }
}
