import AVFoundation
import SwiftUI

extension Notification.Name{ static let pilotAsked=Notification.Name("pilot.asked") }

/// A request from Siri, the Action button or Shortcuts, until the app takes it.
@MainActor enum Asked{ static var waiting:(words:String,at:Date,here:Bool)? }

/// "Hey Pilot" while Pilot Remote is open. This is the one owner of the mic for it: it lets go
/// whenever either talk button takes the mic. Until the phrase is heard, what the recognizer
/// writes is read here and dropped: not shown, sent or kept.
@MainActor final class HandsFree:ObservableObject{
    enum State:Equatable{
        case off,starting,waiting,awake
        case blocked(String)
    }
    @Published private(set) var state=State.off
    /// What became of the last request, when it could not go straight on.
    @Published private(set) var note=""
    @Published var on=UserDefaults.standard.bool(forKey:"PilotHandsFree"){
        didSet{
            UserDefaults.standard.set(on,forKey:"PilotHandsFree")
            if case .blocked=state{state = .off}
            sync()
        }
    }
    private weak var session:RemoteSession?
    private weak var ear:PhoneEar?
    private var front=false
    /// Asked for by Siri or the Action button: listens for one request even with the switch off.
    private var once=false
    /// A request with nowhere to go yet, dropped after half a minute.
    private var held:(words:String,at:Date)?
    private var wake=WakeWord()
    private var speech:PilotSpeech?
    private var task:Task<Void,Never>?
    private var lull:Task<Void,Never>?
    private var take=0
    private static var now:TimeInterval{ProcessInfo.processInfo.systemUptime}

    func attach(_ session:RemoteSession,_ ear:PhoneEar){
        self.session=session;self.ear=ear
        sync()
    }
    func setFront(_ value:Bool){
        front=value
        sync()
    }
    /// Called when anything that decides who holds the mic, or where words go, changes.
    func sync(){
        if let asked=Asked.waiting,session != nil{
            Asked.waiting=nil
            if -asked.at.timeIntervalSinceNow<30{
                if asked.here{session?.pick(.thisPhone)}
                if asked.words.isEmpty{
                    once=true
                    wake.attend(at:Self.now)
                    if speech != nil{state = .awake}
                    rest()
                }else{held=(asked.words,asked.at);expire()}
            }
        }
        flush()
        guard let session,let ear else{return}
        // Behind other apps it goes on with the switch on, or while an agent here is being talked to.
        let allowed=front || ((on || ear.heardByMac) && speech != nil)
        if (on || once) && allowed && !session.listening && ear.state != .starting && ear.state != .listening{
            if speech==nil,!blocked{start()}
        }else{stop(keep:on)}
    }
    /// The mic is open and stays open when the owner leaves the app.
    var keepsAway:Bool{on && speech != nil}
    private var blocked:Bool{if case .blocked=state{return true};return false}

