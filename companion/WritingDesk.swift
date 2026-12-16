import Foundation

/// The visible page is only a view on the work. Starting a different note or
/// search releases that view, without losing already requested writing. Results
/// live in a short, in-memory list. No task can execute its own output.
@MainActor final class WritingDesk {
    enum Mode:String {
        case summary,reply,shorter,brief,ticket
        var title:String{
            switch self{
            case .summary: return "Summary"
            case .reply,.ticket: return "Unsent reply"
            case .shorter: return "Shorter draft"
            case .brief: return "Summary and unsent reply"
            }
        }
    }
    struct Request{
        let id:UInt64
        let mode:Mode
        let source:String
        let note:String
        var revise:String?{mode == .shorter ? "Make it noticeably shorter, under 22 words. Keep the request and the most important figures." : nil}
    }
    enum State {case writing,ready,unchanged,failed}
    struct Item{
        let id:UInt64
        let mode:Mode
        let note:String
        let state:State
        let body:String
        let elapsed:Int
        var title:String{state == .unchanged ? "Original draft":mode.title}
    }
    private var running=[UInt64:Task<Void,Never>]()
    private var pending=[Request]()
    private var follow=[UInt64:UInt64]()
    private(set) var visible:UInt64?
    private(set) var recent=[Item]()
    var busy:Bool{!running.isEmpty || !pending.isEmpty}
    var count:Int{running.count+pending.count}
    var showingWork:Bool{visible.map{running[$0] != nil || follow.values.contains($0) || pending.map(\.id).contains($0)} ?? false}
    var changed:((Item,Bool)->Void)?
    var reopened:((Item)->Void)?
    private var epoch:UInt64=0

    func detach(){visible=nil}
    func show(_ id:UInt64){
        guard let item=recent.first(where:{$0.id==id})else{return}
        visible=id
        if let reopened{reopened(item)}else{changed?(item,true)}
    }
    func clear(){
        epoch &+= 1
        for job in running.values{job.cancel()}
        running.removeAll();pending.removeAll();follow.removeAll()
        recent.removeAll();visible=nil
    }
    func cancelVisible(){
        guard let key=visible else{return}
        visible=nil
        running.removeValue(forKey:key)?.cancel()
        pending.removeAll{$0.id==key}
        follow=follow.filter{$0.key != key && $0.value != key}
        recent.removeAll{$0.id==key}
        pump()
    }
    @discardableResult func ask(_ req:Request,display:Bool=true)->Bool{
        guard count<8,!req.source.isEmpty,
            running[req.id]==nil,!pending.contains(where:{$0.id==req.id}),
            !recent.contains(where:{$0.id==req.id}) else{return false}
        if display{visible=req.id}
        pending.append(req)
        pump()
        return true
    }
    /// A follow-up can arrive before the last token. Never rewrite the UI
    /// placeholder or an incomplete sentence.
    @discardableResult func shorten(id:UInt64,body:String,detail:String)->Bool{
        if let key=visible,showingWork {
            if follow.values.contains(key){return true}
            follow[key]=id
            return true
        }
        return ask(.init(id:id,mode:.shorter,source:body,note:detail))
    }
    private func pump(){
        // One local model decode at a time. Reads, audio, agent calls, and
        // presentation never wait for it. Keep the queue bounded.
        guard running.isEmpty,!pending.isEmpty else{return}
        let request=pending.removeFirst()
        let generation=epoch
        running[request.id]=Task {[weak self] in
            let start=DispatchTime.now().uptimeNanoseconds
            let write: @Sendable (String)async->Void = { [weak self] text in
                await self?.progress(request,text,generation)
            }
            var state:State = .ready
            var text=request.source
            do{
                if request.mode == .ticket,let hit=QueueFinding.read(request.source){
                    text=hit.draft
                }else if request.mode == .shorter,let hit=QueueFinding.read(request.source),hit.draft==request.source{
                    text=hit.concise
                }else if request.mode == .brief{
                    let first=try await LocalWriter.stream(mode:"summary",source:request.source,publish:write)
                    try Task.checkCancellation()
                    let last=try await LocalWriter.stream(mode:"reply",source:request.source){part in
                        await write(first+"\n\nUnsent reply\n"+part)
                    }
                    text=first+"\n\nUnsent reply\n"+last
                }else{
                    text=try await LocalWriter.stream(mode:request.mode.rawValue,source:request.source,revise:request.revise,publish:write)
                }
                if request.mode == .shorter && text.count>=request.source.count{
                    state = .unchanged;text=request.source
                }
            }catch{state = .failed}
            guard let self,!Task.isCancelled,self.epoch==generation else{return}
            let item=Item(id:request.id,mode:request.mode,note:request.note,state:state,body:text,elapsed:Int((DispatchTime.now().uptimeNanoseconds-start)/1000))
            running.removeValue(forKey:request.id)
            if state != .failed{
                recent.insert(item,at:0)
                if recent.count>8 {recent.removeLast()}
            }
            let next=follow.removeValue(forKey:request.id)
            let attached=visible==request.id
            changed?(item,attached && (next==nil || state == .failed))
            if let next,state != .failed {
                _=ask(.init(id:next,mode:.shorter,source:text,note:request.note),display:attached)
            }
            pump()
        }
    }
    private func progress(_ req:Request,_ body:String,_ generation:UInt64){
        guard visible==req.id,generation==epoch,running[req.id] != nil,follow[req.id]==nil else{return}
        changed?(.init(id:req.id,mode:req.mode,note:req.note,state:.writing,body:body,elapsed:0),true)
    }
}
