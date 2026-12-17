import AppKit

/// What was said in this sitting, oldest first. Memory only: nothing here is
/// saved, and the run records keep their own rules.
struct ChatLog {
    enum Kind { case asked, answered, did }
    struct Turn: Equatable { var kind: Kind; var text: String }
    private(set) var turns = [Turn]()
    private var streaming = false
    mutating func asked(_ text: String) {
        add(.init(kind: .asked, text: text))
        streaming = false
    }
    /// A partial answer is replaced in place until the final one lands.
    mutating func answered(_ text: String, final: Bool) {
        let turn = Turn(kind: .answered, text: text)
        // Steps can land while an answer is still arriving, so look past them.
        if streaming, let open = turns.lastIndex(where: { $0.kind != .did }), turns[open].kind == .answered {
            turns.remove(at: open)
            add(turn)
        } else if turns.last(where: { $0.kind != .did }) != turn { add(turn) }
        streaming = !final
    }
    /// One thing Pilot did, kept with the others done around it.
    mutating func did(_ words: String) {
        guard var last = turns.last, last.kind == .did else { add(.init(kind: .did, text: words)); return }
        var lines = last.text.components(separatedBy: "\n")
        guard lines.last != words else { return }
        lines.append(words)
        last.text = lines.suffix(30).joined(separator: "\n")
        turns[turns.count - 1] = last
    }
    private mutating func add(_ turn: Turn) {
        turns.append(turn)
        if turns.count > 40 { turns.removeFirst(turns.count - 40) }
    }
}

