import Foundation

/// A button that does something hard to take back gets a countdown first, whether or not the
/// model asked for one. The seconds and words are the Mac's (src/pilot/hold.rs).
struct Risk: Equatable {
    let seconds: Int
    let verb: String

    /// `name` is what the control reads. Only its first words count, so a mailbox called
    /// "Sent" or a note that merely mentions deleting is left alone.
    static func of(_ name: String, kind: String) -> Risk? {
        guard ["button", "item", "cell", "link"].contains(kind) else { return nil }
        let words = name.lowercased().split { !$0.isLetter }.map(String.init)
        guard let first = words.first, words.count <= 4 else { return nil }
        let rest = Set(words.dropFirst())
        switch first {
        case "buy", "pay", "purchase", "subscribe", "transfer": return Risk(seconds: 10, verb: "Paying")
        case "place" where rest.contains("order"): return Risk(seconds: 10, verb: "Paying")
        case "erase": return Risk(seconds: 10, verb: "Deleting")
        // A stopwatch's Reset loses nothing; "Reset All Settings" does.
        case "reset" where !rest.isEmpty: return Risk(seconds: 10, verb: "Resetting")
        case "empty" where rest.contains("trash") || rest.contains("bin"): return Risk(seconds: 10, verb: "Deleting")
        case "delete" where !rest.isDisjoint(with: ["account", "all", "permanently", "forever"]):
            return Risk(seconds: 10, verb: "Deleting")
        case "delete", "trash", "remove", "discard": return Risk(seconds: 3, verb: "Deleting")
        case "send": return Risk(seconds: 5, verb: "Sending")
        case "submit", "publish", "post": return Risk(seconds: 5, verb: "Submitting")
        case "call" where words.count == 1: return Risk(seconds: 5, verb: "Calling")
        default: return nil
        }
    }

    /// iOS asking the owner for a privacy grant. Only they answer it, so nothing touches the screen
    /// while it is open. Home and opening an app still work.
    static func permission(_ openings: [String]) -> String? {
        openings.first {
            let words = $0.lowercased().replacingOccurrences(of: "\u{201C}", with: "\"").replacingOccurrences(of: "\u{201D}", with: "\"")
            return words.hasPrefix("allow \"") || words.contains("\" would like to ")
        }
    }

    static let touches: Set = ["tap", "click", "dclick", "rclick", "press", "drag", "swipe", "stroke", "scroll",
                               "refresh", "pinch", "rotate", "type", "key", "beside"]

    /// Every word agrees and at least one means yes; anything else said during a countdown holds it.
    static func agrees(_ text: String) -> Bool {
        let yes: Set = ["yes", "yeah", "yep", "sure", "go", "send", "delete", "submit", "post", "do", "confirm", "confirmed", "proceed"]
        let also: Set = ["ok", "okay", "ahead", "it", "that", "now", "please"]
        let words = text.lowercased().split { !$0.isLetter && $0 != "'" }.map(String.init)
        return !words.isEmpty && words.count <= 6 && words.contains(where: yes.contains)
            && words.allSatisfy { yes.contains($0) || also.contains($0) }
    }
}