    private func start(){
        take+=1
        let id=take
        state = .starting
        #if targetEnvironment(simulator)
        if scripted(id){return}
        #endif
        let speech=PilotSpeech(result:{[weak self] segment,final,text,_ in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.take==id else{return}
                self.hear(text,final:final,id:500_000_000+id*1_000_000+Int(segment))
            }
        },state:{[weak self] name in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.take==id,name=="Listening" else{return}
                self.open()
            }
        },glance:{[weak self] words in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.take==id else{return}
                self.glance(words)
            }
        })
        self.speech=speech
        task=Task{[weak self] in
            var failure:Error?
            do{
                try await VoiceSetup.prepare(live:true){}
                let audio=AVAudioSession.sharedInstance()
                try audio.listenBesideOthers()
                try await speech.run(prepared:true)
            }catch{ failure=error }
            guard let self,self.take==id,!(failure is CancellationError) else{return}
            NSLog("Pilot wake: %@",failure.map{"\($0)"} ?? "ended")
            // The mic dropped by itself: a conversation carries on when it is back.
            self.stop(keep:true)
            if let issue=failure as? SpeechIssue,issue.needsSetup{
                self.state = .blocked(issue.localizedDescription)
                return
            }
            // A call or another app took the mic for a moment: try again.
            try? await Task.sleep(for:.seconds(2))
            self.sync()
        }
    }
    /// The mic is open. Siri's wait for the words starts now, not when it was asked.
    private func open(){
        if once{wake.attend(at:Self.now)}
        state=wake.phase == .waiting ? .waiting:.awake
        rest()
    }
    #if targetEnvironment(simulator)
    /// The simulator has no recognizer. With `PilotWakeScript` set, sentences written to the
    /// `PilotWakeSay` default go through the wake rules word by word. Typed text, not speech.
    private func scripted(_ id:Int)->Bool{
        guard UserDefaults.standard.bool(forKey:"PilotWakeScript") else{return false}
        speech=PilotSpeech(result:{_,_,_,_ in})
        open()
        task=Task{[weak self] in
            var segment=0
            var before=UserDefaults.standard.string(forKey:"PilotWakeSay") ?? ""
            while !Task.isCancelled{
                try? await Task.sleep(for:.seconds(1))
                guard let said=UserDefaults.standard.string(forKey:"PilotWakeSay"),!said.isEmpty,said != before else{continue}
                before=said
                segment+=1
                let words=said.split(separator:" ")
                for count in words.indices{
                    try? await Task.sleep(for:.milliseconds(380))
                    guard let self,self.take==id else{return}
                    // The rough ear runs one word ahead of the sure one.
                    if count+1<words.count{self.glance(words[...(count+1)].joined(separator:" "))}
                    self.hear(words[...count].joined(separator:" "),final:count==words.count-1,id:500_000_000+id*1_000_000+segment)
                }
            }
        }
        return true
    }
    #endif
    private func stop(keep:Bool=false){
        lull?.cancel();lull=nil
        if !keep{wake.sleep()}
        guard speech != nil else{return}
        take+=1
        speech?.stop();speech=nil
        task?.cancel();task=nil
        if !blocked{state = .off}
    }

    private func hear(_ text:String,final:Bool,id:Int){
        guard session != nil,ear != nil,!text.isEmpty,text.utf8.count<3900 else{return}
        let heard=wake.hear(text,final:final,at:Self.now,working:working)
        #if targetEnvironment(simulator)
        if final{NSLog("Pilot wake: a sentence was %@",heard == .nothing ? "not for Pilot":"\(heard)")}
        #endif
        if heard == .kill{
            halt();on=false
            note="Stopped. Mic off"
            return
        }
        guard heard != .nothing else{
            if wake.phase == .waiting,state == .awake{state = .waiting}
            return
        }
        if state != .awake{
            state = .awake;note=""
            UIImpactFeedbackGenerator(style:.medium).impactOccurred()
        }
        rest()
        guard case .words(let words)=heard else{return}
        send(words,final:final,id:id)
        if final{once=false}
    }
    private var halted=0.0
    private func halt(){
        lull?.cancel();once=false;held=nil
        if speech != nil{state = .waiting}
        note="Stopped"
        // A bare "pilot stop" is heard once rough and once sure.
        guard Self.now-halted>3,let session,let ear else{return}
        halted=Self.now
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        if ear.heardByMac{NotificationCenter.default.post(name:.handsStop,object:nil)}
        else{session.speechResult("stop",final:true)}
    }
    /// A job here or on the Mac that can still be talked to.
    private var working:Bool{ear?.heardByMac==true || session?.status?.processing==true}
    /// Back to waiting once the talking stops.
    private func rest(){
        lull?.cancel()
        guard let until=wake.deadline,speech != nil else{return}
        lull=Task{[weak self] in
            try? await Task.sleep(for:.seconds(max(0,until-Self.now)+0.2))
            guard !Task.isCancelled,let self,self.wake.lapsed(Self.now) else{return}
            // A job still running can be steered, so the quiet is not the end.
            if self.working{self.wake.stay(at:Self.now);self.rest();return}
            self.wake.sleep();self.once=false
            if self.state == .awake{self.state = .waiting}
            self.sync()
        }
    }

    /// The early guess never wakes Pilot. Only a phone to Mac request uses it.
    private func glance(_ text:String){
        guard let session,let ear,!ear.heardByMac,session.canDirect,
              let asked=wake.glance(text) else{return}
        session.speechGlance(asked)
    }

    private func send(_ words:String,final:Bool,id:Int){
        guard let session,let ear else{return}
        if ear.heardByMac{
            // Stop does not wait for a model to read it.
            if final,Self.halts(words){NotificationCenter.default.post(name:.handsStop,object:nil)}
            NotificationCenter.default.post(name:.handsHeard,object:nil,
                userInfo:["id":id,"text":String(words.prefix(2000)),"final":final])
        }else if session.canDirect{
            session.speechResult(words,final:final)
        }else if final{
            held=(words,Date())
            note="Waiting for your Mac"
            expire()
        }
    }
    /// The wake rules already know the halting words: a job in progress hears them unnamed.
    private static func halts(_ words:String)->Bool{
        var probe=WakeWord()
        return WakeWord.request(after:words)==nil && probe.hear(words,final:true,at:0,working:true) != .nothing
    }
    /// Nothing else may change, so the half minute is timed too.
    private func expire(){
        Task{[weak self] in
            try? await Task.sleep(for:.seconds(31))
            self?.flush()
        }
    }
    private func flush(){
        guard let waiting=held,let session,let ear else{return}
        if -waiting.at.timeIntervalSinceNow>30{
            held=nil;note="That request timed out. Say it again."
            return
        }
        guard ear.heardByMac || session.canDirect else{
            note="Waiting for your Mac"
            return
        }
        held=nil;note=""
        NSLog("Pilot wake: the held request went on")
        send(waiting.words,final:true,id:900_000_000+Int(waiting.at.timeIntervalSince1970)%1_000_000)
    }

    var line:String{
        if !note.isEmpty{return note}
        switch state{
        case .off:return on ? "Hey Pilot is paused":"Hey Pilot"
        case .starting:return "Starting the mic"
        case .waiting:return "Say “Hey Pilot”"
        case .awake:return "Listening"
        case .blocked(let why):return why
        }
    }
}

struct HandsFreeSwitch:View{
    @ObservedObject var free:HandsFree
    var body:some View{
        Toggle(isOn:$free.on){
            Label(free.line,systemImage:free.state == .awake ? "waveform":free.state == .waiting ? "ear":"ear.badge.waveform")
                .font(.footnote.weight(.semibold)).lineLimit(2)
                .foregroundStyle(free.state == .awake ? Ink.petal:free.state == .off ? Ink.muted:Ink.sky)
        }.tint(Ink.sky).padding(.horizontal,19).padding(.vertical,4).frame(minHeight:36)
            .background(Ink.paper).accessibilityIdentifier("pilot.handsfree")
    }
}
