import AppKit

/// A reply has one home: a large bubble on the click-through annotation
/// surface, beside what Pilot just worked on, or in the middle of the screen.
/// The expanded document view is only opened for an explicit request.
@MainActor final class Replies {
    enum State {case idle, composing, streaming(Double), finished}
    private(set) var state=State.idle
    private(set) var preview=""
    static let tag="pilot.reply"
    private var reading:(regions:[CGRect],until:Double)?
    private let tap=BubbleTap()
    func viewChanged(_ packet:[String:Any]?) {
        guard let rows=packet?["avoid"] as? [[NSNumber]],(1...49).contains(rows.count) else{reading=nil;return}
        let regions=rows.compactMap{v -> CGRect? in
            guard v.count==4,v.allSatisfy({abs($0.doubleValue)<=100000}),v[2].intValue>0,v[3].intValue>0 else{return nil}
            return CGRect(x:v[0].doubleValue,y:v[1].doubleValue,width:v[2].doubleValue,height:v[3].doubleValue)
        }
        // A 30 second live watch can finish without a second frame. Keep
        // its placement through the provider's response to a timeout.
        let ttl:Double=packet?["live"] as? Bool==true ? 48:20
        reading=(regions,CACurrentMediaTime()+ttl)
    }
    func clear(_ app:Controller) {
        state = .idle; preview=""
        if app.guides.marks.contains(where:{$0.tag==Self.tag}){
            _=app.guides.apply([["shape":"clear","clear_tag":Self.tag]],home:.zero)
        }
    }
    /// The last answer stays up while the next one is on its way, so talking
    /// over it does not lose it. The new one takes its place.
    func begin(_ app:Controller) {
        state = .composing; preview=""
    }
    func present(_ app:Controller,title:String,text:String,final:Bool) {
        guard !app.presence.held,app.workSession.phase.available else{return}
        let now=CACurrentMediaTime()
        if !final {
            guard text.count>=12 || text.contains("\n") else{return}
            if case let .streaming(t)=state,now-t<0.10{return}
        }
        let clean=text.split(whereSeparator:\.isWhitespace).joined(separator:" ")
        guard !clean.isEmpty else{return}
        // The chat keeps every answer in full. While it is open, no bubble.
        app.entry.answered(text.trimmingCharacters(in:.whitespacesAndNewlines),final:final)
        if app.entry.isVisible{state=final ? .finished:.streaming(now);return}
        // Leave longer answers in the menu. Never grow a sheet over the work.
        let room=220
        let clipped=clean.count>room
        let snippet=clipped ? String(clean.prefix(room-5)).trimmingCharacters(in:.whitespacesAndNewlines)+"…" : clean
        if !final && snippet==preview{return}
        let heading=title + (final && (clipped || app.entry.didSomething) ? "  ·  Click for history":"")
        let shown=bubble(app,tag:Self.tag,title:heading,text:snippet,
                         ttl:!final ? 12000:max(10000,min(30000,clean.count*110)))
        if !shown{app.update("Answer ready","Open last answer")}
        if final{reading=nil}
        if final && shown{tap.over(app,tag:Self.tag)}
        preview=snippet
        state=final ? .finished:.streaming(now)
    }
    private static let holding="pilot.hold"
    /// What is about to happen and how long they have to stop it.
    func countdown(_ app:Controller,state:String,what:String,left:Int){
        let subject=what.isEmpty ? "This":String(what.prefix(160))
        switch state{
        case "counting":
            _=bubble(app,tag:Self.holding,title:"In \(left)  ·  say send, wait or a change",text:subject,ttl:2500)
        case "held":
            _=bubble(app,tag:Self.holding,title:"Held",text:subject,ttl:4000)
        default:
            _=app.guides.apply([["shape":"clear","clear_tag":Self.holding]],home:.zero)
        }
    }
    /// Beside what Pilot just worked on, or in the middle of that screen.
    private func bubble(_ app:Controller,tag:String,title:String,text:String,ttl:Int)->Bool{
        guard app.visible || app.diagnostics.providerTest || app.diagnostics.planTest else{return true}
        let now=CACurrentMediaTime()
        let top=NSScreen.screens.first?.frame.maxY ?? 0
        let thing=app.interest.flatMap{now-$0.at<60 ? $0.point:nil}
        let pointer=NSEvent.mouseLocation
        let area=(NSScreen.screens.first{$0.frame.contains(thing ?? pointer)} ?? app.hub.screen ?? NSScreen.screens.first)?.visibleFrame ?? .zero
        let spot=thing ?? CGPoint(x:area.midX,y:area.midY)
        let at=CGPoint(x:spot.x,y:top-spot.y)
        var item:[String:Any]=["shape":"bubble","x":at.x,"y":at.y,"w":56,"h":40,"text":text,"title":title,
           "tag":tag,"replace_tag":true,"banner":true,"beside":thing != nil,"ttl_ms":ttl]
        if let reading,reading.until>now {item["text_bounds"]=reading.regions}
        return app.guides.apply([item],home:at) == 1
    }
}

/// The bubble lets clicks through so it never blocks a job. Once the job is
/// over, this sits exactly on it, and a click there opens the history.
final class BubbleTap: Glass {
    private final class Face: NSView {
        var press: (() -> Void)?
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func mouseUp(with event: NSEvent) { press?() }
        override func accessibilityRole() -> NSAccessibility.Role? { .button }
        override func accessibilityLabel() -> String? { "Show history" }
        override func isAccessibilityElement() -> Bool { true }
        override func accessibilityPerformPress() -> Bool { press?(); return true }
    }
    private let face = Face()
    private var watch: Timer?
    init() {
        super.init(clickThrough: false)
        // Barely there, because clicks pass through a fully clear window.
        face.wantsLayer = true
        face.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.02).cgColor
        contentView = face
    }
    func over(_ app: Controller, tag: String) {
        close()
        face.press = { [weak self, weak app] in self?.close(); app?.history() }
        let follow = { [weak self, weak app] in
            guard let self, let app else { return }
            if case .working = app.presence { self.close(); return }
            guard let box = app.guides.box(of: tag) else { self.close(); return }
            let frame = GuideDeck.flip(box, NSScreen.screens.first?.frame.maxY ?? 0)
            if self.frame != frame { self.setFrame(frame, display: true) }
            if !self.isVisible { self.orderFrontRegardless() }
        }
        follow()
        watch = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { _ in MainActor.assumeIsolated { follow() } }
    }
    override func close() {
        watch?.invalidate(); watch = nil
        orderOut(nil)
    }
}
