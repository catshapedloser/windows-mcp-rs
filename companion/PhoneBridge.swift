import AppKit
import ScreenCaptureKit
import CoreImage
import CoreImage.CIFilterBuiltins

// `PhoneRemoteCommandGuard` lives in `phone/Shared/RemoteQuickControl.swift` so both
// Mac Companion and iPhone/Watch share one single source of truth (`UF-17`).

@MainActor final class PhoneBridge{
    private var remoteGuard = PhoneRemoteCommandGuard(sessionEpoch: 1)
    private var handoffBroker = DuoHandoffBroker(sessionEpoch: 1)
    private var fleetAutoHeal = FleetAutoHealManager()
    private let hubBridgeSequencer = RemoteQuickSequencer(deviceID: "companion-bridge", sessionEpoch: 1)
    enum Access:Equatable{
        case tasks,watch(RemoteScreen),follow(RemoteScreen),control(RemoteScreen)
        var target:RemoteScreen?{switch self{case .control(let s),.watch(let s),.follow(let s):return s;case .tasks:return nil}}
        var commands:Bool{if case .watch=self{return false};return true}
        var input:Bool{if case .control=self{return true};return false}
    }
    let host=PhoneHost()
    private(set) lazy var pairing=PhoneBookmark(PilotWire.directory)
    private enum Steering {case active,pausing,paused,resuming}
    private var steering=Steering.active
    private var conversation=UUID()
    private var awayExpiry:Task<Void,Never>?
    // Scope desktop events to the originating question. Global MCP click
    // notifications animate on the Mac but do not settle a phone task.
    private enum Source {case unscoped, local, phone}
    private var source=Source.unscoped
    var presentingOnPhone:Bool{source == .phone}
    func withSource(_ event:[String:Any],_ work:()->Void){
        let previous=source
        defer{source=previous}
        let id=((event["request_id"] ?? event["id"]) as? NSNumber)?.uint64Value ?? 0
        let phase=event["phase"] as? String ?? ""
        if id>0 {source=(questions.owns(id) || id==speechID) ? .phone:.local}
        else if ["complete","navigating","typing","click","thinking","reading","drag","model_used","codex_text","failed","display_command"].contains(phase){source = .local}
        work()
    }
    func redirected(){
        guard questions.active else{return}
        finish("New direction on the Mac","Check the last step on the Mac.",.interrupted)
    }
    private var picture:RemotePicture?
    private var sentPicture:RemotePicture?
    func drawing(_ id:UInt64,_ label:String,_ data:Data,_ width:Int,_ height:Int,draft:Bool,answer:String?=nil,activity:String="Drawing",verified:Bool=false){
        let current=questions.answer("art",wire:id)?.id
        guard acceptingReply,(draft && id==speechID && id != 0) || current==questions.current else{return}
        let receipt=RemotePicture(turn:current ?? questions.current+1,label:label,png:data,draft:draft,width:width,height:height)
        guard receipt.valid else{return}
        picture=receipt
        title=activity
        if let answer{
            finish(activity,answer,verified ? .applied:.answer)
        }else{publish()}
    }
    private var acceptingReply:Bool {
        source != .local && access.commands && steering == .active && (host.linked ||
            (host.pairing == .saved && host.open && processing && questions.current>0))
    }
    private func clearConversation(){
        conversation=UUID();picture=nil;sentPicture=nil
        title="Ready";message="";prompt="";reply="";handledBy="On this Mac"
        questions=PhoneQuestions()
    }
    private var handledBy="On this Mac"
    private var processing:Bool{questions.active}
    func ownsTask(_ id:UInt64)->Bool{id != 0 && questions.owns(id)}
    func ownsTask(_ packet:[String:Any])->Bool{
        ownsTask(((packet["request_id"] ?? packet["id"]) as? NSNumber)?.uint64Value ?? 0)
    }
    // A document is already changing inside its editor. Send one activity
    // transition and let video and focus events carry the actual changes.
    func writing(){
        guard host.linked,acceptingReply,processing,title != "Writing" else{return}
        title="Writing";message="";publish()
    }
    func usingProvider(_ name:String) {
        guard acceptingReply,questions.active else{return}
        handledBy=name
        publish()
    }
    private enum Restore {case idle,unavailable(PhoneBookmark.Readiness)}
    private var restore=Restore.idle
    private var nextAttempt:Task<Void,Never>?
    private var attempts=0
    private func cancelRestore(){
        nextAttempt?.cancel();nextAttempt=nil;restore = .idle;attempts=0
    }
    func restoreIfNeeded(_ app:Controller) {
        // A stopped Mac still listens, so the phone can see it and press Resume.
        guard !host.open,app.connected,app.companionAttached,
              app.workSession.phase.available,!app.diagnostics.enabled else{return}
        if pairing.saved{
            if pairing.enabled{resumeSaved(app)}
            return
        }
        let pending=pairing.pending
        guard pending.enabled else{return}
        if let offer=pending.read(){
            start(app,mode:.tasks,detail:.responsive,resuming:offer)
        }else if pending.readiness == .invalid || pending.readiness == .absent{
            _=pending.forget()
        }else{
            retryLogin(app,pending.readiness)
        }
    }
    private func retryLogin(_ app:Controller,_ reason:PhoneBookmark.Readiness){
        restore = .unavailable(reason)
        app.models.shell.devices.update()
        guard [.locked,.unavailable].contains(reason) else{return}
        let seconds=[2,5,15,30,60][min(attempts,4)]
        attempts=min(4,attempts+1)
        nextAttempt?.cancel()
        nextAttempt=Task{[weak self,weak app] in
            try? await Task.sleep(for:.seconds(seconds))
            guard !Task.isCancelled,let self,let app else{return}
            self.restoreIfNeeded(app)
        }
    }
    func resumeSaved(_ app:Controller) {
        guard !host.open,app.connected,app.workSession.phase.available else{return}
        nextAttempt?.cancel();nextAttempt=nil
        guard let saved=pairing.read(),pairing.enable(true) else{
            if pairing.enabled{retryLogin(app,pairing.readiness)}
            return
        }
        cancelRestore()
        start(app,mode:.tasks,detail:.responsive,resuming:saved)
    }
    func forget(){
        end()
        if !pairing.forget(){owner?.update("Couldn’t forget iPhone","Unlock the Mac and try again")}
        owner?.models.shell.devices.update()
    }
    /// The owner turning phone access off is the only thing that saves it off.
    /// Stops and dropped connections end the work and leave the phone paired.
    func turnOff(){
        if host.pairing == .saved{pairing.enable(false)}
        end()
    }
    // Stop cancels the work. A paired phone stays connected and shows Resume;
    // a session that shares the screen ends and comes back without it.
    func interrupted(_ label:String){
        guard host.open else{return}
        guard host.pairing == .saved,access == .tasks else{end();return}
        guard steering != .paused else{return}
        steering = .paused
        clearConversation();notice=""
        publish()
    }
    func resumed(){
        guard steering != .active else{return}
        steering = .active
        title="Ready";message="Previous work stayed canceled.";publish()
    }
    private weak var owner:Controller?
    private(set) var access=Access.tasks
    private(set) var detail=PictureDetail.responsive
    private(set) var stream:MacStream?
    private struct WindowShare {
        let mode:Access
        let detail:PictureDetail
        var selection:SCContentFilter?=nil
    }
    private var sessionView:WindowShare?
    private var picker:PhoneWindowPicker?
    var choosingWindow:Bool{picker != nil}
    var usingPickedWindow:Bool{sessionView?.selection != nil}
    private func releasePicker(){
        let current=picker
        picker=nil
        current?.dismiss()
    }
    func pickWindow(detail:PictureDetail,completion:@escaping(String?)->Void){
        guard steering == .active,desktop,host.linked,host.pairing == .saved,
              pairing.enabled,access == .tasks,chosenView.0.target==nil,picker==nil else{return}
        let current=PhoneWindowPicker()
        picker=current
        current.present{[weak self,weak current] result in
            guard let self,let current,picker===current else{return}
            picker=nil
            guard steering == .active,desktop,host.linked,host.pairing == .saved,
                  pairing.enabled,access == .tasks,chosenView.0.target==nil else{completion(nil);return}
            switch result{
            case .picked(let filter,let screen):
                // A single window chosen in the system sheet is a temporary
                // view only. Keep the persistent task pairing as it was.
                sessionView=WindowShare(mode:.follow(screen),detail:detail,selection:filter)
                publish()
                completion("Tap View on your iPhone. Only the selected window is shared.")
            case .cancelled:completion(nil)
            case .failed:completion("Couldn’t select a window. Choose one that’s still open.")
            }
        }
    }
    func stopPickedWindow(){
        guard usingPickedWindow else{return}
        endView()
        sessionView=nil;publish()
    }
    private var viewID=UUID()
    private(set) var viewHold:RemoteViewHold?
    private var reviewing:Task<Void,Never>?
    private func reportHold(_ hold:RemoteViewHold?){
        guard viewHold != hold else{return}
        viewHold=hold
        owner?.models.shell.devices.update()
        publish()
    }
    // Recheck only the pending decision, never the capture. A new instruction
    // or an explicit View tap must arrive after the user resolves the notice.
    private func reviewAccess(){
        guard reviewing==nil,host.linked,desktop,host.pairing == .saved,
              chosenView.0.target != nil,!usingPickedWindow,access == .tasks else{return}
        reviewing=Task{[weak self] in
            defer{if !Task.isCancelled{self?.reviewing=nil}}
            while !Task.isCancelled {
                let state=await DirectCapture.check()
                guard !Task.isCancelled,let self,self.host.linked,self.desktop,
                      self.steering == .active,self.access == .tasks,
                      self.chosenView.0.target != nil,!self.usingPickedWindow else{return}
                self.reportHold(state.hold)
                guard state == .review || state == .unknown else{return}
                do{try await Task.sleep(for:.seconds(state == .review ? 3:12))}
                catch{return}
            }
        }
    }
    private func stopReview(){
        reviewing?.cancel();reviewing=nil;viewHold=nil
    }
    var chosenView:(Access,PictureDetail){
        if let sessionView{return (sessionView.mode,sessionView.detail)}
        guard let cfg=pairing.marker?.sharing else{return (.tasks,.responsive)}
        let display=RemoteScreen.display(CGMainDisplayID())
        let mode:Access=cfg.policy == .control ? .control(display):.follow(display)
        return (mode,PictureDetail(rawValue:cfg.detail) ?? .responsive)
    }
    private func viewState(onDesktop ready:Bool)->RemoteViewState?{
        guard host.pairing == .saved,host.linked,steering == .active else{return nil}
        guard ready else{return .locked}
        if access.target != nil{return stream?.isActive==true ? .live:.starting}
        let next=chosenView.0
        guard next.target != nil else{return .setup}
        if usingPickedWindow{return .preview}
        if viewHold != nil{return .permission}
        guard owner?.access.appReady(.vision) == true else{return .permission}
        return next.input && AXIsProcessTrusted() ? .control:.preview
    }
    @discardableResult func allowView(_ choice:Access,detail:PictureDetail)->Bool{
        guard !choosingWindow,!usingPickedWindow,pairing.enabled,host.pairing == .saved,desktop,let owner else{return false}
        let policy:PhoneBookmark.Sharing?
        let local:WindowShare?
        if let target=choice.target{
            guard CGPreflightScreenCaptureAccess() else{
                if !owner.diagnostics.enabled{owner.access.request(.vision)}
                return false
            }
            if choice.input && !AXIsProcessTrusted(){
                if !owner.diagnostics.enabled{owner.access.request(.control)}
                return false
            }
            let next:Access=choice.input ? .control(target):.follow(target)
            if target == .display(CGMainDisplayID()){
                policy = .init(policy:choice.input ? .control:.watch,detail:detail.rawValue)
                local=nil
            }else{
                guard host.linked else{return false}
                policy=nil;local=WindowShare(mode:next,detail:detail)
            }
        }else{policy=nil;local=nil}
        guard pairing.share(policy) else{return false}
        if access.target != nil{endView()}
        stopReview()
        sessionView=local
        reviewAccess()
        publish()
        return true
    }
    private func viewRequest(_ bytes:Data){
        guard host.linked,bytes.count==1,
              let op=bytes.first.flatMap(RemoteViewRequest.init(rawValue:)) else{return}
        // Framing and sound belong to the view in front of any joined phone.
        if op == .whole{zoom(nil);return}
        if op == .soundOn || op == .soundOff{
            let wanted=op == .soundOn
            // The capture is set up with or without sound, so it starts again.
            if actions.enabled,wanted != sounding{sounding=wanted;startMedia()}
            return
        }
        // Starting and ending a view is for a saved phone only.
        guard host.pairing == .saved else{return}
        if op == .finish{endView();return}
        guard available,desktop,pairing.enabled,access == .tasks,let owner else{return}
        if let viewHold,!usingPickedWindow{
            flash(viewHold.instruction)
            reviewAccess()
            return
        }
        if op == .settings{
            if !owner.diagnostics.enabled{
                let view=viewState(onDesktop:desktop)
                if view == .permission{owner.access.request(.vision)}
                else if view == .preview && chosenView.0.input{owner.access.request(.control)}
                else{owner.settings(.devices)}
            }
            return
        }
        let (mode,quality)=chosenView
        guard let target=mode.target,usingPickedWindow || CGPreflightScreenCaptureAccess() else{
            flash("Check iPhone access in Pilot on this Mac.");return
        }
        access=mode.input && AXIsProcessTrusted() ? .control(target):.follow(target)
        detail=quality
        startMedia()
        publish()
    }
    /// Closing the canvas never cancels a separate task or loses its answer.
    func endView(_ reason:String?=nil){
        guard host.pairing == .saved,access != .tasks else{return}
        clearMedia()
        framing = .whole;sounding=false
        if usingPickedWindow{sessionView=nil}
        access = .tasks
        if let reason{notice=reason;noticeUntil=CACurrentMediaTime()+3}
        owner?.models.shell.devices.update()
        publish()
    }
    private func clearMedia(){
        viewID=UUID()
        preparing?.cancel();preparing=nil
        if actions.enabled{owner?.wire.send(["kind":"focus_events","on":false])}
        actions = .off;latestCue=nil
        owner?.guides.watched=false
        stream?.end();stream=nil;control.clear()
    }
    private func mediaUnavailable(_ reason:String){
        if host.pairing == .saved{sessionView=nil;endView(reason)}
        else{end(reason)}
    }
    private func startMedia(){
        guard let target=access.target,let frames=host.frames(),desktop else{
            mediaUnavailable("The desktop isn’t available.");return
        }
        clearMedia()
        let id=viewID
        actions = .opening(target,nil)
        owner?.wire.send(["kind":"focus_events","on":true])
        // Marks are hidden from recordings, but the phone has to see them.
        owner?.guides.watched=true
        preparing=Task{[weak self] in
            guard let self else{return}
            do{
                let next=try await MacStream.prepare(target,detail:detail,selection:sessionView?.selection,crop:framing.part,sound:sounding ? host.sounds():nil,deliver:frames){[weak self] _ in
                    Task{@MainActor in
                        guard let self,self.viewID==id else{return}
                        self.mediaUnavailable("The shared view closed.")
                    }
                }
                guard viewID==id,desktop,host.linked,!Task.isCancelled else{next.end();return}
                stream=next;publish()
                try await next.begin()
                if viewID==id{
                    if let pending=actions.begin(target,now:CACurrentMediaTime()){display(pending)}
                    owner?.models.shell.devices.update()
                }
            }catch let reason as DirectCapture{
                guard viewID==id else{return}
                let note=reason.hold?.instruction ?? "Screen Recording is off on this Mac."
                if host.pairing == .saved{
                    viewHold=reason.hold
                    endView(note)
                    reviewAccess()
                }else{end(note)}
            }catch{
                if viewID==id{mediaUnavailable("Can’t share that view. Check Screen Recording in Privacy.")}
            }
        }
    }
    private let control=RemoteInput()
    private var cueNumber:UInt64=0
    private var latestCue:ActionFocus?
    private var cueDeadline:TimeInterval=0
    private func cue(_ kind:ActionFocus.Kind,at point:CGPoint,rect:CGRect?,in view:CGRect){
        guard host.linked,stream?.isActive==true,desktop,steering == .active else{return}
        let next=cueNumber &+ 1
        guard let cue=ActionFocus(id:next,kind:kind,point:point,rect:rect,inside:view) else{return}
        cueNumber=next;latestCue=cue;cueDeadline=CACurrentMediaTime()+1.5
        if kind == .typing || kind == .click || kind == .drag{stream?.inputChanged()}
    }
    private var actions=StreamActions.off
    private var switched:TimeInterval=0,touched:TimeInterval=0
    /// The view goes to whichever monitor the work is on. It stays put while
    /// she is using it from the phone, and never hops more than once a second.
    private func follow(_ phase:String,_ value:[String:Any]){
        let now=CACurrentMediaTime()
        guard case .display(let shown)=access.target,now-switched>1,now-touched>3,
              let there=StreamAction.display(phase,value) else{return}
        if there==shown{
            guard let point=StreamAction(phase,value,target:.display(0),now:0)?.point,
                  framing.afterWork(at:point) != framing else{return}
        }
        switched=now
        access=access.input ? .control(.display(there)):.follow(.display(there))
        framing = .whole
        startMedia()
    }
    /// What to call the shared monitor; nothing to say with only one.
    private var screenName:String?{
        guard case .display(let shown)=access.target,NSScreen.screens.count>1,let main=NSScreen.screens.first,
              let screen=NSScreen.screens.first(where:{($0.deviceDescription[.init("NSScreenNumber")] as? NSNumber)?.uint32Value==shown}) else{return nil}
        if screen.frame==main.frame{return "Main screen"}
        let name=Placement.name(of:screen.frame,from:main.frame,among:NSScreen.screens.map(\.frame))
        return name.prefix(1).uppercased()+name.dropFirst()
    }
    /// Held until zoom off, a move to another monitor, or the view closing.
    private var framing=Framing.whole{didSet{if framing.part != oldValue.part{track()}}}
    private var tracking:Task<Void,Never>?
    /// Off for every new view; only the phone turns it on.
    private var sounding=false
    private var marks:(around:CGRect,at:TimeInterval)?,aim:DispatchWorkItem?
    /// Several marks arrive one after another; look once, at all of them.
    private func marked(_ value:[String:Any]){
        guard actions.enabled,let mark=ZoomCrop.rect(value) else{return}
        let now=CACurrentMediaTime(),drawing=value["drawing"] as? Bool==true
        var around=mark
        if let last=marks,now-last.at<4,Self.monitor(of:last.around)==Self.monitor(of:mark){around=around.union(last.around)}
        marks=(around,now)
        aim?.cancel()
        let work=DispatchWorkItem{[weak self] in self?.show(around,drawing:drawing)}
        aim=work
        DispatchQueue.main.asyncAfter(deadline:.now()+0.35,execute:work)
    }
    private static func monitor(of part:CGRect)->CGDirectDisplayID?{
        var id=CGDirectDisplayID(),count:UInt32=0
        return CGGetDisplaysWithPoint(CGPoint(x:part.midX,y:part.midY),1,&id,&count) == .success && count>0 ? id:nil
    }
    private func show(_ mark:CGRect,drawing:Bool){
        guard actions.enabled,case .display(let shown)=access.target,CACurrentMediaTime()-touched>3,
              let id=Self.monitor(of:mark) else{return}
        let next=(id==shown ? framing:.whole).afterMark(mark,drawing:drawing,on:CGDisplayBounds(id))
        guard next != framing || id != shown else{return}
        if id != shown{access=access.input ? .control(.display(id)):.follow(.display(id))}
        framing=next
        switched=CACurrentMediaTime()
        startMedia()
        publish()
    }
    /// A close-up stays on the window it was taken from, wherever that goes.
    private func track(){
        tracking?.cancel();tracking=nil
        guard let part=framing.part,let window=Self.window(at:CGPoint(x:part.midX,y:part.midY)),
              let start=Self.origin(of:window) else{return}
        tracking=Task{[weak self] in
            var follow=WindowFollow(at:start)
            while !Task.isCancelled{
                try? await Task.sleep(for:.milliseconds(400))
                guard !Task.isCancelled,let origin=Self.origin(of:window) else{return}
                if let shift=follow.see(origin){self?.moved(by:shift);return}
            }
        }
    }
    private func moved(by shift:CGVector){
        switch framing{
        case .whole:return
        case .asked(let part):zoom(part.offsetBy(dx:shift.dx,dy:shift.dy))
        case .marked(let part):
            guard actions.enabled else{return}
            framing = .marked(part.offsetBy(dx:shift.dx,dy:shift.dy))
            startMedia()
            publish()
        }
    }
    /// The frontmost ordinary window there, never one of Pilot's own.
    private static func window(at point:CGPoint)->CGWindowID?{
        let all=CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]] ?? []
        return all.first{info in
            info[kCGWindowLayer as String] as? Int==0 && info[kCGWindowOwnerPID as String] as? Int32 != getpid()
                && frame(info)?.contains(point)==true
        }?[kCGWindowNumber as String] as? CGWindowID
    }
    private static func origin(of window:CGWindowID)->CGPoint?{
        let info=CGWindowListCopyWindowInfo(.optionIncludingWindow,window) as? [[String:Any]]
        return info?.first.flatMap(frame)?.origin
    }
    private static func frame(_ info:[String:Any])->CGRect?{
        (info[kCGWindowBounds as String] as? NSDictionary).flatMap{CGRect(dictionaryRepresentation:$0)}
    }
    private func zoom(_ wanted:CGRect?){
        guard actions.enabled,case .display(let shown)=access.target else{return}
        let whole=CGDisplayBounds(shown)
        var next=wanted.map(Framing.asked) ?? .whole
        // The part may be on another monitor than the one being watched.
        if let wanted,!wanted.intersects(whole){
            var id=CGDirectDisplayID(),count:UInt32=0
            guard CGGetDisplaysWithRect(wanted,1,&id,&count) == .success,count>0 else{return}
            access=access.input ? .control(.display(id)):.follow(.display(id))
        }else if let wanted{
            if ZoomCrop.fit(wanted,in:whole)==nil{next = .whole}
        }
        guard next != framing || access.target != .display(shown) else{return}
        framing=next
        startMedia()
        publish()
    }
    private var goalID:String?=nil
    private var goalTitle:String?=nil
    private var goalState:String?=nil
    private var goalStepLabel:String?=nil
    private var goalElapsed:Int?=nil
    private var goalRecent:[String]?=nil
    private var goalConstraints:[String]?=nil
    private var recentGoals:[RemoteGoalReceipt]?=nil
    private var goalStep:Int?=nil
    private var goalTotal:Int?=nil
    private var goalPauseReason:String?=nil
    private var goalCanUndo:Bool?=nil
    private var fleetOkCount:Int?=nil
    private var fleetWarnCount:Int?=nil
    private var fleetNodes:[RemoteFleetNode]?=nil
    private var privacyRedactions:Int?=nil
    private var privacyZeroRetention:Bool?=nil
    private var efficiencyBadge:String?=nil
    private var localModels:[RemoteLocalModel]?=nil
    private var activeLocalModelKey:String?=nil
    private var localFellBackFromPin:Bool?=nil
    private var localSavingsPill:String?=nil
    private var efficiencySummary:RemoteEfficiencySummary?=nil
    private var failureAutopsy:RemoteFailureAutopsy?=nil
    private var quietFocusShield:RemoteFocusShield?=nil
    private var pinnedRecipes:[RemotePinnedRecipe]?=nil
    private var sessionContinuity:RemoteSessionContinuity?=nil
    private var fleetHealCards:[RemoteFleetHealCard]?=nil
    private var voiceLiveTelemetry:RemoteVoiceLiveTelemetry?=nil
    private var localSpeedometer:RemoteLocalSpeedometer?=nil
    private var gameShield:RemoteGameShieldStatus?=nil
    private var goalDigest:RemoteGoalDigest?=nil
    private var changeDiff:RemoteChangeDiffSheet?=nil
    private var duplexVoiceRail:RemoteDuplexVoiceRail?=nil
    private var growthCard:RemoteGrowthCard?=nil
    private var privacyDrawer:RemotePrivacyShieldDrawer?=nil
    private var modelSwitcher:RemoteModelEffortSwitcher?=nil
    private var streamHealth:RemoteStreamHealthStrip?=nil
    private var actionTimeline:RemoteActionTimelineDrawer?=nil
    private var commitGate:RemoteCommitGatePreview?=nil
    private var localVsCloud:RemoteLocalVsCloudPill?=nil
    private var tpsTrendHistory:[Double]=[]
    private var lastLocalTelemetryFetch:TimeInterval=0
    private var fetchingLocalTelemetry=false
    private let localTelemetryTTL:TimeInterval=120.0
    private var activeHoldID:UInt64?=nil
    private var holdUntilMs:UInt64?=nil
    private var holdSummary:String?=nil
    private var nextHoldSeq:UInt64=1
    private var lastGoalMirrorPush:Double=0
    private func syncSessionEpoch(_ epoch:UInt64){
        guard epoch>0 else{return}
        _ = hubBridgeSequencer.syncEpoch(epoch)
        _ = handoffBroker.advanceEpoch(epoch)
        if remoteGuard.advanceEpoch(epoch),host.linked{
            publish()
        }
    }
    private func syncHoldToHub(_ holdID:UInt64){
        let port=DevicesPage.configuredHubPort()
        guard let base=URL(string:"http://127.0.0.1:\(port)") else{return}
        Task{[weak self] in
            let state=await Task.detached(priority:.userInitiated){
                try? await RemoteHubCommandClient.syncAdmin(
                    baseURL:base,
                    bearerToken:nil,
                    request:RemoteHubAdminRequest(setHoldID:holdID)
                )
            }.value
            if let hubEpoch=state?.sessionEpoch,hubEpoch>0{
                self?.syncSessionEpoch(hubEpoch)
            }
        }
    }
    private func applyLocalInventory(_ inv:RemoteLocalInventory){
        localModels=inv.cards.isEmpty ? nil:inv.cards
        activeLocalModelKey=inv.activeKey
        localFellBackFromPin=inv.fellBackFromPin
        if !inv.savingsPill.isEmpty{localSavingsPill=inv.savingsPill}
        if host.linked{publish()}
    }
    func syncLocalModelsFromPanel(){
        guard let snap=owner?.models.localInventorySnapshot else{return}
        applyLocalInventory(snap)
    }
    private func refreshHubTelemetryIfNeeded(force:Bool=false){
        guard host.linked else{return}
        let panelSnap=owner?.models.localInventorySnapshot
        if !force,let snap=panelSnap,localModels==nil{
            applyLocalInventory(snap)
        }
        let now=CACurrentMediaTime()
        guard !fetchingLocalTelemetry,(force || lastLocalTelemetryFetch==0 || (now-lastLocalTelemetryFetch)>=localTelemetryTTL) else{return}
        let port=DevicesPage.configuredHubPort()
        guard let base=URL(string:"http://127.0.0.1:\(port)") else{return}
        let needLocalInv = (panelSnap == nil)
        fetchingLocalTelemetry=true
        lastLocalTelemetryFetch=now
        Task{[weak self] in
            let (inv,eff)=await Task.detached(priority:.utility){()->(RemoteLocalInventory?,RemoteEfficiencySummary?) in
                async let invTask:RemoteLocalInventory? = needLocalInv ? (try? await RemoteHubCommandClient.fetchLocalInventory(baseURL:base)) : nil
                async let effTask=try? RemoteHubCommandClient.fetchEfficiency(baseURL:base)
                return await (invTask,effTask)
            }.value
            guard let self else{return}
            self.fetchingLocalTelemetry=false
            var changed=false
            if let inv,self.owner?.models.localInventorySnapshot==nil{
                self.localModels=inv.cards.isEmpty ? nil:inv.cards
                self.activeLocalModelKey=inv.activeKey
                self.localFellBackFromPin=inv.fellBackFromPin
                if !inv.savingsPill.isEmpty{self.localSavingsPill=inv.savingsPill}
                changed=true
            }
            if let eff{
                self.efficiencySummary=eff
                if !eff.savingsPill.isEmpty{self.localSavingsPill=eff.savingsPill}
                if !eff.weeklyBadge.isEmpty{self.efficiencyBadge=eff.weeklyBadge}
                if let synth = GrowthCardParser.synthesize(efficiency: eff, speedometer: self.localSpeedometer, trendHistory: self.tpsTrendHistory) {
                    self.growthCard = synth
                }
                changed=true
            }
            if changed,self.host.linked{self.publish()}
        }
    }
    func observeAction(_ phase:String,_ value:[String:Any]){
        if let wireEpoch=(value["session_epoch"] as? NSNumber)?.uint64Value,wireEpoch>0{
            syncSessionEpoch(wireEpoch)
        }
        if let rawShield=value["quiet_focus_shield"] as? [String:Any],
           let parsedShield=FocusShieldArbiter.parse(rawShield){
            let changed = quietFocusShield != parsedShield
            quietFocusShield=parsedShield
            if let existing = goalDigest {
                goalDigest = GoalDigestArbiter.evaluate(digest: existing, focusShield: quietFocusShield, gameShield: gameShield)
            }
            if phase=="quiet_focus_shield"{
                if changed,host.linked{publish()}
                return
            }
        }else if phase=="quiet_focus_shield",let parsedShield=FocusShieldArbiter.parse(value){
            let changed = quietFocusShield != parsedShield
            quietFocusShield=parsedShield
            if let existing = goalDigest {
                goalDigest = GoalDigestArbiter.evaluate(digest: existing, focusShield: quietFocusShield, gameShield: gameShield)
            }
            if phase=="quiet_focus_shield"{
                if changed,host.linked{publish()}
                return
            }
        }
        if let rawRecipes=value["pinned_recipes"] ?? value["goal_recipes"]{
            let parsed=GoalRecipeGuard.parseRecipes(rawRecipes)
            pinnedRecipes=parsed.isEmpty ? nil:parsed
            if phase=="goal_recipes"{
                if host.linked{publish()}
                return
            }
        }
        if let rawCont=value["session_continuity"] as? [String:Any],
           let parsedCont=SessionContinuityBroker.parseCard(rawCont){
            sessionContinuity=parsedCont
            if phase=="session_continuity"{
                if host.linked{publish()}
                return
            }
        }else if phase=="session_continuity",let parsedCont=SessionContinuityBroker.parseCard(value){
            sessionContinuity=parsedCont
            if host.linked{publish()}
            return
        }
        if phase=="failed" || phase=="error"{
            if let pre=value["failure_autopsy"] as? [String:Any],let parsed=FailureAutopsyEngine.parsePreBuilt(pre){
                failureAutopsy=parsed
            }else{
                let code=value["error_code"] as? String ?? value["code"] as? String ?? phase
                let msg=value["message"] as? String ?? value["detail"] as? String ?? value["error"] as? String ?? ""
                let committing=(activeHoldID != nil) || (value["committing_step"] as? Bool == true)
                let tool=value["tool"] as? String ?? value["tool_name"] as? String
                let stepIdx=(value["step"] as? NSNumber)?.intValue ?? goalStep ?? 0
                failureAutopsy=FailureAutopsyEngine.diagnose(
                    errorCode:code,
                    rawMessage:msg,
                    committingStep:committing,
                    toolName:tool,
                    stepIndex:stepIdx
                )
            }
            if host.linked{publish()}
            return
        }
        if let rawVoice = value["voice_partial_bind"] as? [String:Any] ?? value["partial_target"] as? [String:Any] {
            let parsedVoice = VoicePartialTelemetryParser.parse(rawVoice)
            let changed = voiceLiveTelemetry != parsedVoice
            voiceLiveTelemetry = parsedVoice
            if phase == "voice_partial_bind" || phase == "partial_target" {
                if changed, host.linked { publish() }
                return
            }
        } else if phase == "voice_partial_bind" || phase == "partial_target" {
            let parsedVoice = VoicePartialTelemetryParser.parse(value)
            let changed = voiceLiveTelemetry != parsedVoice
            voiceLiveTelemetry = parsedVoice
            if changed, host.linked { publish() }
            return
        }
        if let rawSpeed = value["local_speedometer"] as? [String:Any] ?? value["local_model_scorecard"] as? [String:Any] {
            if let parsedSpeed = LocalSpeedometerParser.parse(rawSpeed) {
                let changed = localSpeedometer != parsedSpeed
                localSpeedometer = parsedSpeed
                if parsedSpeed.tokensPerSec > 0 {
                    tpsTrendHistory.append(parsedSpeed.tokensPerSec)
                    if tpsTrendHistory.count > GrowthCardParser.maxTrendPoints {
                        tpsTrendHistory.removeFirst(tpsTrendHistory.count - GrowthCardParser.maxTrendPoints)
                    }
                }
                if let synth = GrowthCardParser.synthesize(efficiency: efficiencySummary, speedometer: parsedSpeed, trendHistory: tpsTrendHistory) {
                    growthCard = synth
                }
                if phase == "local_speedometer" || phase == "local_model_scorecard" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        } else if phase == "local_speedometer" || phase == "local_model_scorecard",
                  let parsedSpeed = LocalSpeedometerParser.parse(value) {
            let changed = localSpeedometer != parsedSpeed
            localSpeedometer = parsedSpeed
            if parsedSpeed.tokensPerSec > 0 {
                tpsTrendHistory.append(parsedSpeed.tokensPerSec)
                if tpsTrendHistory.count > GrowthCardParser.maxTrendPoints {
                    tpsTrendHistory.removeFirst(tpsTrendHistory.count - GrowthCardParser.maxTrendPoints)
                }
            }
            if let synth = GrowthCardParser.synthesize(efficiency: efficiencySummary, speedometer: parsedSpeed, trendHistory: tpsTrendHistory) {
                growthCard = synth
            }
            if changed, host.linked { publish() }
            return
        }
        if value["game_shield"] != nil || value["windows_game_shield"] != nil || value["game_shield_active"] != nil || phase == "game_shield" || phase == "windows_game_shield" {
            let parsedGame = GameShieldParser.parse(value)
            let changed = gameShield != parsedGame
            gameShield = parsedGame
            if let existing = goalDigest {
                goalDigest = GoalDigestArbiter.evaluate(digest: existing, focusShield: quietFocusShield, gameShield: gameShield)
            }
            if phase == "game_shield" || phase == "windows_game_shield" {
                if changed, host.linked { publish() }
                return
            }
        }
        if value["goal_digest"] != nil || value["completion_digest"] != nil || phase == "goal_digest" || phase == "completion_digest" {
            let parsedDigest = GoalDigestArbiter.parse(value, focusShield: quietFocusShield, gameShield: gameShield)
            let changed = goalDigest != parsedDigest
            goalDigest = parsedDigest
            if phase == "goal_digest" || phase == "completion_digest" {
                if changed, host.linked { publish() }
                return
            }
        }
        if value["change_diff"] != nil || value["what_changed"] != nil || value["rollback_sheet"] != nil || phase == "change_diff" || phase == "what_changed" || phase == "rollback_sheet" {
            let parsedDiff = ChangeDiffBroker.parse(value)
            let changed = changeDiff != parsedDiff
            changeDiff = parsedDiff
            if phase == "change_diff" || phase == "what_changed" || phase == "rollback_sheet" {
                if changed, host.linked { publish() }
                return
            }
        }
        if value["duplex_voice_rail"] != nil || value["barge_in_rail"] != nil || value["full_duplex"] != nil || phase == "duplex_voice_rail" || phase == "barge_in_rail" || phase == "full_duplex" {
            let parsedRail = DuplexVoiceRailArbiter.parse(value, focusShield: quietFocusShield, gameShield: gameShield)
            let changed = duplexVoiceRail != parsedRail
            duplexVoiceRail = parsedRail
            if phase == "duplex_voice_rail" || phase == "barge_in_rail" || phase == "full_duplex" {
                if changed, host.linked { publish() }
                return
            }
        }
        if value["growth_card"] != nil || value["visual_progress"] != nil || value["speedometer_growth"] != nil || phase == "growth_card" || phase == "visual_progress" || phase == "speedometer_growth" {
            let parsedGrowth = GrowthCardParser.parse(value)
            let changed = growthCard != parsedGrowth
            growthCard = parsedGrowth
            if phase == "growth_card" || phase == "visual_progress" || phase == "speedometer_growth" {
                if changed, host.linked { publish() }
                return
            }
        }
        if value["privacy_drawer"] != nil || value["privacy_shield"] != nil || value["privacy_wipe"] != nil || phase == "privacy_shield" || phase == "privacy_wipe" {
            if let parsedPrivacy = PrivacyShieldDrawerArbiter.parse(value) {
                let changed = privacyDrawer != parsedPrivacy
                privacyDrawer = parsedPrivacy
                privacyZeroRetention = parsedPrivacy.zeroRetention
                privacyRedactions = max(privacyRedactions ?? 0, parsedPrivacy.redactionsTotal)
                if phase == "privacy_shield" || phase == "privacy_wipe" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        }
        if value["model_switcher"] != nil || value["universal_model_switcher"] != nil || value["model_catalog"] != nil || value["effort_tier"] != nil || phase == "model_switcher" || phase == "model_catalog" {
            if let parsedSwitcher = ModelEffortSwitcherBroker.parse(value) {
                let changed = modelSwitcher != parsedSwitcher
                modelSwitcher = parsedSwitcher
                if phase == "model_switcher" || phase == "model_catalog" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        }
        if value["stream_health"] != nil || value["video_cadence"] != nil || value["latency_governor"] != nil || value["live_compactor"] != nil || phase == "stream_health" || phase == "video_cadence" {
            if let parsedStream = StreamHealthStripArbiter.parse(value) {
                let changed = streamHealth != parsedStream
                streamHealth = parsedStream
                if phase == "stream_health" || phase == "video_cadence" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        }
        if value["action_timeline"] != nil || value["step_timeline"] != nil || value["step_recovery"] != nil || phase == "action_timeline" || phase == "step_timeline" {
            if let parsedTimeline = ActionTimelineArbiter.parse(value) {
                let changed = actionTimeline != parsedTimeline
                actionTimeline = parsedTimeline
                if phase == "action_timeline" || phase == "step_timeline" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        }
        if value["commit_gate"] != nil || value["commit_gate_preview"] != nil || phase == "commit_gate" {
            let nowMs = RemoteQuickSequencer.currentEpochMs()
            if let parsedGate = CommitGatePreviewArbiter.parse(value, nowMs: nowMs) {
                let changed = commitGate != parsedGate
                commitGate = parsedGate
                if phase == "commit_gate" {
                    if changed, host.linked { publish() }
                    return
                }
            } else if phase == "commit_gate" && value["clear"] as? Bool == true {
                if commitGate != nil {
                    commitGate = nil
                    if host.linked { publish() }
                }
                return
            }
        }
        if value["local_vs_cloud"] != nil || value["speed_savings"] != nil || value["local_cloud_comparison"] != nil || phase == "local_vs_cloud" || phase == "speed_savings" {
            if let parsedCmp = LocalVsCloudPillArbiter.parse(value) {
                let changed = localVsCloud != parsedCmp
                localVsCloud = parsedCmp
                if phase == "local_vs_cloud" || phase == "speed_savings" {
                    if changed, host.linked { publish() }
                    return
                }
            }
        }
        if phase=="complete"{
            if failureAutopsy != nil || voiceLiveTelemetry != nil{
                failureAutopsy=nil
                voiceLiveTelemetry=nil
                if host.linked{publish()}
            }
        }
        if phase=="hold"{
            let state=value["state"] as? String ?? ""
            if state=="counting"{
                let explicit=(value["hold_id"] as? NSNumber)?.uint64Value ?? 0
                let hid:UInt64
                if explicit>0{hid=explicit}
                else if let cur=activeHoldID{hid=cur}
                else{hid=nextHoldSeq;nextHoldSeq &+= 1}
                let changedHold=activeHoldID != hid
                activeHoldID=hid
                remoteGuard.setActiveHold(hid)
                if changedHold{syncHoldToHub(hid)}
                let left=max(1,(value["left"] as? NSNumber)?.intValue ?? 5)
                let nowMs=UInt64(Date().timeIntervalSince1970*1000.0)
                holdUntilMs=nowMs+UInt64(left)*1000
                let verb=value["verb"] as? String ?? "Confirming"
                let what=value["what"] as? String ?? ""
                holdSummary=what.isEmpty ? verb:"\(verb): \(String(what.prefix(48)))"
                if host.linked{publish()}
            }else if ["released","held","done","failed","idle"].contains(state){
                if activeHoldID != nil{
                    activeHoldID=nil;holdUntilMs=nil;holdSummary=nil
                    remoteGuard.setActiveHold(nil)
                    syncHoldToHub(0)
                    if host.linked{publish()}
                }
            }
            return
        }
        if let rawHeal = value["fleet_heal_cards"] ?? value["heal_cards"] {
            let parsed = FleetAutoHealManager.parseHealCards(rawHeal)
            fleetHealCards = parsed.isEmpty ? nil : parsed
            if !parsed.isEmpty {
                fleetOkCount = parsed.filter(\.isHealthy).count
                fleetWarnCount = parsed.filter { !$0.isHealthy }.count
            }
            if phase == "fleet_auto_heal" || phase == "fleet_heal_cards" {
                if host.linked { publish() }
                return
            }
        }
        if phase=="fleet_drawer"{
            let rows=FleetPeerRow.parseDrawer(value)
            if !rows.isEmpty{
                let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
                let hubVer = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.84.0"
                fleetNodes=rows.prefix(8).map{row in
                    let normGrade=row.grade=="healthy" ? "healthy":(row.palette=="pilotViolet" ? "degraded":"offline")
                    return RemoteFleetNode(name:row.name,os:row.os,grade:normGrade,version:nil,latencyMs:nil,fixHint:row.repairCommand)
                }
                if value["fleet_heal_cards"] == nil && value["heal_cards"] == nil {
                    fleetHealCards = rows.prefix(8).map { row in
                        let obs = RemotePeerObservation(
                            nodeID: row.id,
                            displayName: row.name,
                            os: RemotePeerOS.parse(row.os),
                            state: FleetAutoHealManager.inferState(grade: row.grade),
                            localVersion: nil,
                            hubVersion: hubVer
                        )
                        return fleetAutoHeal.diagnose(obs, nowMs: nowMs)
                    }
                }
                fleetOkCount=rows.filter{$0.grade=="healthy"}.count
                fleetWarnCount=rows.filter{$0.grade != "healthy"}.count
                if host.linked{publish()}
            }
            return
        }
        if phase=="goal_progress"{
            let goal=GoalProgressState.parse(value)
            goalID = goal.goalId.isEmpty ? nil : goal.goalId
            goalTitle = goal.title.isEmpty ? nil : String(goal.title.prefix(80))
            goalState = goal.state
            goalStepLabel = goal.stepLabel.isEmpty ? nil : String(goal.stepLabel.prefix(72))
            goalElapsed = goal.elapsedSeconds > 0 ? goal.elapsedSeconds : nil
            goalRecent = goal.recent.isEmpty ? nil : Array(goal.recent.prefix(4))
            if let rawConstraints = value["constraints"] as? [String], !rawConstraints.isEmpty {
                goalConstraints = Array(rawConstraints.prefix(4).map { String($0.prefix(96)) })
            }
            recentGoals = goal.recentGoals.isEmpty ? nil : goal.recentGoals.prefix(5).map {
                RemoteGoalReceipt(goalID: $0.goalId, label: $0.label, badge: $0.badge, canZeroTokenReplay: $0.canZeroTokenReplay)
            }
            goalStep = goal.total > 0 ? goal.step : nil
            goalTotal = goal.total > 0 ? goal.total : nil
            goalPauseReason = goal.pauseReason
            goalCanUndo = goal.canUndo
            privacyRedactions = goal.privacyRedactions
            if let zr = value["zero_retention"] as? Bool { privacyZeroRetention = zr }
            let eff = !goal.weeklyBadge.isEmpty ? goal.weeklyBadge : goal.efficiencyFooter
            efficiencyBadge = eff.isEmpty ? nil : eff
            if let effDict = value["efficiency"] as? [String: Any],
               let parsedEff = RemoteHubTelemetryParser.parseGoalEfficiency(effDict) {
                efficiencySummary = parsedEff
                if !parsedEff.savingsPill.isEmpty { localSavingsPill = parsedEff.savingsPill }
                if let speed = LocalSpeedometerParser.parse(effDict) {
                    localSpeedometer = speed
                }
            }
            if let pre = value["failure_autopsy"] as? [String: Any], let parsed = FailureAutopsyEngine.parsePreBuilt(pre) {
                failureAutopsy = parsed
            } else if goal.state == "failed" || (goal.state == "paused" && goal.pauseReason != nil) {
                let code = value["error_code"] as? String ?? goal.state
                let msg = goal.pauseReason ?? goal.stepLabel
                let committing = (activeHoldID != nil) || (value["committing_step"] as? Bool == true)
                failureAutopsy = FailureAutopsyEngine.diagnose(
                    errorCode: code,
                    rawMessage: msg,
                    committingStep: committing,
                    toolName: value["tool_name"] as? String,
                    stepIndex: goal.step
                )
            } else if goal.state == "running" {
                failureAutopsy = nil
                goalDigest = nil
            } else if goal.state == "completed" {
                failureAutopsy = nil
                if value["goal_digest"] == nil && value["completion_digest"] == nil && !goal.title.isEmpty {
                    let doneLine = goal.recent.last ?? "Finished \(goal.total) step\(goal.total == 1 ? "" : "s")."
                    let replayable = goal.recentGoals.first(where: { $0.goalId == goal.goalId })?.canZeroTokenReplay ?? false
                    goalDigest = GoalDigestArbiter.parse([
                        "goal_id": goal.goalId.isEmpty ? "goal-done" : goal.goalId,
                        "headline": "Done: \(goal.title)",
                        "summary_line": doneLine,
                        "steps_completed": max(goal.step, goal.total),
                        "elapsed_seconds": goal.elapsedSeconds,
                        "can_undo": goal.canUndo,
                        "can_zero_token_replay": replayable,
                    ], focusShield: quietFocusShield, gameShield: gameShield)
                }
            }
            if !goal.fleet.isEmpty {
                let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
                let hubVer = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.84.0"
                fleetOkCount = goal.fleet.filter { $0.grade == "healthy" }.count
                fleetWarnCount = goal.fleet.filter { $0.grade != "healthy" }.count
                fleetNodes = goal.fleet.prefix(8).map { node in
                    let normGrade = node.grade == "healthy" ? "healthy" : (node.grade == "version_drift" || node.grade == "tcc_degraded" ? "degraded" : "offline")
                    return RemoteFleetNode(
                        name: node.name,
                        os: node.os,
                        grade: normGrade,
                        version: node.version.isEmpty ? nil : node.version,
                        latencyMs: nil,
                        fixHint: node.fixHint
                    )
                }
                if value["fleet_heal_cards"] == nil && value["heal_cards"] == nil {
                    fleetHealCards = goal.fleet.prefix(8).map { node in
                        let obs = RemotePeerObservation(
                            nodeID: GoalRecipeGuard.sanitizeID(node.name),
                            displayName: node.name,
                            os: RemotePeerOS.parse(node.os),
                            state: FleetAutoHealManager.inferState(grade: node.grade),
                            localVersion: node.version.isEmpty ? nil : node.version,
                            hubVersion: hubVer
                        )
                        return fleetAutoHeal.diagnose(obs, nowMs: nowMs)
                    }
                }
            }
            if host.linked,let summary=goal.pillSummary{
                let urgent = goal.pauseReason != nil || goal.state == "paused" || goal.state == "stopped"
                let now = CACurrentMediaTime()
                if urgent || (now - lastGoalMirrorPush) >= 1.0 {
                    lastGoalMirrorPush = now
                    title=goal.pauseReason != nil ? "Paused":"Step \(goal.step)/\(goal.total)"
                    message=summary
                    publish()
                }
            }
            return
        }
        if phase=="zoom"{zoom(ZoomCrop.rect(value));return}
        if phase=="mark"{marked(value);return}
        if actions.enabled{follow(phase,value)}
        guard actions.enabled,let action=actions.observe(phase,value,now:CACurrentMediaTime()) else{return}
        display(action)
    }
    private func display(_ action:StreamAction){
        guard let stream,stream.isActive,let view=control.visibleBounds(stream) else{return}
        let last=cueNumber
        cue(action.kind,at:action.point,rect:action.rect,in:view)
        if last != cueNumber{publish()}
    }
    private var heartbeat:Task<Void,Never>?
    private var preparing:Task<Void,Never>?
    private var lastStatus=Data()
    private var sentCatalog:RemoteModels?
    private var speechID:UInt64=0
    private var notice="",noticeUntil=0.0
    private var name="Mac"
    private var title="Ready",message=""
    private var lease:NSObjectProtocol?
    private var prompt="",reply=""
    private var questions=PhoneQuestions()
    private var lastAction:Double=0
    private var linkEnabled:Bool{owner?.connected==true && owner?.presence.held==false}
    private var desktop:Bool{owner?.workSession.phase.available==true && RemoteInput.consoleReady}
    private func canDirect(onDesktop ready:Bool)->Bool{
        steering == .active && access.commands && linkEnabled && (ready || access == .tasks)
    }
    private var available:Bool{canDirect(onDesktop:desktop)}
    private func canControl(onDesktop ready:Bool)->Bool{
        ready && access.input && stream?.isActive==true && canDirect(onDesktop:ready) && AXIsProcessTrusted()
    }
    private var liveControl:Bool{canControl(onDesktop:desktop)}
    var banner:String{
        switch host.phase{
        case .idle:
            if case .unavailable(let reason)=restore{
                switch reason{
                case .locked:return "Unlock the Mac to use this pairing."
                case .absent,.invalid:return "Pair this iPhone again. Its saved link is missing."
                default:return "Can’t reach the saved pairing. Try Resume link."
                }
            }
            return pairing.saved ? "iPhone saved. Resume to take new tasks.":"Use your phone to steer Pilot over Tailscale."
        case .starting:return host.pairing == .saved ? "Reconnecting over Tailscale…":"Opening a private link…"
        case .offering:return host.pairing == .pairedPhone ? "Enter the six digits on the paired iPhone.":"Scan or paste the private link within three minutes."
        case .joined:
            if let stream{return "iPhone connected · "+stream.quality}
            return "iPhone connected · "+(access == .tasks ? "Pilot tasks":"Preparing the screen")
        case .reconnect:return host.pairing == .saved ? "iPhone saved. Tap this Mac in Pilot Remote.":"Phone away. Reconnect in Pilot Remote within 30 minutes."
        case .failed(let why):return why
        }
    }
    private static let qrContext=CIContext()
    static func code(_ offer:Invitation)->CGImage?{
        let qr=CIFilter.qrCodeGenerator()
        qr.message=Data(offer.encoded.utf8);qr.correctionLevel="M"
        guard let pixels=qr.outputImage else{return nil}
        let large=pixels.transformed(by:.init(scaleX:6,y:6))
        let box=large.extent.insetBy(dx:-30,dy:-30)
        let result=large.composited(over:CIImage(color:.white).cropped(to:box))
        return qrContext.createCGImage(result,from:box)
    }
    func start(_ app:Controller,mode:Access,detail:PictureDetail,preparedName:String?=nil,remember:Bool=false,resuming:Invitation?=nil){
        guard !host.open else{return}
        cancelRestore()
        owner=app;access=mode;self.detail=detail;steering = app.presence.held ? .paused : .active
        app.models.onLocalModelsUpdated={ [weak self] in self?.syncLocalModelsFromPanel() }
        control.cue={ [weak self] kind,p,rect,frame in self?.cue(kind,at:p,rect:rect,in:frame) }
        host.trustChanged={ [weak self] in self?.publish();self?.owner?.models.shell.devices.update() }
        host.changed={ [weak self] state in self?.change(state) }
        host.receive={ [weak self] kind,data in self?.accept(kind,data) }
        name=String((Host.current().localizedName ?? "Mac").prefix(36))
        #if PILOT_REMOTE_PROOF
        if app.diagnostics.enabled{name="Pilot Lab"}
        #endif
        guard app.connected,desktop,!app.presence.held else{host.end("Resume Pilot on this Mac first.");return}
        if mode.target != nil && !CGPreflightScreenCaptureAccess(){host.end("Allow screen recording in Privacy first.");if !app.diagnostics.enabled{app.access.request(.vision)};return}
        if mode.input && !AXIsProcessTrusted(){host.end("Allow Accessibility in Privacy first.");if !app.diagnostics.enabled{app.access.request(.control)};return}
        if lease==nil{
            lease=DistributedNotificationCenter.default().addObserver(forName:.init("com.apple.screenIsLocked"),object:nil,queue:.main){[weak self] _ in
                MainActor.assumeIsolated{self?.desktopUnavailable()}
            }
        }
        if let saved=resuming,mode == .tasks{
            name=saved.name
            if saved.durable{host.restore(pairing,card:saved)}
            else{host.restoreOffer(pairing,card:saved)}
        }else if let preparedName,mode == .tasks{
            name=preparedName
            host.begin(name:name,pairing:.pairedPhone,remember:pairing)
        }else{host.begin(name:name,remember:mode == .tasks && remember ? pairing:nil)}
    }
    func desktopUnavailable(){
        if let owner{owner.controlPreview.clear(in:owner)}
        guard host.open else{return}
        releasePicker();stopReview();sessionView=nil
        if host.pairing == .saved{
            endView()
            control.clear();speechID=0;publish()
        }
        else if access != .tasks || (!host.linked && host.pairing == .scan){end("Link closed when this desktop locked.")}
        else{control.clear();speechID=0;publish()}
    }
    func end(_ reason:String?=nil,quitting:Bool=false){
        cancelRestore()
        steering = .active
        framing = .whole
        host.end(reason,quitting:quitting)
        if let lease{DistributedNotificationCenter.default().removeObserver(lease);self.lease=nil}
    }
    private func change(_ state:PhoneHost.Phase){
        if let owner{owner.controlPreview.clear(.phone,in:owner)}
        heartbeat?.cancel();heartbeat=nil
        releasePicker();stopReview();clearMedia();speechID=0;sessionView=nil
        if host.pairing == .saved{access = .tasks}
        lastStatus.removeAll();sentCatalog=nil;sentPicture=nil;notice="";noticeUntil=0
        awayExpiry?.cancel();awayExpiry=nil
        if !host.open || host.pairing != .saved || access != .tasks {
            clearConversation()
        }else if !host.linked && questions.current>0{
            // No transcript on disk. Only the same authenticated task device
            // may retrieve the last answer after a brief network interruption.
            awayExpiry=Task{[weak self] in
                try? await Task.sleep(for:.seconds(900))
                guard !Task.isCancelled, let self,!self.host.linked else{return}
                self.clearConversation()
            }
        }
        guard let app=owner else{return}
        if !host.open{app.status.button?.toolTip="CircuitPaw Pilot"}
        else if host.linked{app.status.button?.toolTip="iPhone connected. End the link in Devices."}
        app.models.shell.devices.update()
        if !host.open{
            if let lease{DistributedNotificationCenter.default().removeObserver(lease);self.lease=nil}
            return
        }
        guard state == .joined else{return}
        if access.commands && steering == .active{app.providers.prepareForRequest(app)}
        if access.target != nil{startMedia()}else{reviewAccess()}
        refreshHubTelemetryIfNeeded(force:false)
        heartbeat=Task{[weak self] in
            while !Task.isCancelled{
                self?.check()
                try? await Task.sleep(for:.milliseconds(500))
            }
        }
        publish(completed:questions.latest)
    }
    func permissionsChanged(){
        guard host.linked else{return}
        if access.target != nil && !usingPickedWindow && owner?.access.appReady(.vision) != true{
            mediaUnavailable("Screen Recording was turned off.");return
        }
        publish()
    }
    private func check(){
        guard host.linked else{return}
        if steering != .active{publish();return}
        if owner?.presence.held==true{interrupted("Stopped");return}
        // The engine reconnecting is a moment to wait out, not to hang up.
        guard linkEnabled else{publish();return}
        if access.target != nil && !desktop{desktopUnavailable();return}
        stream?.refresh(onlyIfIdle:true)
        refreshHubTelemetryIfNeeded(force:false)
        publish()
    }
    func update(_ label:String,_ detail:String){
        guard acceptingReply else{return}
        // Never replace a settled reply with an unrelated local event.
        guard questions.active else{
            if questions.current==0 && speechID==0 {publish()}
            return
        }
        if label=="Ready" || label=="Listening"{return}
        title=String(label.prefix(90));message=String(detail.prefix(1800))
        publish()
    }
    func finish(_ label:String,_ text:String,_ result:RemoteAnswer.Result,controlMicros:Int?=nil){
        guard acceptingReply,let wire=questions.activeWire,let done=questions.settle(text.isEmpty ? label:text,result:result,controlMicros:controlMicros) else{return}
        RunMonitor.shared.answered(wire,done)
        title=String(label.prefix(90));message="";reply=done.text
        if result == .blocked || result == .interrupted{picture=nil}
        if result == .answer || result == .applied{failureAutopsy=nil}
        publish(completed:done)
    }
    func finish(_ item:WritingDesk.Item)->Bool{
        guard host.linked,access.commands,questions.isOlder(item.id) else{return false}
        if item.state == .ready || item.state == .unchanged{
            publish(completed:questions.answer(item.body,wire:item.id))
        }
        return true
    }
    func answer(_ text:String){
        guard !text.isEmpty else{return}
        finish("Answer ready",text,.answer)
    }
    /// The question being worked on now.
    var askedWire:UInt64?{questions.activeWire}
    /// Answers one question by name. A later one may be on screen by now.
    func answer(_ text:String,wire:UInt64?){
        guard let wire,!questions.owns(wire) else{return answer(text)}
        if host.linked,access.commands,let late=questions.answer(text,wire:wire){publish(completed:late)}
    }
    private func flash(_ note:String){
        notice=note;noticeUntil=CACurrentMediaTime()+2
        publish()
    }
    func guidesChanged(){
        guard host.linked,steering == .active,stream?.isActive==true else{return}
        publish()
    }
    // ScreenCaptureKit sends the chosen window without Pilot's own panels.
    // Scope geometry to that exact source even when another window overlaps.
    private func outlines(_ deck:GuideDeck,onDesktop ready:Bool)->[RemoteMark]?{
        guard !deck.outlines.isEmpty,let stream,stream.isActive,steering == .active,ready,
              let view=control.visibleBounds(stream) else{return nil}
        let list=deck.outlines.compactMap{mark -> RemoteMark? in
            if case .window(let id,let pid)=stream.screen {
                guard mark.window==id,mark.pid==pid else{return nil}
            }
            return RemoteMark(id:mark.id,shape:mark.ring ? .ring:.brackets,rect:mark.frame,inside:view)
        }
        return list.isEmpty ? nil:Array(list.suffix(8))
    }
    func phoneControlChanged(){publish()}
    private func publish(completed:RemoteAnswer?=nil){
        guard let app=owner,host.linked else{return}
        // One console read per status. No cached grant crosses packets or
        // authorizes input. The input path checks the live session again.
        let ready=desktop
        let direct=canDirect(onDesktop:ready)
        let controlAllowed=canControl(onDesktop:ready)
        let view=viewState(onDesktop:ready)
        let media=ready && stream?.isActive==true
        let paused = steering != .active
        let save=direct && app.shelf.canSave && !reply.isEmpty && app.shelf.text==reply
        let label=paused ? "Tasks paused":controlAllowed ? "Live control":access == .tasks ? (ready ? "Pilot tasks":"Background only"):"View only"
        let note=noticeUntil>CACurrentMediaTime() ? notice:reply.isEmpty ? message:""
        let active=AgentDirectory.names.filter{app.models.directory.entry($0.0).connected}.map{$0.1}
        let provider:RemoteWorker
        let detail:String
        switch app.agent{
        case .connecting:provider = .connecting;detail="Connecting to \(app.payer.product)"
        case .ready,.working,.review:provider = .connected;detail="\(app.payer.product) ready"
        case .local:
            if app.providers.choice.startup == .automatic,case .unavailable(let why)=app.providers.state {
                provider = .offline;detail=why
            }else{provider = .onDevice;detail="Local tasks only"}
        }
        let menu=access.commands && !paused && (provider == .connected || app.diagnostics.enabled) ? app.models.phoneCatalog:nil
        let models=menu?.items.map(\.id) ?? []
        var data=RemoteStatus(device:name,state:label,
            activity:paused ? "Stopped":access.commands ? title:"Watching \(name)",
            note:paused ? "Resume when you’re ready for a new task.":access.commands ? note:"Your Mac controls this view.",
            prompt:access.commands ? prompt:"",reply:access.commands ? reply:"",
            canSave:save,canShorten:save && LocalWriter.available,
            tasksOnly:access == .tasks,
            model:access.commands ? app.models.phoneChoice:"",
            canDirect:direct,canControl:controlAllowed,
            aspect:stream?.aspect ?? 1.6,quality:stream?.quality ?? (access == .tasks ? "You can still give Pilot a task.":"Waiting for the Mac."),
            media:media,agents:access.commands ? active:[],models:access.commands ? models:[],
            turn:access.commands ? questions.current:nil,completed:access.commands ? completed:nil,
            catalog:menu == sentCatalog ? nil:menu,
            pairing:host.persistence,provider:access.commands ? provider:nil,
            providerDetail:access.commands ? detail:nil,handledBy:access.commands && !prompt.isEmpty ? (handledBy=="On this Mac" ? name:handledBy):nil,
            processing:access.commands && !paused && processing,canResume:steering == .paused,conversation:conversation,
            focus:media && !paused && CACurrentMediaTime()<cueDeadline ? latestCue:nil,
            marks:outlines(app.guides,onDesktop:ready),
            followsActions:media ? true:nil,viewState:view,viewHold:view == .permission ? viewHold:nil,macBuild:PilotBuild.installed,
            controlSetup:view == .preview && chosenView.0.input ? true:nil,numbered:access.commands,ticket:access.commands ? questions.ticket:nil,
            screen:media ? screenName:nil,hands:media ? true:nil,quickEar:true,
            phoneControl:app.phoneControl.state.code,phoneVia:app.phoneControl.via,zoomed:media && stream?.zoomed==true ? true:nil,
            phoneTarget:true,
            goalStep:goalStep,goalTotal:goalTotal,pauseReason:goalPauseReason,canUndo:goalCanUndo,
            fleetOk:fleetOkCount,fleetWarn:fleetWarnCount,
            sessionEpoch:remoteGuard.sessionEpoch,
            activeHoldID:activeHoldID,holdUntilMs:holdUntilMs,holdSummary:holdSummary,
            goalID:goalID,goalTitle:goalTitle,goalState:goalState,goalStepLabel:goalStepLabel,
            goalElapsed:goalElapsed,goalRecent:goalRecent,goalConstraints:goalConstraints,
            recentGoals:recentGoals,fleetNodes:fleetNodes,
            privacyRedactions:privacyRedactions,privacyZeroRetention:privacyZeroRetention,
            efficiencyBadge:efficiencyBadge,
            localModels:localModels,activeLocalModelKey:activeLocalModelKey,
            localFellBackFromPin:localFellBackFromPin,localSavingsPill:localSavingsPill,
            efficiencySummary:efficiencySummary,failureAutopsy:failureAutopsy,
            quietFocusShield:quietFocusShield,
            pinnedRecipes:pinnedRecipes,sessionContinuity:sessionContinuity,
            fleetHealCards:fleetHealCards,
            voiceLiveTelemetry:voiceLiveTelemetry,localSpeedometer:localSpeedometer,
            gameShield:gameShield,goalDigest:goalDigest,changeDiff:changeDiff,
            duplexVoiceRail:duplexVoiceRail,growthCard:growthCard,
            privacyDrawer:privacyDrawer,
            modelSwitcher:modelSwitcher ?? ModelEffortSwitcherBroker.synthesize(
                localModels:localModels,
                speedometer:localSpeedometer,
                catalogModels:models,
                activeModel:access.commands ? app.models.phoneChoice : nil,
                existing:nil
            ),
            streamHealth:streamHealth,
            actionTimeline:actionTimeline,
            commitGate:commitGate.map { CommitGatePreviewArbiter.resolveExpiry($0, nowMs: RemoteQuickSequencer.currentEpochMs()) },
            localVsCloud:localVsCloud)
        if access.commands,!paused,let picture,picture != sentPicture{data.picture=picture}
        let encoder=JSONEncoder();encoder.outputFormatting=[.sortedKeys]
        guard var status=try? encoder.encode(data) else{return}
        if status.count>LinkPacket.status.maxLength && data.picture != nil{
            data.picture=nil
            guard let compact=try? encoder.encode(data) else{return}
            status=compact
        }
        guard status != lastStatus,status.count<=LinkPacket.status.maxLength else{return}
        if let image=data.picture{sentPicture=image}
        if picture==nil{sentPicture=nil}
        sentCatalog=menu;lastStatus=status;host.send(.status,status)
    }
    private func accept(_ kind:LinkPacket,_ data:Data){
        guard let app=owner,host.linked else{return}
        if kind == .credit{
            if (8...9).contains(data.count),let n=data.pilotRead(UInt64.self,0){stream?.confirm(n,submitted:data.count==8 || data.last==1)}
            return
        }
        if kind == .refresh{stream?.refresh();return}
        if kind == .view{viewRequest(data);return}
        guard access.commands else{return}
        if kind == .release,data.isEmpty,host.pairing == .saved || access == .tasks{clearConversation();return}
        if kind == .forget,host.pairing == .saved,data.isEmpty{forget();return}
        if kind == .resume,steering == .paused,host.pairing == .saved,access == .tasks,data.isEmpty {
            steering = .resuming
            app.wire.send(["kind":"resume"])
            return
        }
        if kind == .quickCommand{
            guard let pkt=try? JSONDecoder().decode(RemoteQuickCommand.self,from:data) else{return}
            let ack=handleRemoteQuickCommand(
                deviceID:pkt.deviceID,
                sessionEpoch:pkt.sessionEpoch,
                cmdSeq:pkt.cmdSeq,
                sentMs:pkt.sentMs,
                command:pkt.command,
                steerText:pkt.steerText,
                holdID:pkt.holdID
            )
            host.send(.quickAck,Data(ack.utf8))
            if pkt.command.trimmingCharacters(in:.whitespacesAndNewlines).lowercased()=="stop"{
                activeHoldID=nil;holdUntilMs=nil;holdSummary=nil
            }
            publish()
            return
        }
        if kind == .handoffItem{
            guard let item=try? JSONDecoder().decode(RemoteHandoffItem.self,from:data) else{return}
            let ack=handleRemoteHandoffItem(item)
            if let encoded=try? JSONEncoder().encode(ack),encoded.count<=LinkPacket.handoffAck.maxLength{
                host.send(.handoffAck,encoded)
            }
            publish()
            return
        }
        // Stop means the iPhone's job too.
        if kind == .stop{app.phoneControl.cancelTask()}
        if kind == .stop,steering == .active{
            if host.pairing == .saved {
                steering = .pausing
                releasePicker()
                if usingPickedWindow{stopPickedWindow()}else{endView()}
                app.endSpeech();app.workSession.finishLease()
                app.wire.send(["kind":"pause"])
                publish()
            }else{end();app.stop()}
            return
        }
        guard available else{return}
        switch kind{
        case .point:
            touched=CACurrentMediaTime()
            guard liveControl,let stream,let spot=try? JSONDecoder().decode(RemotePoint.self,from:data) else{return}
            if let said=control.point(spot,in:stream){flash(said)}
        case .scroll:
            touched=CACurrentMediaTime()
            guard liveControl,let stream,let distance=try? JSONDecoder().decode(Int.self,from:data) else{return}
            if control.scroll(distance,in:stream){stream.inputChanged()}
        case .text:
            guard liveControl,let stream,let s=String(data:data,encoding:.utf8) else{return}
            flash(control.insert(s,in:stream))
        case .reply:
            guard let request=try? JSONDecoder().decode(ReplyRequest.self,from:data),!reply.isEmpty,app.shelf.canSave,
                  app.shelf.text==reply,request.matches(reply),!app.writing.showingWork else{flash("The draft changed. Check the latest version first.");return}
            noticeUntil=0
            switch request.action{
            case .save:app.saveDraft()
            case .shorten:if LocalWriter.available{app.shorten()}
            }
            publish()
        case .request,.instruction:
            let incoming=kind == .instruction ? try? JSONDecoder().decode(RemoteInstruction.self,from:data):nil
            if kind == .instruction && incoming==nil{return}
            if let token=incoming?.ticket,questions.contains(token){return}
            guard let s=incoming?.text ?? String(data:data,encoding:.utf8),!s.isEmpty,s.utf8.count<=4000 else{return}
            // A numbered instruction owns its own receipt even when typed
            // right behind another one. Never silently drop a correction.
            if incoming==nil && CACurrentMediaTime()-lastAction<=0.08{return}
            lastAction=CACurrentMediaTime();noticeUntil=0;picture=nil;prompt=s;reply=""
            handledBy="On this Mac"
            let id=DispatchTime.now().uptimeNanoseconds
            RunMonitor.shared.begin(id,origin:.phoneText,reference:incoming?.ticket)
            questions.begin(wire:id,question:s,ticket:incoming?.ticket)
            update("Working",s);app.instruct(s,id:id,fromPhone:true,onPhone:incoming?.phone==true)
        case .model:
            guard let pref=app.models.phonePreference(data) else{flash("That choice changed. Check the model list.");return}
            app.wire.send(["kind":"preference","preference":pref])
        case .speech:
            guard let cmd=try? JSONDecoder().decode(RemoteSpeech.self,from:data),
                  !cmd.text.isEmpty,cmd.text.utf8.count<=4000 else{return}
            if let ticket=cmd.ticket,questions.contains(ticket){return}
            if cmd.quick==true{
                // A head start only: it rings and warms, and records nothing.
                guard !cmd.final else{return}
                if speechID==0{speechID=DispatchTime.now().uptimeNanoseconds;app.artStudio.directed(speechID)}
                guard app.engineMayHearEarly(cmd.text,onPhone:cmd.phone==true) else{return}
                app.controlPreview.update(cmd.text,source:.phone,in:app)
                app.wire.send(["kind":"partial","id":speechID,"text":cmd.text,"voice":true,"origin":"phone","quick":true,"hold":app.holdsEarly])
                return
            }
            if speechID==0{speechID=DispatchTime.now().uptimeNanoseconds;app.artStudio.directed(speechID)}
            RunMonitor.shared.begin(speechID,origin:.phoneVoice,reference:cmd.ticket)
            RunMonitor.shared.heard(speechID,text:cmd.text,final:cmd.final)
            if cmd.final{app.controlPreview.clear(in:app);app.providers.prepareForRequest(app)}
            else if app.engineMayHearEarly(cmd.text,onPhone:cmd.phone==true){app.controlPreview.update(cmd.text,source:.phone,in:app)}
            noticeUntil=0
            if cmd.final{
                picture=nil
                questions.begin(wire:speechID,question:cmd.text,ticket:cmd.ticket)
                prompt=cmd.text;reply="";handledBy="On this Mac"
            }
            // Own the answer before the engine can reply to a fast local
            // command. A partial is only progress, never a finished task.
            update(cmd.final ? "Working":"Listening",cmd.text)
            if cmd.final,app.routePhone(cmd.text,fromPhone:true,onPhone:cmd.phone==true){app.wire.send(["kind":"abandon","id":speechID])
                RunMonitor.shared.finish(speechID,.unverified,"Handed to iPhone control.");speechID=0;return}
            if !cmd.final,!app.engineMayHearEarly(cmd.text,onPhone:cmd.phone==true){return}
            app.wire.send(["kind":cmd.final ? "final":"partial","id":speechID,"text":cmd.text,"voice":true,"origin":"phone","hold":app.holdsEarly])
            if cmd.final{app.activity.receive(["kind":"final","text":cmd.text]);speechID=0}
        default:break
        }
    }
    /// Handles authenticated iPhone/Watch bi-directional quick commands (`UF-17`)
    /// with monotonic replay dedup, 0 ms emergency Stop pierce, and <= 256 B acks.
    func handleRemoteQuickCommand(
        deviceID: String,
        sessionEpoch: UInt64,
        cmdSeq: UInt64,
        sentMs: UInt64,
        command: String,
        steerText: String? = nil,
        holdID: UInt64? = nil,
        nowMs: UInt64? = nil
    ) -> String {
        let now = nowMs ?? UInt64(Date().timeIntervalSince1970 * 1000.0)
        let decision = remoteGuard.process(
            deviceID: deviceID,
            sessionEpoch: sessionEpoch,
            cmdSeq: cmdSeq,
            sentMs: sentMs,
            command: command,
            steerText: steerText,
            holdID: holdID,
            nowMs: now
        )
        switch decision {
        case .executeImmediateStop(let ack):
            if let cg = commitGate, cg.status == "pending" {
                commitGate = CommitGatePreviewArbiter.applyDenied(cg)
            }
            owner?.phoneControl.cancelTask()
            owner?.stop()
            return ack
        case .execute(let cmd, let steer, _, let ack):
            guard let app = owner else { return ack }
            switch cmd {
            case "pause":
                app.wire.send(["kind": "pause"])
            case "resume":
                app.wire.send(["kind": "resume"])
            case "undo":
                app.wire.send(["kind": "undo_last"])
            case "quick_steer", "steer":
                if let text = steer {
                    let id = DispatchTime.now().uptimeNanoseconds
                    app.wire.send(["kind": "final", "id": id, "text": text, "origin": "phone"])
                }
            case "confirm_countdown", "confirm":
                activeHoldID = nil; holdUntilMs = nil; holdSummary = nil
                app.wire.send(["kind": "resume"])
                // Sync Hub active_hold_id + session_epoch via loopback POST /ui/phone-admin,
                // then forward monotonic confirm_countdown to POST /ui/phone-command so Hub `hold::confirm_remote()` fires.
                if let hid = holdID, hid > 0, sentMs > 0 {
                    let port = DevicesPage.configuredHubPort()
                    let forwarder = hubBridgeSequencer
                    if let base = URL(string: "http://127.0.0.1:\(port)") {
                        Task { [weak self] in
                            let hubEpoch = await Task.detached(priority: .userInitiated) { () -> UInt64? in
                                var syncedEpoch: UInt64?
                                if let admin = try? await RemoteHubCommandClient.syncAdmin(
                                    baseURL: base,
                                    bearerToken: nil,
                                    request: RemoteHubAdminRequest(setHoldID: hid)
                                ), let ep = admin.sessionEpoch, ep > 0 {
                                    _ = forwarder.syncEpoch(ep)
                                    syncedEpoch = ep
                                }
                                if let pkt = forwarder.build(.confirmCountdown(holdID: hid)) {
                                    _ = try? await RemoteHubCommandClient.send(baseURL: base, bearerToken: nil, packet: pkt)
                                }
                                return syncedEpoch
                            }.value
                            if let ep = hubEpoch, ep > 0 {
                                self?.syncSessionEpoch(ep)
                            }
                        }
                    }
                }
            case "select_local_model":
                let key = steer ?? ""
                let knownInventory = app.models.localInventorySnapshot?.cards ?? localModels
                let gate = LocalModelSelectionGate.canSelect(key: key, inventory: knownInventory)
                guard gate.allowed else {
                    if gate.status == "local_inventory_not_loaded" {
                        refreshHubTelemetryIfNeeded(force: true)
                    }
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                if app.models.selectLocalModelFromPhone(key, verifiedInventory: knownInventory) {
                    activeLocalModelKey = key.isEmpty ? nil : key
                    if let cards = localModels {
                        localModels = cards.map { card in
                            RemoteLocalModel(
                                key: card.key,
                                badgeLine: card.badgeLine,
                                selectable: card.selectable,
                                isActive: key.isEmpty ? card.isActive : (card.key == key),
                                blockReason: card.blockReason,
                                integrityVerified: card.integrityVerified,
                                provenanceStatus: card.provenanceStatus
                            )
                        }
                    }
                } else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"local_model_not_selectable\"}"
                }
            case "launch_recipe":
                let rawPayload = steer ?? ""
                let parts = rawPayload.split(separator: "|", maxSplits: 1, omittingEmptySubsequences: false)
                let rid = parts.first.map(String.init) ?? ""
                let slotInputs: [String] = parts.count > 1
                    ? parts[1].split(separator: "\u{1f}", omittingEmptySubsequences: false).map(String.init)
                    : []
                guard let recipe = pinnedRecipes?.first(where: { $0.recipeID == rid }) else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"recipe_not_found\"}"
                }
                switch GoalRecipeGuard.prepareLaunch(recipe: recipe, slotInputs: slotInputs) {
                case .ready(let recipeID, let macroID, let validatedSlots, let confirmAt, _):
                    let wireID = DispatchTime.now().uptimeNanoseconds
                    let needsCd = confirmAt != nil
                    app.wire.send([
                        "kind": "final",
                        "id": wireID,
                        "text": recipe.title,
                        "origin": "phone",
                        "recipe_id": recipeID,
                        "macro_id": macroID,
                        "slots": validatedSlots,
                        "zero_token_replay": true,
                        "require_committing_countdown": needsCd,
                        "hold": needsCd,
                    ])
                case .rejected(let reason):
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(reason)\"}"
                }
            case "handoff_session":
                let rawPayload = steer ?? ""
                let parts = rawPayload.split(separator: "@", maxSplits: 1)
                guard parts.count == 2,
                      let targetNode = parts.first.map(String.init),
                      let reqEpoch = UInt64(parts[1]),
                      let continuity = sessionContinuity else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"no_active_continuity_session\"}"
                }
                guard continuity.leaseEpoch == reqEpoch else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"stale_lease_epoch\"}"
                }
                guard continuity.pendingCount > 0 else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"no_pending_steps_left\"}"
                }
                let knownOnline = continuity.availableTargets.contains(targetNode)
                    || (fleetNodes?.contains(where: { GoalRecipeGuard.sanitizeID($0.name) == targetNode && $0.grade == "healthy" }) == true)
                guard knownOnline else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"target_node_offline\"}"
                }
                app.wire.send([
                    "kind": "goal_handoff",
                    "goal_id": continuity.goalID,
                    "target_node": targetNode,
                    "lease_epoch": reqEpoch,
                    "origin": "phone",
                ])
            case "reconnect_fleet_peer":
                let nodeID = GoalRecipeGuard.sanitizeID(steer ?? "")
                guard !nodeID.isEmpty else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"invalid_fleet_node_id\"}"
                }
                guard fleetAutoHeal.requestManualReconnect(nodeID: nodeID, nowMs: now) else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"reconnect_debounced\"}"
                }
                app.wire.send([
                    "kind": "fleet_reconnect",
                    "node_id": nodeID,
                    "origin": "phone",
                ])
                app.wire.send(["kind": "fleet_drawer"])
                let port = DevicesPage.configuredHubPort()
                if let base = URL(string: "http://127.0.0.1:\(port)") {
                    Task { [weak self] in
                        _ = await Task.detached(priority: .userInitiated) {
                            (try? await RemoteHubCommandClient.reconnectFleetPeer(baseURL: base, nodeID: nodeID)) ?? false
                        }.value
                        self?.owner?.models.shell.devices.refreshFleetDrawer(force: true)
                    }
                }
            case "undo_item":
                let itemID = GoalRecipeGuard.sanitizeID(steer ?? "")
                let gate = ChangeDiffBroker.canUndo(itemID: itemID, in: changeDiff)
                guard gate.allowed, let sheet = changeDiff else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "undo_item",
                    "goal_id": sheet.goalID,
                    "item_id": itemID,
                    "origin": "phone",
                ])
                changeDiff = ChangeDiffBroker.markUndone(itemID: itemID, in: sheet)
            case "undo_all":
                let gate = ChangeDiffBroker.canUndoAll(in: changeDiff)
                guard gate.allowed, let sheet = changeDiff else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "undo_all",
                    "goal_id": sheet.goalID,
                    "origin": "phone",
                ])
                changeDiff = ChangeDiffBroker.markAllReversibleUndone(in: sheet)
            case "barge_in":
                app.wire.send([
                    "kind": "barge_in",
                    "origin": "phone",
                    "generation": (duplexVoiceRail?.generation ?? 0) &+ 1,
                ])
                duplexVoiceRail = DuplexVoiceRailArbiter.applyBargeIn(to: duplexVoiceRail)
            case "hold_commit":
                app.wire.send([
                    "kind": "hold_commit",
                    "origin": "phone",
                    "generation": (duplexVoiceRail?.generation ?? 0) &+ 1,
                ])
                duplexVoiceRail = DuplexVoiceRailArbiter.applyHoldCommit(to: duplexVoiceRail)
            case "privacy_wipe":
                app.wire.send([
                    "kind": "privacy_wipe",
                    "origin": "phone",
                ])
                privacyDrawer = PrivacyShieldDrawerArbiter.applyWipe(to: privacyDrawer)
                let port = DevicesPage.configuredHubPort()
                if let url = URL(string: "http://127.0.0.1:\(port)/ui/privacy-wipe") {
                    Task.detached(priority: .userInitiated) {
                        var req = URLRequest(url: url)
                        req.httpMethod = "POST"
                        req.timeoutInterval = 3.0
                        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
                        req.httpBody = Data("{}".utf8)
                        _ = try? await URLSession.shared.data(for: req)
                    }
                }
            case "toggle_zero_retention":
                let enabled = (steer == "on")
                app.wire.send([
                    "kind": "toggle_zero_retention",
                    "enabled": enabled,
                    "origin": "phone",
                ])
                privacyZeroRetention = enabled
                privacyDrawer = PrivacyShieldDrawerArbiter.applyZeroRetention(enabled, to: privacyDrawer)
            case "select_model_route":
                let routeID = steer ?? "auto_smart"
                app.wire.send([
                    "kind": "select_model_route",
                    "route_id": routeID,
                    "origin": "phone",
                ])
                modelSwitcher = ModelEffortSwitcherBroker.applyRoute(routeID, to: modelSwitcher)
            case "set_effort_tier":
                let tier = steer ?? "balanced"
                app.wire.send([
                    "kind": "set_effort_tier",
                    "effort_tier": tier,
                    "origin": "phone",
                ])
                modelSwitcher = ModelEffortSwitcherBroker.applyEffort(tier, to: modelSwitcher)
            case "set_stream_quality":
                let tier = steer ?? "auto"
                app.wire.send([
                    "kind": "set_stream_quality",
                    "quality": tier,
                    "origin": "phone",
                ])
                if tier == "crisp" {
                    detail = .sharp
                } else if tier == "saver" {
                    detail = .saver
                } else {
                    detail = .responsive
                }
                if stream?.isActive == true {
                    startMedia()
                }
                streamHealth = StreamHealthStripArbiter.applyQuality(tier, to: streamHealth, kvEpochFallback: privacyDrawer?.kvEpoch ?? 1)
            case "pause_screen_stream":
                let shouldPause = (steer != "resume")
                app.wire.send([
                    "kind": "pause_screen_stream",
                    "paused": shouldPause,
                    "origin": "phone",
                ])
                if shouldPause, access.target != nil {
                    endView()
                }
                streamHealth = StreamHealthStripArbiter.applyPaused(shouldPause, to: streamHealth, kvEpochFallback: privacyDrawer?.kvEpoch ?? 1)
            case "retry_last_step":
                let stepID = GoalRecipeGuard.sanitizeID(steer ?? "latest")
                let gate = ActionTimelineArbiter.canRetry(stepID: stepID, in: actionTimeline)
                guard gate.allowed, let drawer = actionTimeline else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "retry_last_step",
                    "goal_id": drawer.goalID,
                    "step_id": stepID,
                    "origin": "phone",
                ])
                actionTimeline = ActionTimelineArbiter.applyRetry(stepID: stepID, to: drawer)
            case "skip_blocked_step":
                let stepID = GoalRecipeGuard.sanitizeID(steer ?? "latest")
                let gate = ActionTimelineArbiter.canSkip(stepID: stepID, in: actionTimeline)
                guard gate.allowed, let drawer = actionTimeline else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "skip_blocked_step",
                    "goal_id": drawer.goalID,
                    "step_id": stepID,
                    "origin": "phone",
                ])
                actionTimeline = ActionTimelineArbiter.applySkip(stepID: stepID, to: drawer)
            case "approve_commit_gate":
                guard let parsed = CommitGatePreviewArbiter.parseApprovalPayload(steer ?? "") else {
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"invalid_commit_gate_payload\"}"
                }
                if let current = commitGate {
                    commitGate = CommitGatePreviewArbiter.resolveExpiry(current, nowMs: now)
                }
                let gate = CommitGatePreviewArbiter.canApprove(
                    gateID: parsed.gateID,
                    holdMs: parsed.holdMs,
                    in: commitGate,
                    nowMs: now
                )
                guard gate.allowed, let current = commitGate else {
                    if host.linked { publish() }
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "approve_commit_gate",
                    "gate_id": parsed.gateID,
                    "hold_ms": parsed.holdMs,
                    "origin": "phone",
                ])
                commitGate = CommitGatePreviewArbiter.applyApproved(current)
            case "deny_commit_gate":
                let gateID = GoalRecipeGuard.sanitizeID(steer ?? "")
                if let current = commitGate {
                    commitGate = CommitGatePreviewArbiter.resolveExpiry(current, nowMs: now)
                }
                let gate = CommitGatePreviewArbiter.canDeny(gateID: gateID, in: commitGate)
                guard gate.allowed, let current = commitGate else {
                    if host.linked { publish() }
                    return "{\"ok\":false,\"seq\":\(cmdSeq),\"status\":\"\(gate.status)\"}"
                }
                app.wire.send([
                    "kind": "deny_commit_gate",
                    "gate_id": current.gateID,
                    "origin": "phone",
                ])
                commitGate = CommitGatePreviewArbiter.applyDenied(current)
            case "set_local_first_mode":
                let enabled = (steer == "on" || steer == "true")
                app.wire.send([
                    "kind": "set_local_first_mode",
                    "enabled": enabled,
                    "origin": "phone",
                ])
                localVsCloud = LocalVsCloudPillArbiter.applyLocalFirst(enabled, to: localVsCloud)
            default:
                break
            }
            return ack
        case .reject(_, let ack):
            return ack
        }
    }

    /// Handles `DUO-01` zero-friction clipboard/link/screenshot handoff and off-Mac
    /// voice-to-Mac-goal launcher packets (`LinkPacket.handoffItem`), gated by `access.commands`.
    func handleRemoteHandoffItem(_ item: RemoteHandoffItem, nowMs: UInt64? = nil) -> RemoteHandoffAck {
        let now = nowMs ?? UInt64(Date().timeIntervalSince1970 * 1000.0)
        let decision = handoffBroker.process(item, nowMs: now)
        switch decision {
        case .acceptedHandoff(let kind, _, let ack):
            let pb = NSPasteboard.general
            if kind == "link", let url = item.url {
                pb.clearContents()
                pb.setString(url, forType: .string)
                flash("Link ready on Mac clipboard")
            } else if kind == "snippet", let text = item.text {
                pb.clearContents()
                pb.setString(text, forType: .string)
                flash("Clipboard synced from iPhone")
            } else if kind == "screenshot", let data = item.imageData {
                let pbType: NSPasteboard.PasteboardType = (item.imageMime?.lowercased().contains("jpeg") == true)
                    ? NSPasteboard.PasteboardType("public.jpeg")
                    : .png
                pb.clearContents()
                pb.setData(data, forType: pbType)
                flash("Screenshot ready on Mac clipboard")
            }
            return ack
        case .launchedGoal(let goalID, let transcript, let ack):
            guard let app = owner, available else {
                return RemoteHandoffAck(ok: false, seq: item.cmdSeq, kind: item.kind.rawValue, status: "mac_unavailable")
            }
            let wireID = DispatchTime.now().uptimeNanoseconds
            let originTag = item.origin == .appleWatch ? "watch" : "phone"
            lastAction = CACurrentMediaTime()
            noticeUntil = 0
            picture = nil
            prompt = transcript
            reply = ""
            handledBy = "On this Mac"
            questions.begin(wire: wireID, question: transcript, ticket: nil)
            update("Goal launched", transcript)
            app.wire.send([
                "kind": "final",
                "id": wireID,
                "text": transcript,
                "origin": originTag,
                "goal_id": goalID,
                "require_committing_countdown": true,
                "hold": true,
            ])
            return ack
        case .suppressed(_, let ack), .rejected(_, let ack):
            return ack
        }
    }
}
