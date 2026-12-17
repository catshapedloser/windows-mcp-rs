// Proof lines on the phone, checked on the Mac:
// swiftc -parse-as-library phone/Hands/Runner/Proof.swift phone/Tests/ProofChecks.swift -o proof-checks && ./proof-checks
import Foundation
import CoreGraphics

@main struct ProofChecks {
    private static var failures: [String] = []
    private static var checked = 0

    static func verify(_ name: String, _ result: Bool) {
        checked += 1
        if !result { failures.append(name) }
    }

    /// One text per name, stacked 40 points apart from `top`.
    static func screen(_ names: [String], app: String = "a.b", heading: String = "", top: Int = 100) -> Shot {
        Shot(app: app, heading: heading, items: names.enumerated().map {
            Shot.Item(kind: "text", name: $1, at: CGPoint(x: 100, y: top + $0 * 40))
        })
    }

    /// Feeds reads to a watch, one every quarter second, until it answers.
    static func judge(_ want: Watch.Want, _ words: String, before: Shot?, _ reads: [Shot]) -> (Watch.Verdict, Double)? {
        var watch = Watch(want, words, before: before)
        var since = before.map { [$0] } ?? []
        for step in 0..<40 {
            let now = reads[min(step, reads.count - 1)]
            since.append(now)
            if let verdict = watch.read(now, since: since, after: Double(step) * 0.25) { return (verdict, Double(step) * 0.25) }
        }
        return nil
    }

