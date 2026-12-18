import SwiftUI
import AVFoundation
import Foundation
import UIKit
import Speech

@MainActor final class RemoteSession:ObservableObject{
    enum Phase:Equatable{case ready,connecting(String),linked(String),disconnected(String)}
    @Published private(set) var phase:Phase = .ready
    @Published private(set) var status:RemoteStatus?
    private(set) var history=PhoneHistory()
    private(set) var artwork:[Int:RemotePicture]=[:]
    private var liveDrawing:RemotePicture?
    var drawing:RemotePicture?{
        if let draft=liveDrawing,(draft.turn==history.current || (listening && draft.turn==history.current+1)){return draft}
        return artwork[history.current]
    }
    private(set) var catalog:RemoteModels?
    @Published private(set) var recent:[Invitation]=[]
    @Published private(set) var invitations:[Invitation]=[]
    var devices:[Invitation]{
        invitations+recent.filter{card in !invitations.contains(where:{$0.address==card.address})}
    }
    func refreshDevices(){invitations=DeviceInbox.offers()}
    func prepared(_ card:Invitation)->Bool{invitations.contains{$0.id==card.id}}
    private var clock=TurnClock()
    private let runs=PhoneRunEvents(.shared)
    private func track(_ text:String)->UUID?{
        clock.start(text,after:history.current,numbered:status?.numbered==true)
    }
    func elapsed(_ turn:Int)->String?{
        guard let ms=clock.elapsed[turn] else{return nil}
        return RemoteAnswer.duration(ms)
    }
    @Published private(set) var response:Int?
    @Published private(set) var videoFPS=0
    struct Press:Identifiable{
        let id=UUID()
        let point:CGPoint
        let double:Bool
        let time=CACurrentMediaTime()
    }
    @Published private(set) var press:Press?
    @Published var lensMode:LensMode = .follow
    private(set) var lensEvent:ActionLens.Receipt?
    func toggleLens(){
        lensMode=lensMode == .follow ? .fit:.follow
    }
    @Published private(set) var viewing=TaskViewPolicy()
    @Published var detailsSheet=false
    private var viewTimeout:Task<Void,Never>?
    private var sceneActive=false
    var taskStage:TaskStage{
        let latest=history.entries.last(where:{$0.id==history.current})
        return TaskStage.read(status,pending:clock.pending,latest:latest)
    }
    /// The finished turn's words, when they fit on the main screen.
    var shortAnswer:String?{
        guard let item=history.entries.last(where:{$0.id==history.current}) else{return nil}
        let text=item.text.trimmingCharacters(in:.whitespacesAndNewlines)
        return text.isEmpty || text.count>240 ? nil:text
    }
    func setSceneActive(_ active:Bool){
        sceneActive=active
        if !active{closeView(manual:false)}
    }
    private func startView(explicit:Bool=false){
        var saved=current?.durable==true
        #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
        // The stand-in Mac in phone/Tests cannot make a saved pairing.
        if current?.name=="Gesture test"{saved=true}
        #endif
        guard sceneActive, online,let status, status.tasksOnly,status.viewHold==nil,
              viewing.request(status.viewState,paired:status.pairing == .saved && saved,explicit:explicit) else{return}
        viewTimeout?.cancel()
        channel?.send(.view,Data([RemoteViewRequest.start.rawValue]))
        let screenID=serial
        viewTimeout=Task{[weak self] in
            do{try await Task.sleep(for:.seconds(6))}catch{return}
            guard let self,serial==screenID,viewing.waitingForFrame else{return}
            closeView(manual:true)
            flash("The Mac didn’t start sharing. Tap View Mac to retry.")
        }
    }
    private func closeView(manual:Bool){
        viewTimeout?.cancel();viewTimeout=nil
        let wasSharing=viewing.close(manual:manual)
        if online && (wasSharing || status?.viewState == .starting || status?.viewState == .live){
            channel?.send(.view,Data([RemoteViewRequest.finish.rawValue]))
        }
        press=nil;typeSheet=false;expanded=false
        quiet()
        video.setActive(false);lastFrame=0;lensEvent=nil
    }
    private func quiet(){sound=false;speaker.stop()}
    func toggleSound(){
        guard online else{return}
        sound.toggle()
        channel?.send(.view,Data([(sound ? RemoteViewRequest.soundOn:.soundOff).rawValue]))
        if !sound{speaker.stop()}
        else if UserDefaults.standard.bool(forKey:"PilotHandsFree"){flash("Sound stays off while Hey Pilot is on")}
        else{flash("Playing the computer\u{2019}s sound")}
    }
    /// Never into an open microphone: a video on the computer could give Pilot orders.
    private func play(_ bytes:Data){
        guard sound,sceneActive,!listening,!UserDefaults.standard.bool(forKey:"PilotHandsFree") else{speaker.stop();return}
        speaker.play(bytes)
    }
    /// What asks are for: the connected Mac, or this iPhone through it.
    enum Target:String{case mac, thisPhone}
    @Published private(set) var target=Target(rawValue:UserDefaults.standard.string(forKey:"pilot.target") ?? "") ?? .mac
    /// Listening from behind another app: what is said then is meant for this iPhone.
    @Published private(set) var away=false
    var onPhone:Bool{target == .thisPhone || (away && status?.phoneTarget==true)}
    func goAway(){
        away=true
        if target == .mac && PhoneControlState.offers(status?.phoneControl){turnOnPhoneControl()}
    }
    func comeBack(){away=false}
    func pick(_ next:Target){
        guard next != target else{return}
        target=next
        UserDefaults.standard.set(next.rawValue,forKey:"pilot.target")
        if next == .thisPhone{
            closeView(manual:false)
            // Choosing it is the whole step: control starts too.
            if PhoneControlState.offers(status?.phoneControl){turnOnPhoneControl()}
        }
    }
    /// With My iPhone picked, an older Mac would do the ask on itself, so it is not sent.
    private var targetRefused:Bool{
        guard onPhone,status?.phoneTarget != true else{return false}
        flash("Update Pilot on your Mac to control this iPhone.")
        return true
    }
    func turnOnPhoneControl(){
        guard online else{return}
        channel?.send(.request,Data(PhoneControlState.turnOnWords.utf8))
    }
    func wholeScreen(){
        guard online else{return}
        channel?.send(.view,Data([RemoteViewRequest.whole.rawValue]))
    }
    func preview(_ command:RemoteViewRequest){
        guard online,let state=status?.viewState else{return}
        switch command{
        case .start:startView(explicit:true)
        case .finish:closeView(manual:true)
        case .whole:wholeScreen()
        case .soundOn,.soundOff:toggleSound()
        case .settings:
            if let hold=status?.viewHold{flash(hold.instruction);return}
            guard state == .permission || state == .setup || (state == .preview && status?.controlSetup==true) else{return}
            channel?.send(.view,Data([command.rawValue]))
            flash(state == .permission ? "On your Mac, turn on Screen Recording for Pilot.":state == .preview ? "On your Mac, turn on Accessibility for Pilot.":"Choose Access in Pilot on the Mac, then save it.")
        }
    }
    enum Voice:Equatable{
        case off,starting,installing,listening,finishing
        var title:String{
            switch self{
            case .off:return "Speak to Pilot"
            case .starting:return "Starting microphone"
            case .installing:return "Getting English speech"
            case .listening:return "Listening"
            case .finishing:return "Finishing up"
            }
        }
    }
    @Published private(set) var voice=Voice.off
    var listening:Bool{voice != .off}
    @Published private(set) var level:CGFloat=0
    @Published private(set) var caption=""
    @Published private(set) var notice=""
    @Published var scanning=false
    @Published var codeEntry=false
    @Published var compose=""
    @Published var typeSheet=false
    @Published var modelSheet=false
    @Published var expanded=false
    @Published private(set) var sound=false
    private let speaker=SoundPlayer()
    private(set) var video=RemoteDisplay()
    private let known=RecentMacs()
    private var restore:Invitation?
    private var proposal:Invitation?
    private var renewalAsked=false
    private var restoring:Task<Void,Never>?
    private(set) var attempt=0
    private var initial=true
    private var verifyOnJoin=false
    private var conversation:UUID?
    init(){recent=known.cards;refreshDevices()}
    private var serial=UUID()
    private var channel:PilotLink?
    private var lastFrame:UInt64=0
    private var frameCount=0
    private var sampleTime=CACurrentMediaTime()
    private var hear:PilotSpeech?
    private var speechTask:Task<Void,Never>?
    private var voiceID=UUID()
    private var heartbeat:Task<Void,Never>?
    private var pingNumber:UInt64=0
    private var pingTime:ContinuousClock.Instant?
    private var clearNotice:Task<Void,Never>?
    private(set) var current:Invitation?
    var online:Bool{if case .linked=phase{return true};return false}
    var canDirect:Bool{online && status?.canDirect==true}
    var hasPicture:Bool{online && status?.media==true && lastFrame>0}
    var canControl:Bool{hasPicture && status?.canControl==true}
    func flash(_ text:String){
        notice=text;clearNotice?.cancel()
        clearNotice=Task{[weak self] in
            try? await Task.sleep(for:.seconds(4))
            if !Task.isCancelled{self?.notice=""}
        }
    }
    @discardableResult func enterCode(_ text:String)->Bool{
        if let code=Invitation.digits(text){
            known.prune();recent=known.cards
            let imported=DeviceInbox.find(code)
            let choices=recent.filter{$0.number==code}
            guard let ticket=imported ?? (choices.count==1 ? choices.first:nil) else{return false}
            codeEntry=false;connect(ticket);return true
        }
        guard let card=Invitation.decode(text) else{return false}
        codeEntry=false;connect(card);return true
    }
    func useCode(_ text:String){
        scanning=false
        guard let card=Invitation.decode(text) else{flash("That code expired. Open a new code on your Mac.");return}
        connect(card)
    }
    /// The Mac in use cannot reach this iPhone, so another one is asked to.
    private var turnOnAfterConnect=false
    func controlThrough(_ card:Invitation){
        connect(card)
        turnOnAfterConnect=true
    }
    func turnOnIfWaiting(){
        guard turnOnAfterConnect,online,status?.phoneTarget==true else{return}
        turnOnAfterConnect=false
        if PhoneControlState.offers(status?.phoneControl){turnOnPhoneControl()}
    }
    func connect(_ card:Invitation){
        turnOnAfterConnect=false
        restore=nil
        reset()
        attempt=0
        open(card)
    }
    private func open(_ card:Invitation){
        guard card.validDestination else{return}
        renewalAsked=false;proposal=nil
        let stamp=UUID();serial=stamp
        current=card;phase = .connecting(card.name)
        let link=PilotLink.phone(card)
        channel=link
        self.video=RemoteDisplay()
        let video=self.video
        link.start(state:{ [weak self] change in
            Task{@MainActor in
                guard let self,self.serial==stamp else{return}
                switch change{
                case .connecting:break
                case .online:self.join()
                case .closed:self.lost(card)
                }
            }
        },receive:{ [weak self,weak link] kind,bytes in
            if kind == .frame{
                guard let packet=VideoPacket.read(bytes),let link else{return}
                let state=video.accept(packet)
                var receipt=Data()
                receipt.pilotAppend(packet.sequence)
                if state != .submitted{receipt.append(0)}
                link.send(.credit,receipt)
                if state == .missing{link.send(.refresh)}
                guard state == .submitted else{return}
                Task{@MainActor in
                    guard let self,self.serial==stamp else{return}
                    self.submitted(packet.sequence)
                }
                return
            }
            Task{@MainActor in
                guard let self,self.serial==stamp else{return}
                self.received(kind,bytes)
            }
        })
    }
    private func lost(_ offered:Invitation){
        runs.lost()
        let target=proposal ?? current ?? offered
        verifyOnJoin = verifyOnJoin || clock.pending || status?.processing==true
        reset(keeping:target.durable)
        guard target.durable else{phase = .disconnected("Can’t reach \(target.name). Check Tailscale or enter the device code again.");return}
        // Only restore transport. Interrupted commands, speech, and gestures
        // stay interrupted. Keep an unsent draft for this same paired Mac.
        let delay=[180,360,740,1600,3200,5000,8000,12000]
        let ms=delay[min(attempt,delay.count-1)]
        attempt=min(attempt+1,delay.count)
        let generation=serial
        phase = .connecting(target.name)
        restore=target
        restoring=Task{[weak self] in
            try? await Task.sleep(for:.milliseconds(ms))
            guard !Task.isCancelled,let self,self.serial==generation else{return}
            self.restore=nil
            self.open(target)
        }
    }
    func retryNow(){
        guard !online,let device=restore ?? current,device.durable else{return}
        reset(keeping:true);restore=nil;attempt=0;open(device)
    }
    private func join(){
        channel?.send(.join,Data("pilot/1".utf8))
        heartbeat=Task{[weak self] in
            while !Task.isCancelled{
                self?.ping()
                try? await Task.sleep(for:.seconds(2))
            }
        }
    }
    private func ping(){
        pingNumber &+= 1
        pingTime = .now
        var payload=Data();payload.pilotAppend(pingNumber)
        channel?.send(.ping,payload)
    }
    private func received(_ kind:LinkPacket,_ bytes:Data){
        switch kind{
        case .status:
            guard var value=try? JSONDecoder().decode(RemoteStatus.self,from:bytes),
                  let current,value.aspect.isFinite,(0.1...10).contains(value.aspect) else{return}
            var plan=viewing
            switch plan.received(value.viewState,active:sceneActive){
            case .maskAndClose:
                // Retain task acknowledgements even if a frame arrived late.
                if status?.tasksOnly != true{channel?.send(.view,Data([RemoteViewRequest.finish.rawValue]))}
                value.media=false;value.canControl=false;value.tasksOnly=true
                value.focus=nil;value.marks=nil;value.viewState=nil
            case .failed:
                flash("Live view ended. Tap View Mac to try again.")
            case .present:break
            }
            if plan != viewing{viewing=plan}
            if !plan.waitingForFrame{viewTimeout?.cancel();viewTimeout=nil}
            let changed=status?.media != value.media
            if let prior=conversation,prior != value.conversation{
                history=PhoneHistory();clock=TurnClock();artwork=[:];liveDrawing=nil
            }
            conversation=value.conversation
            history.receive(turn:value.turn,answer:value.completed,pending:value.processing==true ? value.prompt:nil)
            if let fresh=value.picture,fresh.valid{
                if fresh.draft && ((fresh.turn==history.current+1 && listening) || (fresh.turn==history.current && value.processing==true)){liveDrawing=fresh}
                else if !fresh.draft && fresh.turn==history.current{artwork[fresh.turn]=fresh;liveDrawing=nil}
            }
            if let live=liveDrawing{
                let next=live.turn==history.current+1 && listening
                let active=live.turn==history.current && value.processing==true && value.completed?.id != history.current
                if !next && !active{liveDrawing=nil}
            }
            if artwork.count>12{artwork=artwork.filter{$0.key>history.current-12}}
            clock.receive(turn:history.current,question:value.prompt,ticket:value.ticket,answer:value.completed)
            runs.status(value)
            if let fresh=value.catalog{catalog=fresh}
            if catalog?.items.map(\.id) != value.models{catalog=nil}
            if changed || !value.media{lensEvent=nil}
            if value.tasksOnly && status?.tasksOnly==false{
                press=nil;typeSheet=false;expanded=false
                if lensMode == .manual{lensMode = .follow}
            }
            if value.media,let cue=value.focus,cue.valid,cue.id != lensEvent?.cue.id {
                lensEvent = .init(cue:cue,time:CACurrentMediaTime(),previous:lensEvent)
                #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
                if trialStart>0{recordTrial("cue "+cue.kind.rawValue)}
                #endif
            }
            status=value
            turnOnIfWaiting()
            if !value.canDirect && listening{endVoice()}
            if !online{
                attempt=0;restore=nil
                phase = .linked(current.name)
                if verifyOnJoin{
                    if value.completed==nil && value.processing != true{
                        flash("Reconnected. Check your last task before repeating it.")
                    }
                    verifyOnJoin=false
                }
                known.note(current);recent=known.cards
                DeviceInbox.consumed(current);refreshDevices()
                UIImpactFeedbackGenerator(style:.soft).impactOccurred()
            }
            if value.tasksOnly{
                switch value.pairing{
                case .available where !renewalAsked && !current.durable:
                    renewalAsked=true
                    channel?.send(.remember)
                case .saved:
                    if let ticket=proposal{
                        self.current=ticket
                        proposal=nil;recent=known.cards
                        UIAccessibility.post(notification:.announcement,argument:ticket.name+" paired")
                    }
                case .unavailable where renewalAsked:
                    if let proposal{known.forget(proposal);known.note(current);recent=known.cards;self.proposal=nil}
                    renewalAsked=false
                    flash("Connected for now. Couldn’t save this Mac.")
                default:break
                }
            }
            if changed{
                lastFrame=0;videoFPS=0;frameCount=0;sampleTime=CACurrentMediaTime()
                video.setActive(value.media)
                if value.media{channel?.send(.refresh)}
            }
            #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
            proofStatus()
            #endif
        case .provision:
            guard online,status?.tasksOnly==true,renewalAsked,proposal==nil,
                  let current,let replacement=try? JSONDecoder().decode(Invitation.self,from:bytes),
                  replacement.replaces(current) else{return}
            guard known.note(replacement) else{
                channel?.send(.stored)
                return
            }
            proposal=replacement
            channel?.send(.stored,Data(replacement.id.utf8))
        case .pong:
            if bytes.count==8,let tick=bytes.pilotRead(UInt64.self,0),tick==pingNumber,let pingTime{
                let delta=pingTime.duration(to:.now).components
                response=Int(delta.seconds*1000+delta.attoseconds/1_000_000_000_000_000)
                self.pingTime=nil
            }
        case .sound:play(bytes)
        case .disconnect:
            if let current,!current.durable{known.forget(current);recent=known.cards}
            known.clearSelection();restore=nil;reset()
            phase = .disconnected("The Mac ended this session.")
        default:break
        }
    }
    private func submitted(_ seq:UInt64){
        guard sceneActive,status?.media==true else{return}
        if viewing.waitingForFrame{viewing.firstFrame();viewTimeout?.cancel();viewTimeout=nil}
        let now=CACurrentMediaTime()
        let first=lastFrame==0
        lastFrame=seq;frameCount+=1
        if first{runs.frame();objectWillChange.send()}
        let elapsed=now-sampleTime
        if elapsed>=1{videoFPS=Int((Double(frameCount)/elapsed).rounded());sampleTime=now;frameCount=0}
        #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
        proofFrame(seq)
        #endif
    }
    func disconnect(reason:String?=nil){
        known.clearSelection()
        if current?.durable==true{channel?.send(.release)}
        restore=nil
        reset()
        if let reason{phase = .disconnected(reason)}
    }
    private func reset(keeping:Bool=false){
        if !keeping{runs.forget()}
        viewTimeout?.cancel();viewTimeout=nil
        viewing.reset(keeping:keeping);detailsSheet=false
        liveDrawing=nil; if !keeping{artwork=[:]}
        restoring?.cancel();restoring=nil
        serial=UUID();endVoice()
        renewalAsked=false;proposal=nil
        heartbeat?.cancel();heartbeat=nil;pingTime=nil
        channel?.send(.disconnect);channel?.close();channel=nil
        if !keeping{history=PhoneHistory();clock=TurnClock();conversation=nil;compose="";verifyOnJoin=false}
        catalog=nil;press=nil;notice="";clearNotice?.cancel()
        video.setActive(false);status=nil;current=nil;response=nil
        lensEvent=nil
        if lensMode == .manual{lensMode = .follow}
        quiet();typeSheet=false;modelSheet=false;expanded=false;lastFrame=0;videoFPS=0
        phase = .ready
    }
    func pause(){
        setSceneActive(false)
        if let target=proposal ?? current,online || target.durable{
            restore=target
            verifyOnJoin = verifyOnJoin || clock.pending || status?.processing==true
        }
        endVoice()
        if channel != nil || restoring != nil{reset(keeping:restore?.durable==true)}
    }
    func foreground(){
        checkVoicePermission()
        refreshDevices()
        guard !online,channel==nil,restoring==nil else{return}
        known.reload();known.prune();recent=known.cards
        if initial{
            initial=false
            #if !PILOT_REMOTE_PROOF || !targetEnvironment(simulator)
            if restore==nil,let selected=known.preferred,!invitations.contains(where:{$0.address==selected.address}){restore=selected}
            #endif
        }
        if let card=restore{
            restore=nil
            if recent.contains(where:{$0.id==card.id}){attempt=0;open(card)}
        }
    }
    func forget(_ card:Invitation){
        if prepared(card){DeviceInbox.consumed(card);refreshDevices();return}
        if restore?.id==card.id{restore=nil}
        if current?.id==card.id{
            if online && card.durable{channel?.send(.forget)}
            disconnect()
        }
        if !known.forget(card){flash("Couldn’t remove this Mac. Unlock your phone and try again.")}
        recent=known.cards
    }
    func resume(){
        guard online,status?.canResume==true else{return}
        channel?.send(.resume)
    }
    func stop(){
        guard online else{return}
        runs.stop()
        endVoice()
        closeView(manual:false)
        channel?.send(.stop)
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        // Seen as well as felt: often there is nothing on screen for it to change.
        flash("Stopped")
        UIAccessibility.post(notification:.announcement,argument:"Stop requested")
    }
    func connectProvider(){
        guard canDirect,status?.provider != .connecting else{return}
        channel?.send(.request,Data("Use ChatGPT".utf8))
    }
    var recentAsks:[String]{
        var seen=Set<String>()
        return Array(history.entries.reversed().map(\.question).filter{seen.insert($0.lowercased()).inserted}.prefix(3))
    }
    func askAgain(_ ask:String){compose=ask;submit()}

