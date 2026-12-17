import Foundation

/// One owner per device. Requests can finish out of order. The phone's
/// per-instruction UUID is also the Mac's reference for the same turn.
@MainActor final class RunMonitor {
    static let shared=RunMonitor()
    private struct Live {
        let since:ContinuousClock.Instant
        var run:PilotRun
        var heard=[PilotRun.Point]()
        var lastPartial = -1
        var privateSpeech=false
        var firstResponse=false
        var hypothesisCount=0
        var measured=Set<PilotRun.Event>()
        var ms:Int{
            let t=since.duration(to:.now).components
            return max(0,Int(t.seconds*1000+t.attoseconds/1_000_000_000_000_000))
        }
    }
    private let archive:RunStore
    private let build:String
    private var live=[UInt64:Live]()
    private var last:UInt64?
    private var ids=[UInt64]()
    private let pref:String?
    private(set) var enabled:Bool
    init(archive:RunStore = .shared,build:String?=nil,preference:String?="PilotRecentRuns"){
        self.archive=archive
        self.build=build ?? Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String ?? "dev"
        pref=preference
        enabled=preference.flatMap{UserDefaults.standard.object(forKey:$0) as? Bool} ?? true
        if CommandLine.arguments.contains("--self-test"){enabled=false}
    }
    func setEnabled(_ yes:Bool){
        enabled=yes
        if let pref{UserDefaults.standard.set(yes,forKey:pref)}
        if !yes{live.removeAll();ids.removeAll();last=nil}
    }
    var current:UInt64?{last.flatMap{live[$0]?.run.state.done==false ? $0:nil}}
    func data(_ wire:UInt64)->PilotRun?{live[wire]?.run}
    func begin(_ wire:UInt64,origin:PilotRun.Origin,reference:UUID?=nil,otherBuild:String?=nil){
        guard enabled,wire>0 else{return}
        if var prior=live[wire]{
            guard !prior.run.state.done else{return}
            if let reference{prior.run.reference=reference.uuidString.replacingOccurrences(of:"-",with:"")}
            if let otherBuild{prior.run.otherBuild=RunPrivacy.identifier(otherBuild)}
            live[wire]=prior;return
        }
        if ids.count>=32{
            let first=ids.removeFirst()
            finish(first,.unverified,"No final result arrived.")
            live[first]=nil
        }
        var run=PilotRun(origin:origin,build:build,reference:reference)
        run.otherBuild=otherBuild.map(RunPrivacy.identifier)
        live[wire]=Live(since:.now,run:run);ids.append(wire);last=wire
    }
    func heard(_ wire:UInt64,text:String,final:Bool){
        guard var item=live[wire],item.run.state == .recording else{return}
        let ms=item.ms
        if !final{
            item.hypothesisCount+=1
            if item.hypothesisCount==1{item.run.note(.speech,ms:ms)}
            // Keep corrections only in RAM until a complete utterance can
            // be checked. Never write a partial password to disk.
            if RunPrivacy.sensitive(text){item.privateSpeech=true;item.heard=[]}
            if !item.privateSpeech && (item.lastPartial<0 || ms-item.lastPartial>=100){
                if item.heard.count>=32{item.heard.remove(at:1)}
                item.heard.append(.init(ms:ms,event:.hypothesis,info:RunPrivacy.text(text,limit:420)))
                item.lastPartial=ms
            }
            live[wire]=item;return
        }
        if !item.privateSpeech && !RunPrivacy.sensitive(text){item.run.steps+=item.heard}
        item.heard=[]
        if item.hypothesisCount>0{item.run.note(.input,"\(item.hypothesisCount) speech updates",ms:ms)}
        item.run.submit(text,ms:ms)
        live[wire]=item
        archive.save(item.run)
    }
    func submit(_ wire:UInt64,text:String,origin:PilotRun.Origin,reference:UUID?=nil,otherBuild:String?=nil){
        begin(wire,origin:origin,reference:reference,otherBuild:otherBuild)
        heard(wire,text:text,final:true)
    }
    func note(_ wire:UInt64,_ type:PilotRun.Event,_ info:String="",once:Bool=false){
        guard var item=live[wire],!item.run.state.done else{return}
        if once && !item.measured.insert(type).inserted{return}
        if item.run.state == .sent && [.received,.action,.model,.route,.working,.first,.inspection].contains(type){
            item.run.state = .working
        }
        item.run.note(type,item.run.restricted ? "":info,ms:item.ms)
        live[wire]=item
        if item.run.state != .recording && [.received,.model,.action,.evidence,.permission,.noEffect,.warning,.firstFrame,.route].contains(type){
            archive.save(item.run)
        }
    }
    func model(_ wire:UInt64,_ name:String,effort:String="",route:String="",source:String="",paid:String=""){
        guard var item=live[wire],!item.run.state.done else{return}
        item.run.model=RunPrivacy.identifier(name)
        item.run.effort=RunPrivacy.identifier(effort)
        if !route.isEmpty{item.run.route=RunPrivacy.identifier(route)}
        live[wire]=item
        note(wire,.model,[item.run.model,item.run.effort,item.run.route,RunPrivacy.identifier(source),RunPrivacy.identifier(paid)].filter{!$0.isEmpty}.joined(separator:" · "))
    }
    func path(_ wire:UInt64,_ label:String){
        guard var item=live[wire],!item.run.state.done else{return}
        item.run.route=RunPrivacy.identifier(label)
        live[wire]=item
        note(wire,.route,item.run.route)
    }
    func finish(_ wire:UInt64,_ state:PilotRun.State,_ reason:String="",response:String=""){
        guard var item=live[wire],!item.run.state.done,state.done else{return}
        item.heard=[]
        item.run.finish(state,reason:reason,response:response,ms:item.ms)
        live[wire]=item
        archive.save(item.run)
    }
    func stopAll(_ state:PilotRun.State,_ reason:String){
        for wire in ids{finish(wire,state,reason)}
    }
    func flush(){archive.flush()}
}

