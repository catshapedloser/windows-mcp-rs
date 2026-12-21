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
    @Published var hubSheet=false
    @Published private(set) var lastQuickAck:RemoteQuickAck?
    @Published private(set) var lastHandoffAck:RemoteHandoffAck?
    @Published var quietVoiceMode=UserDefaults.standard.bool(forKey:"PilotQuietMode"){
        didSet{UserDefaults.standard.set(quietVoiceMode,forKey:"PilotQuietMode")}
    }
    private let quickSequencer=RemoteQuickSequencer(deviceID:"iphone-duo")
    private let voicePacing=VoicePacingArbiter()
    private var lastVoiceCommandMs:UInt64=0
    private var lastAnnouncedAutopsyHeadline=""
    private var lastAnnouncedDigestID=""
    private var fleetHealDebounce = FleetAutoHealManager()
    private var pillObservers:[NSObjectProtocol]=[]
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
    init(){
        recent=known.cards
        refreshDevices()
        installQuickActionObservers()
    }
    private func installQuickActionObservers(){
        let nc=NotificationCenter.default
        pillObservers.append(nc.addObserver(forName:.handsStop,object:nil,queue:.main){[weak self] _ in
            Task{@MainActor in self?.stop()}
        })
        pillObservers.append(nc.addObserver(forName:.handsPause,object:nil,queue:.main){[weak self] _ in
            Task{@MainActor in self?.sendQuickCommand(.pause)}
        })
        pillObservers.append(nc.addObserver(forName:.handsResume,object:nil,queue:.main){[weak self] _ in
            Task{@MainActor in self?.sendQuickCommand(.resume)}
        })
        pillObservers.append(nc.addObserver(forName:.handsUndo,object:nil,queue:.main){[weak self] _ in
            Task{@MainActor in self?.sendQuickCommand(.undo)}
        })
        pillObservers.append(nc.addObserver(forName:.handsAnswer,object:nil,queue:.main){[weak self] note in
            let go=note.userInfo?["go"] as? Bool ?? false
            let holdID=note.userInfo?["hold_id"] as? UInt64
            Task{@MainActor in
                guard let self,self.online else{return}
                if go{self.confirmActiveCountdown(holdID:holdID)}
                else{self.sendQuickCommand(.pause)}
            }
        })
    }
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
        // An unusable card must not tear down the Mac in use or fail without a word.
        guard card.validDestination else{flash(Invitation.unusable(card.name));return}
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
            if let epoch=value.sessionEpoch,epoch>0{quickSequencer.syncEpoch(epoch)}
            syncMirrors(value,from:current.name)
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
        case .quickAck:
            if let ack=try? JSONDecoder().decode(RemoteQuickAck.self,from:bytes){
                lastQuickAck=ack
                if !ack.ok{
                    flash("Action skipped: \(ack.status.replacingOccurrences(of:"_",with:" "))")
                }else if ack.status=="undo_queued"{
                    flash("Undo sent")
                }else if ack.status=="countdown_confirmed"{
                    flash("Confirmed")
                }else if ack.status=="local_model_selected"{
                    flash("Local model updated")
                }else if ack.status=="recipe_launched"{
                    flash("Pinned recipe started")
                }else if ack.status=="session_handoff_queued"{
                    flash("Continuing session on target device")
                }else if ack.status=="fleet_reconnect_queued"{
                    flash("Fleet reconnect started")
                }else if ack.status=="reconnect_debounced"{
                    flash("Wait 2s before reconnecting again")
                }
            }
        case .handoffAck:
            if let ack=try? JSONDecoder().decode(RemoteHandoffAck.self,from:bytes){
                lastHandoffAck=ack
                if ack.ok{
                    if ack.kind=="launch_goal"{
                        flash("Mac goal started")
                        if let name=current?.name{
                            HandsPill.shared.updateFromRemote(HandsAttributes.ContentState(
                                phase:.working,
                                line:"Goal started from \(ack.mirrorJSON?.contains("\"watch\"") == true ? "Watch" : "iPhone")",
                                source:name
                            ))
                        }
                    }else if ack.kind=="link"{
                        flash("Link sent to Mac clipboard")
                    }else if ack.kind=="screenshot"{
                        flash("Image sent to Mac clipboard")
                    }else{
                        flash("Clipboard sent to Mac")
                    }
                }else if ack.status=="duplicate_suppressed" || ack.status=="echo_suppressed"{
                    flash("Already synced")
                }else if ack.status=="blocked_concealed_or_secret"{
                    flash("Blocked secret or concealed clipboard")
                }else if ack.status=="unsafe_url_scheme"{
                    flash("Blocked unsafe link")
                }else{
                    flash("Handoff skipped: \(ack.status.replacingOccurrences(of:"_",with:" "))")
                }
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
        viewing.reset(keeping:keeping);detailsSheet=false;hubSheet=false
        lastQuickAck=nil;lastHandoffAck=nil
        lastAnnouncedAutopsyHeadline=""
        if !keeping{quickSequencer.reset()}
        HandsPill.shared.updateFromRemote(nil)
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
        guard online else{return}
        if status?.sessionEpoch != nil{
            sendQuickCommand(.resume)
        }else if status?.canResume==true{
            channel?.send(.resume)
        }
    }
    func stop(){
        guard online else{return}
        runs.stop()
        endVoice()
        closeView(manual:false)
        // Emergency Stop pierces on BOTH UF-17 quick-command and legacy .stop at 0 ms.
        if let pkt=quickSequencer.build(.stop){
            channel?.send(.quickCommand,json:pkt)
        }
        channel?.send(.stop)
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        // Seen as well as felt: often there is nothing on screen for it to change.
        flash("Stopped")
        UIAccessibility.post(notification:.announcement,argument:"Stop requested")
    }
    func sendQuickCommand(_ action:RemoteQuickSequencer.Action){
        guard online else{return}
        guard let pkt=quickSequencer.build(action) else{return}
        if status?.sessionEpoch != nil || action == .stop{
            channel?.send(.quickCommand,json:pkt)
        }else{
            // Backward-compatible fallback for older Mac Companion builds without .quickCommand.
            switch action{
            case .stop:channel?.send(.stop)
            case .resume:channel?.send(.resume)
            case .pause:channel?.send(.stop)
            case .undo:channel?.send(.request,Data("undo last action".utf8))
            case .quickSteer(let text),.injectConstraint(let text):
                channel?.send(.request,Data(text.utf8))
            case .confirmCountdown:
                channel?.send(.resume)
            case .selectLocalModel:
                flash("Update Pilot on your Mac to switch local models.")
            case .launchRecipe:
                flash("Update Pilot on your Mac to run pinned recipes.")
            case .handoffSession:
                flash("Update Pilot on your Mac to continue sessions across devices.")
            case .reconnectFleetPeer:
                flash("Update Pilot on your Mac to reconnect fleet peers.")
            case .undoChangeItem,.undoAllChanges:
                flash("Update Pilot on your Mac for selective undo.")
            case .bargeIn:
                channel?.send(.stop)
            case .holdCommit:
                channel?.send(.stop)
            case .privacyWipe:
                flash("Update Pilot on your Mac to wipe session privacy state.")
            case .toggleZeroRetention:
                flash("Update Pilot on your Mac to toggle zero-retention mode.")
            case .selectModelRoute:
                flash("Update Pilot on your Mac to switch model routes.")
            case .setEffortTier:
                flash("Update Pilot on your Mac to change effort tier.")
            case .setStreamQuality:
                flash("Update Pilot on your Mac to change stream quality.")
            case .pauseScreenStream:
                closeView(manual:true)
            case .retryLastStep,.skipBlockedStep:
                flash("Update Pilot on your Mac for step recovery.")
            case .approveCommitGate:
                flash("Update Pilot on your Mac to confirm commit gates.")
            case .denyCommitGate:
                channel?.send(.stop)
            case .setLocalFirstMode:
                flash("Update Pilot on your Mac to toggle Local First mode.")
            }
        }
        UIImpactFeedbackGenerator(style:.light).impactOccurred()
    }
    func launchPinnedRecipe(_ recipe:RemotePinnedRecipe,slots:[String]=[]){
        guard online else{return}
        switch GoalRecipeGuard.prepareLaunch(recipe:recipe,slotInputs:slots){
        case .ready(let recipeID,_,let validated,let confirmAt,_):
            sendQuickCommand(.launchRecipe(recipeID:recipeID,slots:validated))
            flash(confirmAt != nil ? "Starting \(recipe.title) (with countdown)..." : "Running \(recipe.title)...")
        case .rejected(let why):
            flash("Recipe blocked: \(why.replacingOccurrences(of:"_",with:" "))")
        }
    }
    func continueSessionOn(targetNode:String){
        guard online,let cont=sessionContinuityOrStatus else{return}
        sendQuickCommand(.handoffSession(targetNode:targetNode,leaseEpoch:cont.leaseEpoch))
        flash("Handing session to \(targetNode)...")
    }
    func reconnectFleetPeer(_ rawNodeID:String){
        guard online else{return}
        let cleanID=GoalRecipeGuard.sanitizeID(rawNodeID)
        guard !cleanID.isEmpty else{return}
        let nowMs=RemoteQuickSequencer.currentEpochMs()
        guard fleetHealDebounce.requestManualReconnect(nodeID:cleanID,nowMs:nowMs) else{
            flash("Already reconnecting \(cleanID)...")
            return
        }
        sendQuickCommand(.reconnectFleetPeer(nodeID:cleanID))
        flash("Reconnecting \(cleanID)...")
    }
    private var sessionContinuityOrStatus:RemoteSessionContinuity?{status?.sessionContinuity}
    func selectLocalModel(_ key:String){
        guard online else{return}
        sendQuickCommand(.selectLocalModel(key))
        flash(key.isEmpty ? "Using Auto local model" : "Switching local model...")
    }
    /// Zero-friction DUO-01 clipboard/link/screenshot handoff to paired Mac over TLS-PSK.
    func sendClipboardHandoff(){
        guard online else{return}
        let pb=UIPasteboard.general
        let concealed=pb.types.contains(where:{type in
            let low=type.lowercased()
            return low.contains("concealed") || low.contains("autogenerated") || low.contains("transient")
        })
        if concealed{
            flash("Blocked concealed password-manager clipboard")
            return
        }
        if let rawURL=pb.url?.absoluteString ?? pb.string?.trimmingCharacters(in:.whitespacesAndNewlines),
           (rawURL.lowercased().hasPrefix("http://") || rawURL.lowercased().hasPrefix("https://") || rawURL.lowercased().hasPrefix("javascript:") || rawURL.lowercased().hasPrefix("file://")){
            sendLinkHandoff(rawURL)
            return
        }
        if let text=pb.string,!text.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty{
            guard let pkt=quickSequencer.buildHandoffSnippet(text,concealedPasteboard:false,origin:.iphoneDuo) else{
                flash("Blocked secret or oversized clipboard")
                return
            }
            channel?.send(.handoffItem,json:pkt)
            UIImpactFeedbackGenerator(style:.light).impactOccurred()
            flash("Sending clipboard to Mac...")
            return
        }
        if let img=pb.image{
            let jpeg=img.jpegData(compressionQuality:0.82)
            let data=jpeg ?? img.pngData()
            let mime=jpeg != nil ? "image/jpeg" : "image/png"
            guard let bytes=data,let pkt=quickSequencer.buildHandoffScreenshot(mime:mime,data:bytes,origin:.iphoneDuo) else{
                flash("Image too large (2 MB limit)")
                return
            }
            channel?.send(.handoffItem,json:pkt)
            UIImpactFeedbackGenerator(style:.light).impactOccurred()
            flash("Sending image to Mac...")
            return
        }
        flash("Clipboard is empty")
    }
    func sendLinkHandoff(_ rawURL:String){
        guard online else{return}
        guard let pkt=quickSequencer.buildHandoffLink(rawURL,origin:.iphoneDuo) else{
            flash("Blocked unsafe or local link")
            return
        }
        channel?.send(.handoffItem,json:pkt)
        UIImpactFeedbackGenerator(style:.light).impactOccurred()
        flash("Sending link to Mac...")
    }
    @discardableResult
    func launchMacGoal(_ transcript:String,origin:RemoteDeviceOrigin = .iphoneDuo)->Bool{
        guard online else{return false}
        guard let pkt=quickSequencer.buildLaunchGoal(transcript:transcript,origin:origin) else{
            flash("Speak or type a full goal first")
            return false
        }
        channel?.send(.handoffItem,json:pkt)
        UIImpactFeedbackGenerator(style:.light).impactOccurred()
        flash("Launching Mac goal...")
        return true
    }
    func confirmActiveCountdown(holdID:UInt64?=nil){
        guard online,let resolved=holdID ?? status?.activeHoldID,resolved>0 else{return}
        sendQuickCommand(.confirmCountdown(holdID:resolved))
    }
    func injectConstraint(_ text:String){
        guard canDirect else{return}
        sendQuickCommand(.injectConstraint(text))
        flash("Constraint sent")
    }
    func replayRecentGoal(_ receipt:RemoteGoalReceipt){
        guard canDirect else{return}
        compose=receipt.label
        submit()
    }
    func replayGoalDigest(_ digest:RemoteGoalDigest){
        guard canDirect else{return}
        if let recipeID=digest.recipeID,
           let recipe=status?.pinnedRecipes?.first(where:{$0.recipeID==recipeID && !$0.quarantined}){
            launchPinnedRecipe(recipe)
            return
        }
        if let receipt=status?.recentGoals?.first(where:{$0.id==digest.goalID}){
            replayRecentGoal(receipt)
            return
        }
        let stripped=digest.headline.hasPrefix("Done: ") ? String(digest.headline.dropFirst(6)) : digest.headline
        let clean=stripped.trimmingCharacters(in:.whitespacesAndNewlines)
        guard !clean.isEmpty else{return}
        compose=clean
        submit()
    }
    func undoChangeItem(_ item:RemoteChangeDiffItem){
        guard online,item.canUndoNow else{return}
        sendQuickCommand(.undoChangeItem(itemID:item.itemID))
        flash("Undoing \(item.title)...")
    }
    func undoAllChanges(){
        guard online,status?.changeDiff?.canUndoAll == true else{return}
        sendQuickCommand(.undoAllChanges)
        flash("Undoing reversible changes...")
    }
    func triggerBargeIn(){
        guard online else{return}
        sendQuickCommand(.bargeIn)
        flash("Interrupted current step")
    }
    func holdCommittingStep(){
        guard online else{return}
        sendQuickCommand(.holdCommit)
        flash("Holding Send/Buy until you finish talking")
    }
    func wipePrivacySession(){
        guard online else{return}
        sendQuickCommand(.privacyWipe)
        flash("Wiping session memory and bumping KV epoch...")
    }
    func toggleZeroRetention(_ enabled:Bool){
        guard online else{return}
        sendQuickCommand(.toggleZeroRetention(enabled:enabled))
        flash(enabled ? "Zero-Retention mode on" : "Zero-Retention mode off")
    }
    func selectModelRoute(_ routeID:String){
        guard online else{return}
        sendQuickCommand(.selectModelRoute(routeID))
        flash("Switching model route...")
    }
    func setEffortTier(_ tier:String){
        guard online else{return}
        sendQuickCommand(.setEffortTier(tier))
        flash("Effort set to \(tier.capitalized)")
    }
    func setStreamQuality(_ tier:String){
        guard online else{return}
        sendQuickCommand(.setStreamQuality(tier))
        flash("Stream quality: \(tier.capitalized)")
    }
    func toggleScreenStreamPaused(_ paused:Bool){
        guard online else{return}
        sendQuickCommand(.pauseScreenStream(paused:paused))
        if paused{closeView(manual:true)}
        flash(paused ? "Screen stream paused" : "Resuming screen stream...")
    }
    func retryBlockedStep(_ step:RemoteActionTimelineStep){
        guard online else{return}
        guard step.canSafeRetry else{
            flash("This permanent step needs your confirm on Mac.")
            return
        }
        sendQuickCommand(.retryLastStep(stepID:step.stepID))
        flash("Retrying step...")
    }
    func retryBlockedStepByID(_ stepID:String){
        guard online else{return}
        let gate=ActionTimelineArbiter.canRetry(stepID:stepID,in:status?.actionTimeline)
        guard gate.allowed else{
            flash(gate.status == "commit_retry_blocked" ? "Permanent step cannot auto-retry." : "No blocked step to retry.")
            return
        }
        sendQuickCommand(.retryLastStep(stepID:stepID))
        flash("Retrying step...")
    }
    func skipBlockedStep(_ stepID:String){
        guard online else{return}
        sendQuickCommand(.skipBlockedStep(stepID:stepID))
        flash("Skipping blocked step...")
    }
    func approveCommitGate(gateID:String,heldMs:Int){
        guard online else{return}
        let nowMs=RemoteQuickSequencer.currentEpochMs()
        let gate=CommitGatePreviewArbiter.canApprove(
            gateID:gateID,
            holdMs:heldMs,
            in:status?.commitGate,
            nowMs:nowMs
        )
        guard gate.allowed else{
            if gate.status == "commit_hold_too_short"{
                flash("Hold the confirm button a bit longer.")
            }else if gate.status == "commit_gate_expired_denied"{
                flash("Check timed out and was canceled.")
            }else{
                flash("That confirm check is no longer active.")
            }
            return
        }
        sendQuickCommand(.approveCommitGate(gateID:gateID,holdMs:heldMs))
        UIImpactFeedbackGenerator(style:.medium).impactOccurred()
        flash("Confirmed step.")
    }
    func denyCommitGate(gateID:String){
        guard online else{return}
        sendQuickCommand(.denyCommitGate(gateID:gateID))
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        flash("Canceled step.")
    }
    func toggleLocalFirstMode(_ enabled:Bool){
        guard online else{return}
        sendQuickCommand(.setLocalFirstMode(enabled:enabled))
        flash(enabled ? "Local First on ($0 cloud)" : "Cloud helper enabled")
    }
    /// UF-21 quiet-mode chime pacing on iOS: keeps rapid command chains and quiet mode
    /// silent/light while unconditionally delivering urgent feedback on committing holds or failures.
    @discardableResult
    func paceVoiceFeedback(safety:VoicePacingArbiter.SafetyClass,outcomeFailed:Bool=false,draft:String,countdownSeconds:Int?=nil)->VoicePacingArbiter.Directive{
        let nowMs=RemoteQuickSequencer.currentEpochMs()
        let gap=lastVoiceCommandMs>0 && nowMs>=lastVoiceCommandMs ? (nowMs-lastVoiceCommandMs) : 8_000
        let macFocusQuiet=status?.quietFocusShield?.forcesVoiceQuiet == true
        let directive=voicePacing.decide(VoicePacingArbiter.Context(
            nowMs:nowMs,
            safety:safety,
            outcomeFailed:outcomeFailed,
            mediaPlaying:sound,
            focusQuietMode:quietVoiceMode || macFocusQuiet,
            gapSinceLastCmdMs:gap,
            countdownSeconds:countdownSeconds,
            draftMessage:draft
        ))
        switch directive{
        case .urgentSpokenAlert(_,let text):
            UINotificationFeedbackGenerator().notificationOccurred(.warning)
            UIAccessibility.post(notification:.announcement,argument:text)
        case .terseSpoken(let text):
            UIImpactFeedbackGenerator(style:.light).impactOccurred()
            UIAccessibility.post(notification:.announcement,argument:text)
        case .silentChimeOnly:
            UIImpactFeedbackGenerator(style:.soft).impactOccurred()
        }
        return directive
    }
    /// UF-23 1-tap safe recovery from iPhone Duo; strictly respects committing-step wall.
    func performAutopsyRecovery(_ card:RemoteFailureAutopsy){
        if card.category=="committing_safety_pause"{
            hubSheet=true
            flash("Check the permanent step on your Mac before resuming.")
            return
        }
        switch card.action{
        case "copy_redacted_debug":
            UIPasteboard.general.string=card.redactedDebug
            flash("Copied safe debug note")
        case "undo_and_retry":
            sendQuickCommand(.undo)
            flash("Undo sent")
        case "open_local_models":
            hubSheet=true
            flash("Pick a verified local model")
        case "switch_provider":
            modelSheet=true
        case "run_ready_check":
            if canDirect{sendQuickCommand(.quickSteer("Run ready check for permissions"))}
            flash("Asked Mac to check permissions")
        case "open_client_tool_check":
            hubSheet=true
            flash("Check Pilot tool toggles in your client settings")
        case "retry_scroll_fallback":
            guard card.autoRepairAllowed,canDirect else{return}
            sendQuickCommand(.quickSteer("Retry scrolling the inner panel"))
            flash("Retrying inner scroll")
        case "retry_with_window_handle":
            guard card.autoRepairAllowed,canDirect else{return}
            sendQuickCommand(.quickSteer("Retry the last step using the background window handle"))
            flash("Retrying in background")
        case "reconnect_browser":
            guard card.autoRepairAllowed,canDirect else{return}
            sendQuickCommand(.quickSteer("Reconnect to the browser and continue"))
            flash("Reconnecting browser")
        default:
            UIPasteboard.general.string=card.redactedDebug
            flash("Copied safe debug note")
        }
    }
    private func syncMirrors(_ value:RemoteStatus,from macName:String){
        let phase:HandsAttributes.Phase
        let line:String
        let until:Date?
        if let holdID=value.activeHoldID,holdID>0{
            phase = .holding
            line=value.holdSummary ?? value.note
            until=value.holdUntilMs.map{Date(timeIntervalSince1970:Double($0)/1000.0)}
        }else if value.canResume==true || value.goalState=="paused" || (value.pauseReason?.isEmpty == false){
            phase = .paused
            line=value.pauseReason ?? value.note
            until=nil
        }else if value.activity=="Stopped"{
            phase = .stopped
            line=value.note
            until=nil
        }else if value.processing==true || value.goalState=="running"{
            phase = .working
            line=value.goalStepLabel ?? (value.activity.isEmpty ? value.prompt:value.activity)
            until=nil
        }else{
            phase = .ready
            line=value.note.isEmpty ? value.state:value.note
            until=nil
        }
        let focusShield=value.quietFocusShield
        let voiceLive=value.voiceLiveTelemetry
        let localSpeed=value.localSpeedometer
        let gameShield=value.gameShield
        let goalDigest=value.goalDigest.map{GoalDigestArbiter.evaluate(digest:$0,focusShield:focusShield,gameShield:gameShield)}
        let changeDiff=value.changeDiff
        let duplexRail=value.duplexVoiceRail
        let growthCard=value.growthCard
        let privacyDrawer=value.privacyDrawer
        let modelSwitcher=value.modelSwitcher
        let streamHealth=value.streamHealth
        let actionTimeline=value.actionTimeline
        let nowMs=RemoteQuickSequencer.currentEpochMs()
        let commitGate=value.commitGate.map{CommitGatePreviewArbiter.resolveExpiry($0,nowMs:nowMs)}
        let commitGatePending=commitGate?.isPending(nowMs:nowMs) == true
        let localVsCloud=value.localVsCloud
        let shieldedNow=(focusShield?.isShielded == true) || (gameShield?.active == true)
        let visibleDigestBadge=(goalDigest != nil && goalDigest?.mutedByShield == false) ? goalDigest?.compactBadge : nil
        let visibleDiffBadge=(!shieldedNow && changeDiff != nil) ? changeDiff?.compactBadge : nil
        let visibleDuplexBadge=(duplexRail != nil && duplexRail?.state != "quiet") ? duplexRail?.compactBadge : nil
        let visibleGrowthBadge=(!shieldedNow && growthCard != nil) ? growthCard?.compactBadge : nil
        let visiblePrivacyBadge=privacyDrawer?.compactBadge
        let visibleModelBadge=(!shieldedNow && modelSwitcher != nil) ? modelSwitcher?.compactBadge : nil
        let visibleStreamBadge=(!shieldedNow && streamHealth != nil) ? streamHealth?.compactBadge : nil
        let visibleTimelineBadge=(!shieldedNow && actionTimeline != nil) ? actionTimeline?.compactBadge : nil
        let visibleLocalVsCloudBadge=(!shieldedNow && localVsCloud != nil) ? localVsCloud?.compactBadge : nil
        let effectiveUntil:Date?=commitGatePending ? commitGate.map{Date(timeIntervalSince1970:Double($0.expiresAtMs)/1000.0)} : until
        let shouldShowPill=phase != .ready || (value.goalTotal ?? 0)>0 || (value.fleetWarn ?? 0)>0 || (value.privacyRedactions ?? 0)>0 || (focusShield?.isShielded == true) || voiceLive != nil || (gameShield?.active == true) || visibleDigestBadge != nil || visibleDuplexBadge != nil || (privacyDrawer?.sensitiveActive == true) || (actionTimeline?.blockedStepID != nil) || commitGatePending
        if shouldShowPill{
            HandsPill.shared.updateFromRemote(HandsAttributes.ContentState(
                phase:phase,
                line:line,
                until:effectiveUntil,
                step:value.goalStep,
                total:value.goalTotal,
                pauseReason:value.pauseReason,
                canUndo:value.canUndo,
                fleetOk:value.fleetOk,
                fleetWarn:value.fleetWarn,
                source:macName,
                privacyRedactions:value.privacyRedactions,
                holdID:value.activeHoldID,
                focusShieldMode:focusShield?.isShielded == true ? focusShield?.mode : nil,
                voicePartialBadge:voiceLive?.compactBadge,
                localSpeedBadge:localSpeed?.compactBadge,
                gameShieldBadge:gameShield?.active == true ? gameShield?.compactBadge : nil,
                goalDigestBadge:visibleDigestBadge,
                changeDiffBadge:visibleDiffBadge,
                duplexRailBadge:visibleDuplexBadge,
                growthBadge:visibleGrowthBadge,
                privacyDrawerBadge:visiblePrivacyBadge,
                modelSwitcherBadge:visibleModelBadge,
                streamHealthBadge:visibleStreamBadge,
                actionTimelineBadge:visibleTimelineBadge,
                commitGateBadge:commitGatePending ? commitGate?.compactBadge : nil,
                commitGateWho:commitGatePending ? commitGate?.whoWhere : nil,
                commitGateWhat:commitGatePending ? commitGate?.whatSummary : nil,
                commitGatePending:commitGatePending ? true : nil,
                localVsCloudBadge:visibleLocalVsCloudBadge
            ))
        }else{
            HandsPill.shared.updateFromRemote(nil)
        }
        var info:[AnyHashable:Any]=[
            "phase":phase.rawValue,
            "line":line,
            "source":macName,
            "can_undo":value.canUndo ?? false,
        ]
        if let s=value.goalStep{info["step"]=s}
        if let t=value.goalTotal{info["total"]=t}
        if let p=value.pauseReason{info["pause_reason"]=p}
        if let ok=value.fleetOk{info["fleet_ok"]=ok}
        if let warn=value.fleetWarn{info["fleet_warn"]=warn}
        if let sh=value.privacyRedactions{info["privacy_redactions"]=sh}
        if let hid=value.activeHoldID{info["hold_id"]=hid}
        if let shield=value.quietFocusShield,shield.isShielded{
            info["focus_shield_mode"]=shield.mode
            info["focus_shield_badge"]=shield.compactBadge
        }
        if let vl=voiceLive{
            info["voice_partial_badge"]=vl.compactBadge
            info["voice_partial_palette"]=vl.palette
        }
        if let sp=localSpeed{
            info["local_speed_badge"]=sp.compactBadge
            info["local_speed_palette"]=sp.palette
        }
        if let gs=gameShield,gs.active{
            info["game_shield_badge"]=gs.compactBadge
        }
        if let gd=goalDigest{
            info["goal_digest_id"]=gd.goalID
            info["goal_digest_headline"]=gd.headline
            info["goal_digest_summary"]=gd.summaryLine
            info["goal_digest_muted"]=gd.mutedByShield
            info["goal_digest_can_undo"]=gd.canUndo
            info["goal_digest_zero_tok"]=gd.canZeroTokenReplay
            info["goal_digest_palette"]=gd.palette
            if gd.goalID != lastAnnouncedDigestID{
                lastAnnouncedDigestID=gd.goalID
                if gd.shouldAlertAudibly && !quietVoiceMode{
                    UIImpactFeedbackGenerator(style:.soft).impactOccurred()
                    UIAccessibility.post(notification:.announcement,argument:"\(gd.headline). \(gd.summaryLine)")
                }
            }
        }else{
            lastAnnouncedDigestID=""
        }
        if let diff=changeDiff{
            info["change_diff_badge"]=diff.compactBadge
            info["change_diff_reversible"]=diff.reversibleCount
        }
        if let rail=duplexRail{
            info["duplex_rail_state"]=rail.state
            info["duplex_rail_label"]=rail.stateLabel
            info["duplex_rail_palette"]=rail.palette
            info["duplex_rail_held"]=rail.committingHeldUntilSpeechEnd
        }
        if let growth=growthCard{
            info["growth_badge"]=growth.compactBadge
            info["growth_savings_pct"]=growth.tokenSavingsPct
            info["growth_palette"]=growth.palette
        }
        if let priv=privacyDrawer{
            info["privacy_drawer_badge"]=priv.compactBadge
            info["privacy_zero_retention"]=priv.zeroRetention
            info["privacy_kv_epoch"]=Int(priv.kvEpoch)
            info["privacy_sensitive"]=priv.sensitiveActive
            info["privacy_palette"]=priv.palette
        }
        if let sw=modelSwitcher{
            info["model_switcher_badge"]=sw.compactBadge
            info["model_effort_tier"]=sw.effortTier
            info["model_switcher_palette"]=sw.palette
        }
        if let sh=streamHealth{
            info["stream_health_badge"]=sh.compactBadge
            info["stream_quality_tier"]=sh.qualityTier
            info["stream_paused"]=sh.streamPaused
            info["stream_palette"]=sh.palette
        }
        if let tl=actionTimeline{
            info["timeline_badge"]=tl.compactBadge
            info["timeline_blocked_id"]=tl.blockedStepID ?? ""
            info["timeline_blocked_committing"]=tl.blockedIsCommitting
            info["timeline_palette"]=tl.palette
        }
        if let cg=commitGate{
            info["commit_gate_id"]=cg.gateID
            info["commit_gate_kind"]=cg.kind
            info["commit_gate_who"]=cg.whoWhere
            info["commit_gate_what"]=cg.whatSummary
            info["commit_gate_status"]=cg.status
            info["commit_gate_expires_ms"]=NSNumber(value:cg.expiresAtMs)
            info["commit_gate_hold_ms"]=cg.requiredHoldMs
            info["commit_gate_badge"]=cg.compactBadge
        }
        if let cmp=localVsCloud{
            info["local_vs_cloud_badge"]=cmp.compactBadge
            info["local_vs_cloud_local_ms"]=cmp.localMs
            info["local_vs_cloud_cloud_ms"]=cmp.cloudMs
            info["local_vs_cloud_replays"]=cmp.zeroTokenReplays
            info["local_vs_cloud_local_first"]=cmp.localFirstEnabled
            info["local_vs_cloud_palette"]=cmp.palette
        }
        if let topRecipe=value.pinnedRecipes?.first(where:{!$0.quarantined && $0.slotKinds.isEmpty}){
            info["top_recipe_id"]=topRecipe.recipeID
            info["top_recipe_title"]=topRecipe.title
        }
        if let cont=value.sessionContinuity,cont.pendingCount>0{
            info["continuity_badge"]="\(cont.ownerNode) (e\(cont.leaseEpoch))"
        }
        if let heal=value.fleetHealCards?.first(where:{!$0.isHealthy}){
            info["fleet_heal_node"]=heal.nodeID
            info["fleet_heal_headline"]=heal.headline
            info["fleet_heal_cta"]=heal.ctaLabel
            info["fleet_heal_palette"]=heal.palette
        }
        if let autopsy=value.failureAutopsy{
            info["autopsy_headline"]=autopsy.headline
            info["autopsy_accent"]=autopsy.accent
            if autopsy.headline != lastAnnouncedAutopsyHeadline{
                lastAnnouncedAutopsyHeadline=autopsy.headline
                _ = paceVoiceFeedback(
                    safety:autopsy.category=="committing_safety_pause" ? .committing : .undoable,
                    outcomeFailed:true,
                    draft:autopsy.headline
                )
            }
        }else{
            lastAnnouncedAutopsyHeadline=""
        }
        NotificationCenter.default.post(name:.remoteMirror,object:nil,userInfo:info)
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
        guard !text.isEmpty,text.utf8.count<3900 else{return}
        // UF-16: 0 ms Stop/Undo pierce bypasses canDirect/ASR lag immediately.
        if let fast=PhoneVoiceFastPath.fastControl(for:text,isFinal:final){
            switch fast{
            case .stop:
                speaker.stop()
                stop()
                return
            case .undo:
                if online{
                    lastVoiceCommandMs=RemoteQuickSequencer.currentEpochMs()
                    sendQuickCommand(.undo)
                    _ = paceVoiceFeedback(safety:.undoable,draft:"Undo sent.")
                    caption=""
                    return
                }
            }
        }
        guard canDirect else{return}
        if final{lastVoiceCommandMs=RemoteQuickSequencer.currentEpochMs()}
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
        guard !text.isEmpty,text.utf8.count<3900 else{return}
        // UF-16: 0 ms Stop pierce even on volatile partial glance words.
        if PhoneVoiceFastPath.fastControl(for:text,isFinal:false) == .stop{
            speaker.stop()
            stop()
            return
        }
        guard canDirect else{return}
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
