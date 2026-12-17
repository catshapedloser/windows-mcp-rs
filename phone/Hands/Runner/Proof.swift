import Foundation
import CoreGraphics

// What proof lines are judged by. Plain values only, so it can be checked on a Mac
// (phone/Tests/ProofChecks.swift).

/// One read of the screen: what it says, and where.
struct Shot: Equatable {
    struct Item: Equatable {
        let kind: String
        let name: String
        var value = ""
        var at = CGPoint.zero

        /// What this item says.
        var texts: [String] { value.isEmpty || value == name ? [name] : [name, value] }
        /// What it says that could be news. Text a person typed is theirs.
        var told: [String] { ["textfield", "securefield", "textarea", "searchfield"].contains(kind) ? [name] : texts }
        var key: String { ([kind] + told).joined(separator: "|") }
        var place: String { "\(key)@\(Int(at.x.rounded())),\(Int(at.y.rounded()))" }
    }

    let app: String
    var heading = ""
    let items: [Item]

    /// How many times the screen says these words.
    func count(_ words: String) -> Int {
        let wanted = Shot.plain(words)
        return ([heading] + items.flatMap(\.texts)).reduce(0) { $0 + Shot.times(wanted, in: Shot.plain($1)) }
    }

    static func plain(_ text: String) -> String {
        text.split(whereSeparator: \.isWhitespace).joined(separator: " ").lowercased()
    }

    static func says(_ text: String, _ words: String) -> Bool { times(plain(words), in: plain(text)) > 0 }

    /// Whole words only, so "Row 3" is not found in "Row 30". Both sides already plain.
    private static func times(_ wanted: String, in text: String) -> Int {
        guard !wanted.isEmpty else { return 0 }
        let word = { (c: Character?) in c.map { $0.isLetter || $0.isNumber } ?? false }
        var from = text.startIndex, found = 0
        while let hit = text.range(of: wanted, range: from..<text.endIndex) {
            let before = hit.lowerBound > text.startIndex ? text[text.index(before: hit.lowerBound)] : nil
            let after = hit.upperBound < text.endIndex ? text[hit.upperBound] : nil
            if !(word(before) && word(wanted.first)), !(word(after) && word(wanted.last)) { found += 1 }
            from = text.index(after: hit.lowerBound)
        }
        return found
    }
}

/// `expect` and `gone`, fed one read at a time until there is an answer. The rule is the Mac's
/// (src/live_view.rs): only words that newly appear count, since text left over proves nothing.
struct Watch {
    enum Want { case appear, leave }
    enum Verdict: Equatable {
        /// The words newly appeared; `flashed` if they also left again before this look.
        case met, flashed
        /// The words left; `wasNotThere` if they were never seen at all.
        case left, wasNotThere
        case alreadyThere, notSeen, stillThere
    }

    static let patience = 6.0
    /// How soon a screen that has moved and settled without the words is believed.
    static let settledFloor = 2.0
    /// An action may take a moment to show what it is about to take away again.
    static let lateFloor = 0.4
    /// Words that showed and are not there now may still be on their way in with a new page.
    static let flashFloor = 1.0

    let want: Want
    let words: String
    /// The screen the words are measured against.
    let before: Shot?
    private var last: Shot?
    private var without = 0

    init(_ want: Want, _ words: String, before: Shot?) {
        (self.want, self.words, self.before) = (want, words, before)
    }

    /// `since` is every read after `before`, `now` is the newest (nil if the screen could not be read).
    mutating func read(_ now: Shot?, since: [Shot], after seconds: Double) -> Verdict? {
        let had = before?.count(words) ?? 0
        switch want {
        case .appear:
            if let now, now.count(words) > had { return .met }
            let quiet = now != nil && now == last
            last = now ?? last
            if since.contains(where: { $0.count(words) > had }) {
                return (quiet && seconds >= Self.flashFloor) || seconds >= Self.patience ? .flashed : nil
            }
            let settled = quiet && now != before
            guard seconds >= Self.patience || (settled && seconds >= Self.settledFloor) else { return nil }
            return had > 0 && (last?.count(words) ?? 0) > 0 ? .alreadyThere : .notSeen
        case .leave:
            guard let now, now.count(words) == 0 else {
                without = 0
                return seconds >= Self.patience ? .stillThere : nil
            }
            // Twice running: a list being redrawn is empty for a moment.
            without += 1
            let showed = had > 0 || since.contains { $0.count(words) > 0 }
            guard without >= 2, showed || seconds >= Self.lateFloor else { return nil }
            return showed ? .left : .wasNotThere
        }
    }
}

/// Every read made while one run of lines was performed, and where the present claim starts:
/// the screen before the first action since the last proof.
struct Film {
    enum Claim: Equatable {
        /// Nothing done yet.
        case none
        /// Something was done and is waiting to be proved, from this read on.
        case open(Int)
        /// Proved from this read; another proof line still looks back to it.
        case proved(Int)
    }

    /// One read; `moving` while a scroll or a drag is carrying things across the screen.
    typealias Read = (shot: Shot, at: Double, moving: Bool)

    private(set) var reads: [Read] = []
    private(set) var claim = Claim.none
    var moving = false