@MainActor extension RunMonitor {
    func answered(_ wire:UInt64,_ item:RemoteAnswer){
        if let ms=item.macMillis,ms>0 && ms<86_400_000{note(wire,.timing,"Mac \(ms) ms")}
        if let us=item.controlMillis,us>0 && us<86_400_000{note(wire,.timing,"Controls \(us) ms")}
        switch item.result{
        case .applied:finish(wire,.changed,response:item.text)
        case .blocked:finish(wire,.blocked,item.text)
        case .interrupted:finish(wire,.interrupted,item.text)
        case .answer,nil:finish(wire,.answer,response:item.text)
        }
    }
}

/// The phone can distinguish transport failure, an accepted instruction,
/// and a late receipt after a reconnect. No ticket is used to authenticate.
@MainActor final class PhoneRunEvents {
    private var references=[UUID:UInt64]()
    private var unnumbered:UInt64?
    private var speech:UInt64?
    private var inFlight:UInt64?
    private var lastView:RemoteViewState?
    private var previousStatus=""
    private var history:RunMonitor
    private var ordered=[UUID]()
    private var disconnected=false
    init(_ monitor:RunMonitor){history=monitor}

    func startSpeech(build:String?){
        guard speech==nil else{return}
        let key=DispatchTime.now().uptimeNanoseconds
        speech=key
        history.begin(key,origin:.phoneVoice,otherBuild:build)
    }
    func input(_ text:String,ticket:UUID?,voice:Bool,final:Bool,build:String?){
        if voice{startSpeech(build:build)}
        let key=(voice ? speech:nil) ?? DispatchTime.now().uptimeNanoseconds
        history.begin(key,origin:voice ? .phoneVoice:.phoneText,reference:ticket,otherBuild:build)
        history.heard(key,text:text,final:final)
        guard final else{return}
        if voice{speech=nil}
        if let ticket{
            if ordered.count>=24{
                let oldest=ordered.removeFirst()
                if let old=references.removeValue(forKey:oldest){history.finish(old,.unverified,"No receipt was returned.")}
            }
            references[ticket]=key;ordered.append(ticket)
        }else{unnumbered=key}
        if let old=inFlight{history.note(old,.redirected)}
        previousStatus="";lastView=nil;inFlight=key
    }
    func status(_ value:RemoteStatus){
        if let key=value.ticket.flatMap({references[$0]}) ?? (value.numbered==true ? nil:unnumbered){
            history.note(key,.received,once:true)
            if disconnected{history.note(key,.reconnect);disconnected=false}
            if let view=value.viewState,view != lastView{
                lastView=view
                history.note(key,.view,value.viewHold?.rawValue ?? view.rawValue)
            }
            if let source=value.handledBy,!source.isEmpty,previousStatus != source {
                // A device name is not an agent selection.
                previousStatus=source
                let worker=source.split(separator:" ").first.map(String.init) ?? ""
                if let worn=Kerchief(source){
                    history.model(key,worn.model,effort:worn.effort)
                } else if ["gpt","o1","o3","o4","claude","gemini"].contains(where:worker.lowercased().hasPrefix){
                    history.model(key,worker,effort:source.split(separator:" ").dropFirst().first.map(String.init) ?? "")
                }
            }
            if value.processing == true{history.note(key,.working,once:true)}
        }
        if let answer=value.completed,
           let wire=answer.ticket.flatMap({references[$0]}) ?? (value.numbered==true ? nil:unnumbered){
            guard history.data(wire)?.state.done==false else{return}
            history.note(wire,.received,once:true)
            history.answered(wire,answer)
            if wire==inFlight{inFlight=nil}
            if wire==unnumbered{unnumbered=nil}
        }
    }
    func frame(){if let id=inFlight{history.note(id,.firstFrame,once:true)}}
    func lost(){
        disconnected=true
        if let id=inFlight{history.note(id,.warning,"Connection dropped while waiting.")}
        endVoice()
    }
    func stop(){history.stopAll(.interrupted,"Stopped on iPhone.");inFlight=nil;endVoice()}
    func forget(){
        for key in references.values{history.finish(key,.unverified,"Left the connection before a receipt arrived.")}
        if let unnumbered{history.finish(unnumbered,.unverified,"No receipt was returned.")}
        ordered=[];references=[:];unnumbered=nil;inFlight=nil;previousStatus="";lastView=nil;disconnected=false;endVoice()
    }
    func endVoice(error:String?=nil){
        if let speech{
            history.finish(speech,error==nil ? .interrupted:.blocked,error ?? "No final transcript before the microphone stopped.")
            self.speech=nil
        }
    }
}
