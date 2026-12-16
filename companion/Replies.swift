import AppKit

/// Short replies share the existing click-through annotation surface. The
/// expanded document view is only opened for an explicit request.
@MainActor final class Replies {
    enum State {case idle, composing, streaming(Double), finished}
    private(set) var state=State.idle
    private(set) var preview=""
    private static let tag="pilot.reply"
    private var reading:(regions:[CGRect],until:Double)?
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
    func begin(_ app:Controller) {
        clear(app);state = .composing
    }
    func present(_ app:Controller,title:String,text:String,final:Bool) {
        guard !app.pill.stopped,app.workSession.phase.available else{return}
        let now=CACurrentMediaTime()
        if !final {
            guard text.count>=12 || text.contains("\n") else{return}
            if case let .streaming(t)=state,now-t<0.10{return}
        }
        let clean=text.split(whereSeparator:\.isWhitespace).joined(separator:" ")
        guard !clean.isEmpty else{return}
        // Leave longer answers in the menu. Never grow a sheet over the work.
        let clipped=clean.count>144
        let snippet=clipped ? String(clean.prefix(139)).trimmingCharacters(in:.whitespacesAndNewlines)+"…" : clean
        if !final && snippet==preview{return}
        let heading=title + (clipped && final ? "  ·  More in menu":"")
        let top=NSScreen.screens.first?.frame.maxY ?? 0
        let at=CGPoint(x:app.hub.frame.midX,y:top-app.hub.frame.minY+4)
        var item:[String:Any]=["shape":"bubble","x":at.x,"y":at.y,"text":snippet,"title":heading,
           "tag":Self.tag,"replace_tag":true,"ttl_ms":final ? max(5200,min(16000,clean.count*77)):4200]
        if let reading,reading.until>now {item["text_bounds"]=reading.regions}
        if app.visible || app.diagnostics.providerTest || app.diagnostics.planTest {
            if app.guides.apply([item],home:at) != 1{app.update("Answer ready","Open last answer")}
        }
        if final{reading=nil}
        preview=snippet
        state=final ? .finished:.streaming(now)
    }
}