    func submit(){
        let raw=compose.trimmingCharacters(in:.whitespacesAndNewlines)
        guard canDirect,!raw.isEmpty else{return}
        guard raw.utf8.count<=4000 else{flash("Shorten the message and try again.");return}
        if let phone=PhoneRoute.choice(in:raw){pick(phone ? .thisPhone:.mac)}
        if targetRefused{return}
        if !onPhone{startView()}
        objectWillChange.send()
        let ticket=track(raw)
        runs.input(raw,ticket:ticket,voice:false,final:true,build:status?.macBuild)
        if let ticket{
            channel?.send(.instruction,json:RemoteInstruction(ticket:ticket,text:raw,phone:onPhone ? true:nil))
        }else{channel?.send(.request,Data((onPhone ? "on my phone, "+raw:raw).utf8))}
        compose=""
        UIImpactFeedbackGenerator(style:.light).impactOccurred()
    }
    func respond(_ action:ReplyAction){
        guard canDirect,let status,!status.reply.isEmpty,
              (action == .save ? status.canSave:status.canShorten) else{return}
        channel?.send(.reply,json:ReplyRequest(action,text:status.reply))
    }
    func setModel(_ id:String){
        guard canDirect,id.isEmpty || status?.models.contains(id)==true else{return}
        channel?.send(.model,Data(id.utf8))
    }
    func choose(_ pick:RemotePick){
        guard canDirect,let menu=catalog,menu.valid(pick),menu.selection != pick else{return}
        channel?.send(.model,json:pick)
    }
    func sendText(_ text:String){
        guard canControl,!text.isEmpty,text.utf8.count<=4000 else{return}
        channel?.send(.text,Data(text.utf8))
    }
    func tap(_ p:CGPoint,count:Int=1,act:RemotePoint.Act?=nil){
        let point=RemotePoint(x:p.x,y:p.y,count:count,frame:lastFrame,act:act)
        guard canControl,point.valid else{return}
        channel?.send(.point,json:point)
        // A drag is one gesture: no ripple or buzz for each step of it.
        if act == .down || act == .drag{return}
        if act != .up{press=Press(point:p,double:count==2 || act == .second)}
        UIImpactFeedbackGenerator(style:act == .menu ? .medium:.light).impactOccurred()
    }
    func scroll(_ distance:Int){
        guard canControl,distance != 0 else{return}
        channel?.send(.scroll,json:max(-16,min(16,distance)))
    }
    func speechResult(_ text:String,final:Bool){
        guard canDirect,!text.isEmpty,text.utf8.count<3900 else{return}
        if final,let phone=PhoneRoute.choice(in:text){
            if !phone{away=false}
            pick(phone ? .thisPhone:.mac)
        }
        if targetRefused{caption="";return}
        if caption.isEmpty && !onPhone{startView()}
        caption=final ? "":text
        let ticket=final ? track(text):nil
        runs.input(text,ticket:ticket,voice:true,final:final,build:status?.macBuild)
        channel?.send(.speech,json:RemoteSpeech(text:text,final:final,ticket:ticket,phone:onPhone ? true:nil))
    }
    /// Rough words a moment ahead of the sure ones. They show at once and let
    /// the Mac ring what is being named. The sure words replace them.
    func speechGlance(_ text:String){
        guard canDirect,!text.isEmpty,text.utf8.count<3900 else{return}
        if caption.isEmpty && !onPhone{startView()}
        caption=text
        guard status?.quickEar==true,!onPhone || status?.phoneTarget==true else{return}
        channel?.send(.speech,json:RemoteSpeech(text:text,final:false,quick:true,phone:onPhone ? true:nil))
    }
    enum VoiceHelp:Equatable{
        case microphone,restricted,assets,device,interrupted,tooLong
        var text:String{
            switch self{
            case .microphone:return "Turn on Microphone for Pilot Remote."
            case .restricted:return "Microphone access is managed on this iPhone. You can type here."
            case .assets:return "English speech is unavailable. Check your connection and try again."
            case .device:return "I couldn’t start the microphone. Check your audio input and try again."
            case .interrupted:return "I missed part of that. Please repeat the last instruction."
            case .tooLong:return "That instruction was too long. Please split it into two."
            }
        }
    }
    @Published var voiceHelp:VoiceHelp?
    func checkVoicePermission(){
        if voiceHelp == .microphone || voiceHelp == .restricted {
            switch AVCaptureDevice.authorizationStatus(for:.audio){
            case .authorized:voiceHelp=nil
            case .restricted:voiceHelp = .restricted
            default:voiceHelp = .microphone
            }
        }
    }
    func openVoiceSettings(){
        guard voiceHelp == .microphone,let link=URL(string:UIApplication.openSettingsURLString) else{return}
        UIApplication.shared.open(link)
    }
    func toggleVoice(){
        if voice == .listening{
            voice = .finishing
            hear?.stop()
            return
        }
        if listening{endVoice();return}
        guard canDirect else{return}
        voiceHelp=nil
        let id=UUID();voiceID=id;voice = .starting
        runs.startSpeech(build:status?.macBuild)
        // Delivery and teardown share a serial queue. A final must not
        // be overtaken by the next hypothesis or mic shutdown.
        let speech=PilotSpeech(result:{[weak self] _,final,text,_ in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.voiceID==id,self.listening,!text.isEmpty,text.utf8.count<3900 else{return}
                self.speechResult(text,final:final)
            }
        },level:{[weak self] amount in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.voiceID==id else{return}
                self.level=CGFloat(amount)
            }
        },state:{[weak self] name in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.voiceID==id,self.voice == .starting,name=="Listening" else{return}
                self.voice = .listening
            }
        },glance:{[weak self] words in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.voiceID==id,self.listening else{return}
                self.speechGlance(words)
            }
        })
        hear=speech
        speechTask=Task{[weak self] in
            do{
                try await VoiceSetup.prepare(live:true){[weak self] in
                    await MainActor.run { [weak self] in
                        guard let self,self.voiceID==id else{return}
                        self.voice = .installing
                    }
                }
                guard let self,self.voiceID==id else{return}
                self.voice = .starting
                let session=AVAudioSession.sharedInstance()
                try session.listenBesideOthers()
                try await speech.run(prepared:true)
            }catch{
                if let self,self.voiceID==id,!(error is CancellationError){
                    self.runs.endVoice(error:error.localizedDescription)
                    switch error{
                    case SpeechIssue.permission:
                        self.voiceHelp = AVCaptureDevice.authorizationStatus(for:.audio) == .restricted ? .restricted:.microphone
                    case SpeechIssue.unavailable:self.voiceHelp = .assets
                    case SpeechIssue.interrupted,SpeechIssue.unfinished:self.voiceHelp = .interrupted
                    case SpeechIssue.tooLong:self.voiceHelp = .tooLong
                    default:self.voiceHelp = self.voice == .installing ? .assets:.device
                    }
                }
            }
            DispatchQueue.main.async{[weak self] in
                if self?.voiceID==id{self?.endVoice()}
            }
        }
    }
    func endVoice(){
        runs.endVoice()
        voiceID=UUID();hear?.stop();hear=nil;speechTask?.cancel();speechTask=nil
        if listening{try? AVAudioSession.sharedInstance().setActive(false,options:.notifyOthersOnDeactivation)}
        voice = .off;caption="";level=0;liveDrawing=nil
    }
    #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
    var proofKeychainStatus:Int32?{known.testWriteStatus}
    func proofDrop(){channel?.close()}
    func proofRestore()->Bool{
        guard let selected=known.preferred else{return false}
        restore=selected
        foreground()
        return true
    }
    var observed=[String](),hasDriven=false,trialStart=0.0,trialFrames=0,priorReply="",proofMode=""
    var trialNumber:String?
    var proofPoints=[[Double]](),trialEvents=[[String:Any]]()
    var trialLog:FileHandle?
    #endif
}
