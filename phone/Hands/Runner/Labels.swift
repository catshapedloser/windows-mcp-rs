import UIKit
import Vision

/// An unfolded phone's Home Screen reports some icons' places relative to their own page, not the
/// screen. Their names are printed under them, so the picture says where they really are.
enum Labels {
    struct Icon: Hashable {
        let name: String
        /// Where iOS says it is.
        let reported: CGRect
        /// Probably right as reported, so nothing is guessed from a neighbor for it.
        var stays = false
    }

    /// What was found before: reading the picture is slow.
    private static var seen: [Icon: CGPoint] = [:]
    /// The layout they were read on. Two pages report the same numbers for different places.
    private static var on = ""

    /// The middle of each icon on the screen. One whose name is not read (two letters are often
    /// missed) is as far from its report as the nearest one that was.
    static func places(_ icons: [Icon], layout: String, on picture: UIImage?) -> [Icon: CGPoint] {
        if layout != on { (on, seen) = (layout, [:]) }
        var places = seen.filter { icons.contains($0.key) }
        if places.count < icons.count, let picture {
            let words = read(picture)
            for icon in icons where places[icon] == nil {
                if let spot = spot(icon, among: words) { places[icon] = spot }
            }
            // Only the surely misplaced ones say how far a neighbor is out.
            let readOnes = places.filter { !$0.key.stays }
            func gap(_ a: Icon, _ b: Icon) -> CGFloat {
                hypot(a.reported.midX - b.reported.midX, a.reported.midY - b.reported.midY)
            }
            for icon in icons where places[icon] == nil && !icon.stays {
                guard let near = readOnes.keys.min(by: { gap($0, icon) < gap($1, icon) }),
                      gap(near, icon) < 300, let spot = readOnes[near] else { continue }
                places[icon] = CGPoint(x: spot.x + (icon.reported.midX - near.reported.midX).rounded(),
                                       y: spot.y + (icon.reported.midY - near.reported.midY).rounded())
            }
            seen.merge(places) { _, new in new }
        }
        return places
    }

    private static func spot(_ icon: Icon, among words: [(String, CGPoint)]) -> CGPoint? {
        let wanted = plain(icon.name.replacingOccurrences(of: " folder", with: ""))
        // A long name is cut short on the screen.
        let found = words.filter { text, _ in text == wanted || (text.count >= 8 && wanted.hasPrefix(text)) }
        // A widget may carry the same name higher up; the icon's own label is level with its frame.
        let level = icon.reported.midY + icon.reported.height / 3
        guard let label = found.min(by: { abs($0.1.y - level) < abs($1.1.y - level) })?.1 else { return nil }
        return CGPoint(x: label.x.rounded(), y: (label.y - icon.reported.height / 2 + 8).rounded())
    }

    private static func plain(_ text: String) -> String {
        // A capital I and a small l look the same on the screen.
        text.lowercased().replacingOccurrences(of: "l", with: "i").filter { $0.isLetter || $0.isNumber }
    }

    /// Every line of writing in the picture and its middle, in screen points.
    private static func read(_ picture: UIImage) -> [(String, CGPoint)] {
        let size = picture.size
        let format = UIGraphicsImageRendererFormat()
        format.scale = 2
        // Drawn afresh so that it is the right way up, however the panel is built.
        let upright = UIGraphicsImageRenderer(size: size, format: format).image { _ in picture.draw(at: .zero) }
        guard let image = upright.cgImage else { return [] }
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = .accurate
        request.usesLanguageCorrection = false
        request.minimumTextHeight = 0.012
        try? VNImageRequestHandler(cgImage: image).perform([request])
        return (request.results ?? []).compactMap { line in
            guard let text = line.topCandidates(1).first?.string else { return nil }
            let box = line.boundingBox
            return (plain(text), CGPoint(x: box.midX * size.width, y: (1 - box.midY) * size.height))
        }
    }
}