    mutating func saw(_ shot: Shot, at: Double) {
        if shot != reads.last?.shot { reads.append((shot, at, moving)) }
    }

    /// An action is about to be made; the screen it starts from has just been read.
    mutating func acting() {
        if case .open = claim { return }
        if !reads.isEmpty { claim = .open(reads.count - 1) }
    }

    mutating func proved() {
        if case .open(let from) = claim { claim = .proved(from) }
    }

    var isOpen: Bool {
        if case .open = claim { return true }
        return false
    }

    private var from: Int? {
        switch claim {
        case .none: nil
        case .open(let from), .proved(let from): from
        }
    }

    /// With no action before it, a proof is measured from what the caller was last given.
    func before(caller: Shot?) -> Shot? { from.map { reads[$0].shot } ?? caller }
    var since: [Shot] { reads[(from ?? 0)...].map(\.shot) }
}

/// Words that showed and left again while the screen around them held still, as a toast or a
/// banner does. A new page or a scroll carries words past too, and those are not news.
enum Meanwhile {
    static let most = 6, length = 80
    /// A message is a few things. Mid way between two pages XCTest reads both at once, so half a
    /// screen can seem to arrive or leave by itself.
    static let few = 4
    /// A screen still for this long has arrived. What goes sooner than that was part of a change.
    static let lingered = 0.6

    /// Whether the screen mostly stayed as it was from one read to the next.
    static func held(_ a: Shot, _ b: Shot, moving: Bool = false) -> Bool {
        guard a.app == b.app else { return false }
        let old = Set(a.items.map(\.key)), new = Set(b.items.map(\.key))
        let left = old.subtracting(new), added = new.subtracting(old)
        guard left.count <= few, added.count <= few,
              left.count * 2 <= old.count, added.count * 2 <= new.count else { return false }
        // A banner may push the rest along as it comes or goes. A swap with everything moved is
        // a scroll, and while scrolling even rows that only come or only go are passing by.
        if !moving, left.isEmpty || added.isEmpty { return true }
        let places = Set(a.items.map(\.place))
        let stayed = b.items.filter { old.contains($0.key) }
        return stayed.filter { places.contains($0.place) }.count * 2 >= stayed.count
    }

    /// A field shows buttons of its own while it is typed in, such as the one that empties it.
    static func ofAField(_ item: Shot.Item, among items: [Shot.Item]) -> Bool {
        item.kind == "button" && items.contains {
            ["textfield", "securefield", "searchfield"].contains($0.kind) && abs($0.at.y - item.at.y) <= 8
        }
    }

    /// `known` are screens whose words are not news: where the run began and where it ended.
    static func said(_ reads: [Film.Read], known: [Shot]) -> String? {
        var first: [String: Double] = [:]
        var passing: [(text: String, at: Double)] = []
        for (number, read) in reads.enumerated() {
            for item in read.shot.items where first[item.key] == nil { first[item.key] = read.at }
            guard number > 0, held(reads[number - 1].shot, read.shot, moving: read.moving) else { continue }
            let old = reads[number - 1].shot.items, new = read.shot.items
            let oldKeys = Set(old.map(\.key)), newKeys = Set(new.map(\.key))
            // Back again is a flicker of the animation, not something new.
            let came = new.filter { !oldKeys.contains($0.key) && first[$0.key] == read.at && !ofAField($0, among: new) }
            // Reads are only kept when something changed, so this is how long the screen was still.
            let still = read.at - reads[number - 1].at >= lingered
            let went = old.filter { still && !newKeys.contains($0.key) && !ofAField($0, among: old) }
            for item in came + went {
                passing += item.told.map { ($0, first[item.key] ?? read.at) }
            }
        }
        let have = known.flatMap { [$0.heading] + $0.items.flatMap(\.texts) }.map(Shot.plain).filter { !$0.isEmpty }
        // A clock or a percentage ticking is one thing, not many.
        func shape(_ text: String) -> String { String(text.map { $0.isNumber ? "#" : $0 }) }
        var shapes = Set(have.map(shape))
        var told: [String] = []
        for (text, at) in passing.sorted(by: { $0.at < $1.at }) {
            let plain = Shot.plain(text)
            guard plain.filter(\.isLetter).count >= 2,
                  // Already there, whole or as the larger part of a longer line.
                  !have.contains(where: { $0.contains(plain) || (plain.contains($0) && $0.count * 5 >= plain.count * 4) }),
                  shapes.insert(shape(plain)).inserted else { continue }
            told.append("\"\(text.prefix(length))\" (\(String(format: "%.1f", at))s)")
            if told.count == most { break }
        }
        return told.isEmpty ? nil : "Seen meanwhile: " + told.joined(separator: ", ")
    }
}

/// `hold 5 delete`: a countdown before something hard to take back. Seconds are kept in the
/// Mac's range (src/pilot/moves.rs).
struct Hold: Equatable {
    let seconds: Int
    let what: String

    init?(_ words: [String]) {
        guard let first = words.first, let asked = Int(first) else { return nil }
        seconds = min(max(asked, 3), 15)
        what = words.dropFirst().joined(separator: " ")
    }
}
