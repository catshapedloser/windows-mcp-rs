import Foundation

/// What the phone's pill is told. The app shows it when this bundle runs inside Pilot Remote;
/// the separate runner has no listener and nothing happens.
enum Pill {
    static func say(_ phase: String, _ line: String = "", until: Date? = nil) {
        var said: [AnyHashable: Any] = ["phase": phase, "line": line]
        said["until"] = until
        NotificationCenter.default.post(name: Notification.Name("pilot.hands.says"), object: nil, userInfo: said)
    }

    static func gone() { say("gone") }

    /// Plain words for a line. What is typed is never shown: the pill is on the Lock Screen too.
    static func words(for line: String) -> String {
        let words = line.split(separator: " ", maxSplits: 1).map(String.init)
        let rest = words.count > 1 ? words[1] : ""
        let named = rest.first.map { $0 != "#" && !$0.isNumber } ?? false
        switch words.first?.lowercased() ?? "" {
        case "tap", "dclick", "press": return named ? "Tapping \(rest.prefix(32))" : "Tapping"
        case "type", "key": return "Typing"
        case "open": return "Opening \(rest.prefix(32))"
        case "scroll", "swipe", "refresh": return "Scrolling"
        case "drag", "pinch", "rotate": return "Moving things"
        case "stroke": return "Drawing"
        case "highlight", "circle", "box", "arrow", "label", "scribble", "annotate", "unmark": return "Pointing something out"
        case "expect", "gone", "wait": return "Waiting"
        case "home", "back", "switcher", "notifications", "control", "orient": return "Moving around"
        default: return "Working"
        }
    }
}