    static func main() {
        // The cases of src/live_view.rs.
        let old = screen(["Saved"])
        verify("text left over is not new", old.count("saved") == 1)
        verify("a second one is new", screen(["Saved", "Saved"]).count("saved") > old.count("saved"))
        verify("blank words count nothing", old.count("  ") == 0)
        let order = screen(["Order   SHIPPED"], heading: "App | Page")
        verify("case and spacing", order.count("order shipped") == 1)
        verify("the title counts", order.count("page") == 1)
        verify("whole words", screen(["Row 30", "Unsaved"]).count("Row 3") == 0 && screen(["Unsaved"]).count("saved") == 0)
        verify("punctuation ends a word", screen(["Saved."]).count("saved") == 1)
        verify("values count", Shot(app: "a", items: [.init(kind: "textfield", name: "Name", value: "Sam")]).count("sam") == 1)

        let form = screen(["Name", "Save"])
        let done = screen(["Name", "Save", "Saved"])
        verify("expect met", judge(.appear, "saved", before: form, [form, done])?.0 == .met)
        verify("expect met first time with no screen before", judge(.appear, "saved", before: nil, [done])?.0 == .met)
        let already = judge(.appear, "save", before: form, [form])
        verify("already there waits out the patience", already?.0 == .alreadyThere && already?.1 == Watch.patience)
        let moved = judge(.appear, "save", before: form, [done])
        verify("already there on a settled screen", moved?.0 == .alreadyThere && moved?.1 == Watch.settledFloor)
        verify("never seen", judge(.appear, "sent", before: form, [done])?.0 == .notSeen)
        var late = Watch(.appear, "saved", before: form)
        let seen = [form, done, form]
        verify("flashed is believed once the screen is quiet",
               late.read(form, since: seen, after: 0) == nil && late.read(form, since: seen, after: Watch.flashFloor) == .flashed)
        var coming = Watch(.appear, "saved", before: form)
        verify("words on their way back are waited for",
               coming.read(screen(["Back"]), since: seen, after: 0) == nil && coming.read(done, since: seen, after: 0.25) == .met)

        let list = screen(["Milk", "Eggs"])
        let less = screen(["Eggs"])
        let left = judge(.leave, "milk", before: list, [list, less, less])
        verify("gone waits for two reads", left?.0 == .left && left?.1 == 0.5)
        verify("a redraw is not gone", judge(.leave, "milk", before: list, [less, list])?.0 == .stillThere)
        verify("still there", judge(.leave, "eggs", before: list, [less])?.0 == .stillThere)
        let never = judge(.leave, "bread", before: list, [less])
        verify("never there is said", never?.0 == .wasNotThere && never!.1 >= Watch.lateFloor)
        let loading = screen(["Eggs", "Loading"])
        verify("showed late and left", judge(.leave, "loading", before: less, [loading, less, less])?.0 == .left)

        var film = Film()
        verify("expect alone measures from the caller", film.before(caller: form) == form)
        film.saw(form, at: 0)
        film.acting()
        film.saw(done, at: 1)
        film.acting()
        verify("two actions are one claim", film.before(caller: nil) == form && film.since == [form, done])
        film.proved()
        verify("a second proof looks back too", film.before(caller: nil) == form)
        film.saw(done, at: 2)
        film.acting()
        verify("an action after a proof starts again", film.before(caller: nil) == done && film.since == [done])

        let page = screen(["Title", "Rows", "Pages", "Save"])
        let toast = screen(["Title", "Rows", "Pages", "Save", "Copied to library"])
        func said(_ shots: [Shot], known: [Shot]? = nil, moving: Bool = false) -> String? {
            Meanwhile.said(shots.enumerated().map { ($1, Double($0) * 0.5, moving) }, known: known ?? [shots.first!, shots.last!])
        }
        verify("a toast is told with its time", said([page, toast, page]) == "Seen meanwhile: \"Copied to library\" (0.5s)")
        verify("still showing is not meanwhile", said([page, toast]) == nil)
        verify("removed by the action is not meanwhile", said([toast, page, page]) == nil)
        let banner = screen(["Offline now"], top: 100).items + screen(["Title", "Rows", "Pages", "Save"], top: 140).items
        verify("a banner that pushes the rest", said([page, Shot(app: "a.b", items: banner), page])?.contains("Offline now") == true)
        verify("swapped in place", said([toast, screen(["Title", "Rows", "Pages", "Save", "Sending"]), page], known: [toast, page])?.contains("Sending") == true)
        let other = screen(["General", "About", "Version", "Storage"])
        verify("a page passed through is not news", said([page, other, page]) == nil)
        let first = ["Network", "Sounds", "Focus", "Screen Time", "General", "Camera"]
        let second = ["About", "Storage", "AirDrop", "CarPlay", "Fonts", "Language"]
        verify("two pages read at once are not news",
               said([screen(first), screen(first + second), screen(second)], known: [screen(second)]) == nil)
        let names = ["Alice", "Bob", "Carol", "Dan", "Eve", "Frank"]
        let entry = screen(["Name", "Done", "Cancel"])
        verify("what a new page brings and takes at once is not news",
               said([entry, screen(names + ["Find"]), screen(names)]) == nil)
        let arrived = screen(names + ["Added"])
        verify("a message that came with a page and stayed a moment is",
               Meanwhile.said([(entry, 0, false), (arrived, 0.5, false), (screen(names), 2.5, false)],
                              known: [entry, screen(names)])?.contains("Added") == true)
        let others = ["Gale", "Hank", "Ivy", "Jo", "Kim", "Lee"]
        let popping = screen(others + ["Return"])
        verify("a button flickering as a page leaves is not news",
               Meanwhile.said([(entry, 0, false), (screen(names + ["Return"]), 0.5, false), (popping, 1.8, false),
                               (screen(others), 1.9, false), (popping, 2.2, false), (screen(others), 2.4, false)],
                              known: [screen(others)]) == nil)
        let rows = screen((1...8).map { "Row \($0)" })
        let scrolled = screen((3...10).map { "Row \($0)" })
        verify("a scroll is not news", said([rows, scrolled, screen((9...16).map { "Row \($0)" })]) == nil)
        let below = screen(["Title", "Rows", "Pages", "Save"], top: 60).items + screen(["Lazy row"], top: 220).items
        verify("a row passing while scrolling is not news",
               said([page, Shot(app: "a.b", items: below), page], moving: true) == nil)
        let fields = Shot(app: "a.b", items: [.init(kind: "textfield", name: "First name", at: CGPoint(x: 100, y: 200)),
                                            .init(kind: "textfield", name: "Last name", at: CGPoint(x: 100, y: 260))])
        let cleared = Shot(app: "a.b", items: fields.items + [.init(kind: "button", name: "Clear text", at: CGPoint(x: 280, y: 200))])
        verify("a field's own button coming and going is not news", said([fields, cleared, fields]) == nil)
        verify("a toast over a still list is, even then", said([page, toast, page], moving: true) != nil)
        verify("another app is not news", said([page, screen(["Title", "Rows", "Pages", "Save", "Hi there"], app: "c.d"), page]) == nil)
        let tick = screen(["Title", "Rows", "Pages", "0:41 left"])
        verify("a ticking clock is not news", said([tick, screen(["Title", "Rows", "Pages", "0:40 left"]), screen(["Title", "Rows", "Pages", "0:39 left"])]) == nil)
        let typing = { (text: String) in
            Shot(app: "a.b", items: page.items + [.init(kind: "textfield", name: "Search", value: text)])
        }
        verify("typed text is not news", said([typing(""), typing("he"), typing("hel"), typing("hello")]) == nil)
        let many = screen(["Title", "Rows", "Pages", "Save"] + ["Aa", "Bb", "Cc"])
        verify("cut to a few", said([page, many, screen(["Title", "Rows", "Pages", "Save", "Dd", "Ee", "Ff"]),
                                     screen(["Title", "Rows", "Pages", "Save", "Gg", "Hh", "Ii"]), page])!
            .components(separatedBy: "\", ").count <= Meanwhile.most)

        verify("hold is kept in range", Hold(["1", "x"])?.seconds == 3 && Hold(["90"])?.seconds == 15)
        verify("hold keeps the reason", Hold(["5", "delete", "the", "note"]) == Hold(["5", "delete the note"]))
        verify("hold needs a number", Hold([]) == nil && Hold(["delete"]) == nil)

        print("{\"checks\": \(checked), \"failures\": \(failures), \"passed\": \(failures.isEmpty)}")
        if !failures.isEmpty { exit(2) }
    }
}