/// The chat window: what was said above, the instruction field below.
final class EntryPanel: NSPanel, NSTextFieldDelegate {
    static let width: CGFloat = 620
    private static let inset: CGFloat = 18
    private static let logCeiling: CGFloat = 360
    let editor = NSTextField()
    private let scroll = NSScrollView()
    private let transcript = NSTextView()
    private let rule = NSView()
    private let shut = PilotButton("xmark", "Close")
    private var log = ChatLog()
    var turns: [ChatLog.Turn] { log.turns }
    private let body = NSView()
    var submit: ((String) -> Void)?
    var changed: ((String) -> Void)?
    var hidden: (() -> Void)?
    var anchoredAbove = false
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    init() {
        super.init(contentRect: CGRect(x: 0, y: 0, width: Self.width, height: 50),
                   styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        isOpaque = false; backgroundColor = .clear; level = .statusBar; isReleasedWhenClosed = false
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        contentView = Frost(radius: 18, tint: NSColor.pilotInk.withAlphaComponent(0.72), holding: body)
        editor.isBordered = false; editor.drawsBackground = false
        editor.textColor = .pilotText; editor.font = .systemFont(ofSize: 17)
        editor.focusRingType = .none
        editor.lineBreakMode = .byWordWrapping
        editor.cell?.wraps = true; editor.cell?.isScrollable = false
        editor.maximumNumberOfLines = 7
        editor.setAccessibilityLabel("Tell Pilot what to do")
        editor.placeholderAttributedString = NSAttributedString(string: "Tell Pilot what to do",
            attributes: [.foregroundColor: NSColor.pilotSecondary, .font: NSFont.systemFont(ofSize: 17)])
        editor.target = self; editor.action = #selector(send)
        editor.delegate = self
        transcript.isEditable = false; transcript.drawsBackground = false
        transcript.textContainerInset = .zero
        transcript.textContainer?.lineFragmentPadding = 0
        transcript.textContainer?.widthTracksTextView = true
        transcript.isVerticallyResizable = true
        transcript.autoresizingMask = .width
        transcript.setAccessibilityLabel("Conversation")
        scroll.documentView = transcript
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        rule.wantsLayer = true
        rule.layer?.backgroundColor = NSColor.white.withAlphaComponent(0.12).cgColor
        body.addSubview(scroll)
        body.addSubview(rule)
        body.addSubview(editor)
        shut.fire = { [weak self] in self?.orderOut(nil) }
        body.addSubview(shut)
        sharingType = .none
        fit()
    }

    override func orderOut(_ sender: Any?) {
        hidden?()
        super.orderOut(sender)
    }
    func asked(_ text: String) { log.asked(text); renderLog() }
    func answered(_ text: String, final: Bool) { log.answered(text, final: final); renderLog() }
    func did(_ words: String) { log.did(words); renderLog() }
    var didSomething: Bool { log.turns.last(where: { $0.kind != .answered })?.kind == .did }

    private func renderLog() {
        let page = NSMutableAttributedString()
        for (index, turn) in log.turns.enumerated() {
            let paragraph = NSMutableParagraphStyle()
            paragraph.lineSpacing = 2
            paragraph.paragraphSpacingBefore = turn.kind == .asked && index > 0 ? 12 : 4
            let size: CGFloat, weight: NSFont.Weight, color: NSColor
            switch turn.kind {
            case .asked: (size, weight, color) = (13.5, .medium, .pilotSky)
            case .answered: (size, weight, color) = (15, .regular, .pilotText)
            case .did: (size, weight, color) = (12.5, .regular, .pilotSecondary)
            }
            page.append(NSAttributedString(string: (index == 0 ? "" : "\n") + turn.text, attributes: [
                .font: NSFont.systemFont(ofSize: size, weight: weight),
                .foregroundColor: color,
                .paragraphStyle: paragraph]))
        }
        transcript.textStorage?.setAttributedString(page)
        fit()
        transcript.scrollRangeToVisible(NSRange(location: page.length, length: 0))
    }

    private static func height(of text: NSAttributedString, width: CGFloat) -> CGFloat {
        ceil(text.boundingRect(with: NSSize(width: width, height: .greatestFiniteMagnitude),
                               options: [.usesLineFragmentOrigin, .usesFontLeading]).height)
    }

    /// Size to the words. Under the orb the top edge stays put, above it the bottom one.
    func fit() {
        // The right edge keeps a lane for the close button.
        let inner = frame.width - Self.inset * 2 - 14
        let value = editor.stringValue
        let typed = NSAttributedString(string: value.isEmpty ? " " : value,
            attributes: [.font: editor.font ?? NSFont.systemFont(ofSize: 17)])
        let input = min(170, max(24, Self.height(of: typed, width: inner - 8) + 4))
        let said = transcript.textStorage.flatMap { $0.length == 0 ? nil : min(Self.logCeiling, Self.height(of: $0, width: inner) + 6) } ?? 0
        var next = frame
        next.size.height = input + 26 + (said > 0 ? said + 20 : 0)
        if !anchoredAbove { next.origin.y -= next.height - frame.height }
        if let area = screen?.visibleFrame { next.origin = Placement.clamp(next.origin, size: next.size, in: area) }
        setFrame(next, display: false)
        editor.frame = NSRect(x: Self.inset, y: 13, width: inner, height: input)
        rule.frame = NSRect(x: Self.inset, y: 13 + input + 11, width: inner, height: 1)
        scroll.frame = NSRect(x: Self.inset, y: 13 + input + 21, width: inner, height: said)
        transcript.frame.size.width = inner
        rule.isHidden = said == 0; scroll.isHidden = said == 0
        shut.frame = NSRect(x: next.width - 28, y: next.height - 28, width: 20, height: 20)
        if let view = editor.currentEditor() as? NSTextView {
            view.enclosingScrollView?.frame = editor.frame
            view.scrollRangeToVisible(view.selectedRange())
        }
        displayIfNeeded()
    }

    /// Never wider than the screen it opens on.
    func widen(for area: CGRect) { setContentSize(NSSize(width: min(Self.width, area.width - 24), height: frame.height)) }

    func controlTextDidChange(_ notification: Notification) {
        fit()
        changed?(editor.stringValue)
    }
    @objc func send() {
        let text = editor.stringValue
        guard !text.isEmpty else { orderOut(nil); return }
        editor.stringValue = ""
        hidden?()
        asked(text)
        submit?(text)
    }
    func control(_ control: NSControl, textView: NSTextView, doCommandBy command: Selector) -> Bool {
        if command == #selector(cancelOperation(_:)) { orderOut(nil); return true }
        if command == #selector(insertNewline(_:)), NSApp.currentEvent?.modifierFlags.contains(.shift) != true, !textView.hasMarkedText() {
            editor.stringValue = textView.string; send(); return true
        }
        return false
    }
    override func cancelOperation(_ sender: Any?) { orderOut(nil) }
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.modifierFlags.intersection([.command, .control, .option, .shift]) == .command,
           let text = firstResponder as? NSTextView {
            switch event.charactersIgnoringModifiers?.lowercased() {
            case "a": text.selectAll(nil)
            case "c": text.copy(nil)
            case "v": text.pasteAsPlainText(nil)
            case "x": text.cut(nil)
            case "z": text.undoManager?.undo()
            default: return super.performKeyEquivalent(with: event)
            }
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
    /// A conversation stays up when she clicks elsewhere, or Pilot does. An
    /// empty box she never used goes away like any quick entry field.
    override func resignKey() {
        super.resignKey()
        if log.turns.isEmpty && editor.stringValue.isEmpty { orderOut(nil) }
    }
    override func becomeKey() {
        ignoresMouseEvents = false
        super.becomeKey()
    }
    /// While Pilot works and she is not typing here, clicks go through to the
    /// app underneath, so the box never blocks the thing being worked on.
    func letThrough(_ working: Bool) { ignoresMouseEvents = working && !isKeyWindow }
}
