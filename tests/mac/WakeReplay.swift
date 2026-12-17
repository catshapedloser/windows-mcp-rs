import Foundation

/// "Hey Pilot" checked two ways: the rules on written text, then recordings
/// through the same recognizer the microphone uses.
///
///     swiftc -swift-version 5 -parse-as-library companion/Speech.swift \
///       phone/Shared/WakeWord.swift tests/mac/WakeReplay.swift -o /tmp/wake
///     say -o /tmp/a.aiff "Hey Pilot, open the calculator"
///     /tmp/wake /tmp/a.aiff
///
/// A recording made by `say` is a synthetic voice, not a person at a microphone.
@main struct WakeReplay {
    static func rules() -> [String] {
        var failed: [String] = []
        func check(_ ok: Bool, _ what: String) { if !ok { failed.append(what) } }
        let after = WakeWord.request
        check(after("Hey Pilot, open Notes") == "open Notes", "request after hey")
        check(after("OK pilot open Notes.") == "open Notes.", "request after ok")
        check(after("Okay, Pilot. Open Notes") == "Open Notes", "request after okay")
        check(after("Hi Pilot") == "", "phrase alone")
        check(after("so anyway hey pilot what time is it") == "what time is it", "talk before it")
        check(after("the pilot said hello") == nil, "pilot without a greeting")
        check(after("hey there, a pilot program") == nil, "greeting not beside the name")

        var w = WakeWord()
        check(w.hear("send the report to Dana", final: true, at: 0, working: false) == .nothing, "waiting ignores talk")
        check(w.hear("stop", final: true, at: 0, working: false) == .nothing, "stop with nothing running")
        check(w.hear("stop", final: true, at: 0, working: true) == .words("stop"), "stop needs no name while working")
        check(w.hear("Hey Pilot", final: true, at: 10, working: false) == .woke, "woke")
        check(w.hear("open Notes", final: true, at: 17, working: false) == .words("open Notes"), "request in the next breath")
        var long = WakeWord()
        _ = long.hear("Hey Pilot open Notes", final: true, at: 17, working: false)
        check(!long.lapsed(316) && long.lapsed(318), "one wake covers five quiet minutes of follow ups")
        _ = long.hear("and then go to", final: true, at: 28, working: false)
        check(!long.lapsed(55), "mid sentence it keeps waiting while she thinks")
        long.stay(at: 57)
        check(!long.lapsed(170), "a running job holds it open")
        _ = long.hear("thanks Pilot", final: true, at: 60, working: false)
        check(long.phase == .waiting, "saying thanks sends it back to sleep")
        var held = WakeWord()
        held.attend(at: 0)
        _ = held.hear("open Notes", final: true, at: 5, working: false)
        check(!held.lapsed(120) && held.lapsed(126), "a mic opened by hand stays open through a long pause")
        check(w.hear("make it bigger", final: true, at: 22, working: false) == .words("make it bigger"), "follow up")
        check(w.hear("did you feed the cat", final: true, at: 400, working: false) == .nothing, "asleep again")
        check(w.hear("hi pilot never mind", final: true, at: 410, working: false) == .nothing, "dismissed")
        check(w.phase == .waiting, "dismissal sleeps")
        var kill = WakeWord()
        check(kill.hear("pilot stop", final: false, at: 0, working: false) == .kill, "pilot stop needs no pause or waking")
        _ = kill.hear("hey pilot open Notes", final: true, at: 1, working: false)
        check(kill.hear("wait Pilot, stop.", final: true, at: 2, working: true) == .kill && kill.phase == .waiting, "kill ends the conversation")
        check(kill.hear("open Maps", final: true, at: 3, working: false) == .nothing, "nothing is taken after it")
        check(kill.hear("Pilot stop listening", final: true, at: 4, working: false) == .kill, "the long form is the same switch")
        check(kill.hear("stop listening", final: true, at: 5, working: false) == .nothing, "bare, and asleep, it is just talk")
        return failed
    }

    static func main() async throws {
        let failed = rules()
        print(failed.isEmpty ? "rules ok" : "rules FAILED: " + failed.joined(separator: ", "))
        for path in CommandLine.arguments.dropFirst() {
            final class Box: @unchecked Sendable {
                var wake = WakeWord()
                var sent: [String] = []
                var woke = false
            }
            let box = Box()
            let speech = PilotSpeech(result: { _, final, text, audio in
                let heard = box.wake.hear(text, final: final, at: audio, working: false)
                if heard != .nothing { box.woke = true }
                if final, case .words(let words) = heard { box.sent.append(words) }
                if final { print("  heard \"\(text)\" -> \(heard)") }
            })
            try await speech.run(file: URL(fileURLWithPath: path))
            print((path as NSString).lastPathComponent, box.woke ? "woke" : "asleep", box.sent)
        }
        if !failed.isEmpty { exit(1) }
    }
}
