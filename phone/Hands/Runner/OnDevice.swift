import Foundation
import Speech
import XCTest
#if canImport(FoundationModels)
import FoundationModels
#endif

/// What this phone can work out for itself. Only reported for now: nothing is routed to it
/// until it is shown to be right often enough.
enum OnDevice {
    /// Which phone this is and what it can do, read now, for whichever model is driving.
    static func profile(on screen: XCUIScreen) -> String {
        var name = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"].map { "\($0) (simulator)" }
        if name == nil {
            var system = utsname()
            uname(&system)
            name = withUnsafeBytes(of: &system.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        }
        let size = Screen.screenSize(screen)
        var lines = ["\(name ?? "iPhone"), iOS \(ProcessInfo.processInfo.operatingSystemVersionString)"]
        if XCUIScreen.screens.count > 1 {
            lines.append(min(size.width, size.height) > 600
                ? "folding phone, unfolded now: two apps fit side by side (`beside App`)"
                : "folding phone, folded now: one app at a time until the owner unfolds it")
        } else {
            lines.append("one screen: one app at a time")
        }
        lines.append("on this phone: Apple language model \(model); live transcription \(speech); Vision text reading yes")
        return lines.joined(separator: "\n")
    }

    static var speech: String {
        if #available(iOS 26.0, *) { return SpeechTranscriber.isAvailable ? "available" : "unavailable" }
        return "not on this iOS"
    }

    static var model: String {
        #if canImport(FoundationModels)
        if #available(iOS 26.0, *) {
            if case let .unavailable(why) = SystemLanguageModel.default.availability { return "unavailable (\(why))" }
            return "available"
        }
        #endif
        return "not on this iOS"
    }
}
