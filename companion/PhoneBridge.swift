import AppKit
import ScreenCaptureKit
import CoreImage
import CoreImage.CIFilterBuiltins

/// Monotonic, replay-safe iPhone/Watch remote quick-control gate (`UF-17`),
/// mirroring Rust `phone_mirror::RemoteControlGate` on the Companion bridge.
struct PhoneRemoteCommandGuard {
    enum Outcome: Equatable {
        case executeImmediateStop(ack: String)
        case execute(command: String, steer: String?, holdID: UInt64?, ack: String)
        case reject(reason: String, ack: String)
    }
    private(set) var sessionEpoch: UInt64
    private(set) var activeHoldID: UInt64?
    private var lastSeqByDevice: [String: (seq: UInt64, seenMs: UInt64)] = [:]
    private let maxDevices = 16
    private let maxConfirmTtlMs: UInt64 = 5_000
    private let maxFutureSkewMs: UInt64 = 2_000
    private let maxSteerChars = 160

    init(sessionEpoch: UInt64 = 1) {
        self.sessionEpoch = sessionEpoch
    }

    mutating func setActiveHold(_ holdID: UInt64?) {
        activeHoldID = holdID
    }

    mutating func advanceEpoch(_ next: UInt64) -> Bool {
        guard next > sessionEpoch else { return false }
        sessionEpoch = next
        activeHoldID = nil
        lastSeqByDevice.removeAll()
        return true
    }

    private static func ack(_ ok: Bool, _ seq: UInt64, _ status: String) -> String {
        "{\"ok\":\(ok),\"seq\":\(seq),\"status\":\"\(status)\"}"
    }

    mutating func process(
        deviceID: String,
        sessionEpoch pktEpoch: UInt64,
        cmdSeq: UInt64,
        sentMs: UInt64,
        command rawCmd: String,
        steerText: String? = nil,
        holdID: UInt64? = nil,
        nowMs: UInt64
    ) -> Outcome {
        let cmd = rawCmd.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if cmd == "stop" {
            activeHoldID = nil
            return .executeImmediateStop(ack: Self.ack(true, cmdSeq, "stopped"))
        }
        let dev = deviceID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !dev.isEmpty && dev.count <= 64 else {
            return .reject(reason: "invalid_device_id", ack: Self.ack(false, cmdSeq, "invalid_device_id"))
        }
        guard pktEpoch == sessionEpoch else {
            return .reject(reason: "stale_session_epoch", ack: Self.ack(false, cmdSeq, "stale_session_epoch"))
        }
        guard cmdSeq > 0 else {
            return .reject(reason: "zero_cmd_seq", ack: Self.ack(false, cmdSeq, "zero_cmd_seq"))
        }
        if let prev = lastSeqByDevice[dev] {
            if cmdSeq <= prev.seq {
                return .reject(reason: "duplicate_or_replayed_seq", ack: Self.ack(false, cmdSeq, "duplicate_or_replayed_seq"))
            }
        } else if lastSeqByDevice.count >= maxDevices {
            if let oldest = lastSeqByDevice.min(by: { $0.value.seenMs < $1.value.seenMs })?.key {
                lastSeqByDevice.removeValue(forKey: oldest)
            }
        }
        var cleanSteer: String?
        if cmd == "quick_steer" || cmd == "steer" {
            let raw = steerText ?? ""
            if raw.utf8.contains(where: { $0 < 0x20 || $0 == 0x7f }) {
                return .reject(reason: "control_chars_in_steer", ack: Self.ack(false, cmdSeq, "control_chars_in_steer"))
            }
            let normalized = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
            guard !normalized.isEmpty else {
                return .reject(reason: "empty_steer", ack: Self.ack(false, cmdSeq, "empty_steer"))
            }
            cleanSteer = normalized.count <= maxSteerChars ? normalized : String(normalized.prefix(maxSteerChars))
        } else if cmd == "confirm_countdown" || cmd == "confirm" {
            guard let hid = holdID, activeHoldID == hid else {
                return .reject(reason: "hold_id_mismatch_or_expired", ack: Self.ack(false, cmdSeq, "hold_id_mismatch_or_expired"))
            }
            guard sentMs > 0 else {
                return .reject(reason: "missing_sent_ms_for_confirm", ack: Self.ack(false, cmdSeq, "missing_sent_ms_for_confirm"))
            }
            let futureBound = nowMs > UInt64.max - maxFutureSkewMs ? UInt64.max : nowMs + maxFutureSkewMs
            if sentMs > futureBound || (nowMs >= sentMs && nowMs - sentMs > maxConfirmTtlMs) {
                return .reject(reason: "confirm_packet_expired_or_skewed", ack: Self.ack(false, cmdSeq, "confirm_packet_expired_or_skewed"))
            }
            activeHoldID = nil
        } else if !["pause", "resume", "undo"].contains(cmd) {
            return .reject(reason: "unknown_command", ack: Self.ack(false, cmdSeq, "unknown_command"))
        }

        lastSeqByDevice[dev] = (seq: cmdSeq, seenMs: nowMs)
        let status: String
        switch cmd {
        case "pause": status = "paused"
        case "resume": status = "resumed"
        case "undo": status = "undo_queued"
        case "quick_steer", "steer": status = "steer_queued"
        case "confirm_countdown", "confirm": status = "countdown_confirmed"
        default: status = "ok"
        }
        return .execute(command: cmd, steer: cleanSteer, holdID: holdID, ack: Self.ack(true, cmdSeq, status))
    }
}

@MainActor final class PhoneBridge{
    private var remoteGuard = PhoneRemoteCommandGuard(sessionEpoch: 1)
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
    private var goalStep:Int?=nil
    private var goalTotal:Int?=nil
    private var goalPauseReason:String?=nil
    private var goalCanUndo:Bool?=nil
    private var fleetOkCount:Int?=nil
    private var fleetWarnCount:Int?=nil
    private var lastGoalMirrorPush:Double=0
    func observeAction(_ phase:String,_ value:[String:Any]){
        if phase=="goal_progress"{
            let goal=GoalProgressState.parse(value)
            goalStep = goal.total > 0 ? goal.step : nil
            goalTotal = goal.total > 0 ? goal.total : nil
            goalPauseReason = goal.pauseReason
            goalCanUndo = goal.canUndo
            if !goal.fleet.isEmpty {
                fleetOkCount = goal.fleet.filter { $0.grade == "healthy" }.count
                fleetWarnCount = goal.fleet.filter { $0.grade != "healthy" }.count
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
    static func code(_ offer:Invitation)->CGImage?{
        let qr=CIFilter.qrCodeGenerator()
        qr.message=Data(offer.encoded.utf8);qr.correctionLevel="M"
        guard let pixels=qr.outputImage else{return nil}
        let large=pixels.transformed(by:.init(scaleX:6,y:6))
        let box=large.extent.insetBy(dx:-30,dy:-30)
        let result=large.composited(over:CIImage(color:.white).cropped(to:box))
        return CIContext().createCGImage(result,from:box)
    }
    func start(_ app:Controller,mode:Access,detail:PictureDetail,preparedName:String?=nil,remember:Bool=false,resuming:Invitation?=nil){
        guard !host.open else{return}
        cancelRestore()
        owner=app;access=mode;self.detail=detail;steering = app.presence.held ? .paused : .active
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
            fleetOk:fleetOkCount,fleetWarn:fleetWarnCount)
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
                app.wire.send(["kind": "resume"])
            default:
                break
            }
            return ack
        case .reject(_, let ack):
            return ack
        }
    }
}
