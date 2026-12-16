import AppKit
import Foundation
import QuartzCore

@MainActor final class Controller:NSObject,NSApplicationDelegate {
    let wire=PilotWire()
    let pill=SteeringPill()
    let hub=Glass(clickThrough:false)
    let glass=Glass(clickThrough:true)
    let guides=GuideDeck()
    let controlPreview=ControlPreview()
    let replies=Replies()
    let entry=EntryPanel()
    let shelf=DeskPanel()
    let writing=WritingDesk()
    let documentTask=DocumentTask()
    let maintenance=MacMaintenance()
    let artStudio=ArtStudio()
    private var visibilityTimer:Task<Void,Never>?
    private var recordingItem:NSMenuItem?
    var showsOverlayInRecordings:Bool{visibilityTimer != nil}
    func endOverlaySharing(){
        visibilityTimer?.cancel();visibilityTimer=nil
        hub.sharingType = .none;glass.sharingType = .none
        guides.includeInRecording=false
        recordingItem?.state = .off
        recordingItem?.title="Show controls and replies in recordings for 15 minutes"
    }
    @objc func toggleOverlaySharing(){
        if showsOverlayInRecordings{endOverlaySharing();return}
        guard workSession.phase.available else{return}
        // A temporary user choice. Never expose the settings, pairing screen
        // or saved drafts. This changes visibility only. No recorder starts.
        hub.sharingType = .readOnly;glass.sharingType = .readOnly
        guides.includeInRecording=true
        recordingItem?.state = .on
        recordingItem?.title="Hide controls and replies from recordings"
        visibilityTimer=Task{[weak self] in
            do{try await Task.sleep(for:.seconds(900))}catch{return}
            self?.endOverlaySharing()
        }
    }
    let savedItems=SavedItems()
    var agent=AgentMode.local
    let models=ModelPanel()
    let providers=Providers()
    let activity=ActivityPanel()
    let runWindow=RunWindow()
    let workSession=WorkSession()
    let phone=PhoneBridge()
    let access=PrivacyMenu()
    var usingModel=""
    var codexItem:NSMenuItem!
    var connectAllItem:NSMenuItem!
    var registrationItems=[String:NSMenuItem]()
    var removalItems=[String:NSMenuItem]()
    var lastAnswer:NSMenuItem!
    var cloudText=""
    var showingAgent=false
    var draftsItem:NSMenuItem!
    var releaseItem:NSMenuItem!
    var canvas:Canvas?
    var status:NSStatusItem!
    var anchor=CGPoint.zero
    var dragging=false
    var showingShelf=false
    var connected=false
    var companionAttached=false
    let diagnostics=Diagnostics()
    var child:Process?
    private enum VoicePhase { case off, starting, listening, finishing }
    private var voicePhase=VoicePhase.off
    var speech:PilotSpeech?
    var listening:Task<Void,Never>?
    var generation:UInt64=0
    var returnWork:DispatchWorkItem?
    var settled:DispatchWorkItem?
    var recentPoint:CGPoint?
    var activeSince=0.0
    private var recentFields=[(CGRect,Double)]()
    private var lastCaption=0.0
    var feed=false
    var micTitle:NSMenuItem!
    var displayTitle:NSMenuItem!
    var panelTitle:NSMenuItem!
    var visible=true
    var readerCount=0
    var peers=[PeerLink]()

    private func installMenu(){
        status=NSStatusBar.system.statusItem(withLength:NSStatusItem.squareLength)
        if diagnostics.enabled{status.isVisible=false}
        status.button?.image=Pip.menuIcon()
        status.button?.toolTip="CircuitPaw Pilot"
        let menu=NSMenu()
        func item(_ title:String,_ action:Selector,_ shortcut:String="")->NSMenuItem{
            let entry=NSMenuItem(title:title,action:action,keyEquivalent:shortcut)
            entry.target=self;menu.addItem(entry);return entry
        }
        _=item("Settings…",#selector(openSettings),",")
        menu.addItem(.separator())
        micTitle=item("Start listening",#selector(microphone),"d")
        _=item("Type an instruction",#selector(keyboard))
        _=item("Models and reasoning…",#selector(openModels),"m")
        attachAccount(menu)
        access.install(self,on:menu)
        _=item("Recent runs…",#selector(openRuns))
        _=item("Activity",#selector(openActivity))
        recordingItem=item("Show controls and replies in recordings for 15 minutes",#selector(toggleOverlaySharing))
        recordingItem?.toolTip="Includes the pill, replies and annotations. Turns off when this Mac locks."
        if ActivityPanel.example != nil{_=item("Watch the voice test",#selector(watchDemo))}
        panelTitle=item("Hide controls",#selector(toggle))
        displayTitle=item("Observe while idle",#selector(observe))
        let awake = item("Keep awake for 90 minutes", #selector(toggleAwake))
        workSession.install(on:self,menu:awake)
        menu.addItem(.separator())
        _=item("Choose a work folder…",#selector(pickFolder))
        releaseItem=item("Release folder",#selector(releaseFolder))
        releaseItem.isEnabled=false
        draftsItem=item("Recent drafts",#selector(latestDraft))
        draftsItem.isEnabled=false
        _=item("Show saved files",#selector(folder))
        _=item("Saved places and notes",#selector(listSavedItems))
        _=item("Waiting list",#selector(showWaiting))
        menu.addItem(.separator())
        if !diagnostics.enabled {
            for profile in Peer.read(from:PilotWire.directory){
                let link=PeerLink(profile,dir:PilotWire.directory)
                link.changed={ [weak self] state in
                    guard let self else{return}
                    switch state{
                    case .connecting: update("Connecting",profile.name);pill.react(.thinking)
                    case .online:
                        wire.send(["kind":"refresh_peers"])
                        if pill.stopped{link.control("stop")}
                        else{wire.send(["kind":"saved_sync","peer":profile.id,"explicit":false])}
                        update("Connected",profile.name);pill.react(.done);idle()
                    case .failed:update("Can’t connect",profile.name);pill.react(.puzzled)
                    case .offline:
                        wire.send(["kind":"refresh_peers"])
                        update("Disconnected",profile.name)
                        idle()
                    case .closing:break
                    }
                }
                peers.append(link)
                menu.addItem(link.menu)
            }
            if !peers.isEmpty{menu.addItem(.separator())}
        }
        _=item("Pause or resume",#selector(pause))
        _=item("Stop",#selector(stop))
        _=item("Reconnect",#selector(reconnect))
        menu.addItem(.separator())
        _=item("Quit Pilot",#selector(leave),"q")
        status.menu=menu
    }
    func applicationDidFinishLaunching(_ note:Notification){
        installMenu()
        attachDesk()
        configureModels()
        guides.behind=diagnostics.enabled
        guides.changed={ [weak self] in self?.phone.guidesChanged() }
        guides.avoid={ [weak self] in
            guard let self else{return []}
            let cutoff=CACurrentMediaTime()-3.5
            recentFields.removeAll{$0.1<cutoff}
            return ([hub,entry,shelf] as [NSWindow]).compactMap{$0.isVisible ? $0.frame:nil} + recentFields.map{$0.0}
        }
        hub.contentView=pill
        if let screen=NSScreen.main {
            let v=screen.visibleFrame
            anchor=CGPoint(x:v.midX-SteeringPill.size.width/2,y:v.maxY-SteeringPill.size.height-14)
        }
        hub.setFrame(.init(origin:anchor,size:SteeringPill.size),display:true)
        if diagnostics.enabled{visible=false}
        else if PilotWire.phoneOnly || (CommandLine.arguments.contains("--prepare-paired-iphone") &&
                 ProcessInfo.processInfo.environment["PILOT_PHONE_COMPANION"]=="1"){
            // A second menu bar controller can share tasks without placing a
            // second pill over a Mac already attached to another MCP client.
            visible=false
            status.button?.image=NSImage(systemSymbolName:"iphone",accessibilityDescription:"Pilot for iPhone")
            status.button?.toolTip="Pilot for iPhone"
            panelTitle.title="Show controls"
        }else{hub.orderFrontRegardless()}
        if let renderer=MetalInk() {
            let c=Canvas(ink:renderer)
            canvas=c
            c.sharedCorners={ [weak self] box in
                guard let self,let top=NSScreen.screens.first?.frame.maxY else{return false}
                let origin=glass.frame
                let area=box.offsetBy(dx:origin.minX,dy:top-origin.maxY)
                return guides.marks.contains{m in
                    guard m.shape == .callout || m.shape == .rect else{return false}
                    let r=m.target
                    return abs(r.minX-area.minX)<12 && abs(r.minY-area.minY)<12 &&
                       abs(r.maxX-area.maxX)<12 && abs(r.maxY-area.maxY)<12
                }
            }
            glass.contentView=c
            c.finished={ [weak self] in self?.glass.orderOut(nil) }
        }
        pill.dragState={ [weak self] moving in
            guard let self else{return}
            dragging=moving
            returnWork?.cancel()
            if moving {self.showingShelf=self.shelf.isVisible;self.shelf.orderOut(nil);self.entry.orderOut(nil)}
            if !moving{
                anchor=Placement.clamp(hub.frame.origin,size:hub.frame.size,in:(hub.screen ?? NSScreen.main!) .visibleFrame)
                hub.setFrameOrigin(anchor)
                if self.showingShelf {self.presentShelf()}
            }
        }
        pill.mic.fire={ [weak self] in self?.microphone() }
        pill.key.fire={ [weak self] in self?.keyboard() }
        pill.stop.fire={ [weak self] in self?.stop() }
        pill.pause.fire={ [weak self] in self?.pause() }
        entry.changed={ [weak self] text in
            guard let self,!pill.stopped,!pill.isListening else{return}
            controlPreview.update(text,source:.editor,in:self)
            pill.react(.following,toward:CGPoint(x:0.34*CGFloat(min(text.count,36))/36-0.17,y:0.7))
            if shelf.isVisible{shelf.place(by:hub,entry:entry)}
        }
        entry.hidden={ [weak self] in
            guard let self else{return}
            controlPreview.clear(.editor,in:self)
        }
        entry.submit={ [weak self] text in
            self?.instruct(text)
        }
        wire.receive={ [weak self] packet in DispatchQueue.main.async {self?.receive(packet)} }
        wire.disconnected={ [weak self] in DispatchQueue.main.async { [weak self] in
            guard let self else{return}
            controlPreview.clear(in:self)
            connected=false
            RunMonitor.shared.stopAll(.lost,"Local helper disconnected.")
            if phone.host.open{phone.end("Pilot disconnected.")}
            companionAttached=false
            models.directory.sessions([:])
            providers.clear()
            agentMode(.local)
            cancelWriter();shelf.clear();guides.clear()
            endSpeech()
            update("Disconnected","Use Reconnect")
        }}
        update("Pilot","Connecting")
        reconnect()
        #if PILOT_FILM
        if diagnostics.enabled && CommandLine.arguments.contains("--record-demo"){Film.shared.run(self);return}
        #endif
        #if PILOT_SESSION_PROOF
        if diagnostics.enabled { SessionProof.shared.start(self);return }
        #endif
        if diagnostics.enabled {diagnostics.start(self)}
        else{preparePairedPhoneIfRequested()}
    }
    func applicationShouldHandleReopen(_ sender:NSApplication,hasVisibleWindows flag:Bool)->Bool{
        if !visible{toggle()}
        hub.orderFrontRegardless()
        pill.react(.following,force:true)
        return true
    }
    func applicationWillTerminate(_ n:Notification){
        RunMonitor.shared.stopAll(.unverified,"Pilot closed before completion.")
        RunMonitor.shared.flush()
        access.dismiss()
        phone.end(quitting:true)
        documentTask.cancel()
        maintenance.cancel()
        savedItems.cancel()
        models.directory.endObserving()
        workSession.close()
        cancelWriter();shelf.clear();guides.clear()
        endSpeech()
        peers.forEach{$0.close()}
        if feed {wire.send(["kind":"observe","on":false])}
        if child?.isRunning==true {wire.send(["kind":"stop"]);child?.terminate()}
        wire.close()
    }
    func applicationDidChangeScreenParameters(_ note:Notification){
        guides.changeDisplays()
        guard let screen=hub.screen ?? NSScreen.main else{return}
        anchor=Placement.clamp(anchor,size:hub.frame.size,in:screen.visibleFrame)
        hub.setFrameOrigin(anchor)
        if shelf.isVisible {shelf.place(by:hub,entry:entry)}
        glass.orderOut(nil)
        recentPoint=nil
    }
    @objc func leave(){NSApp.terminate(nil)}
    @objc func openRuns(){runWindow.present()}
    @objc func openActivity(){activity.open()}
    @objc func watchDemo(){activity.open(test:true)}
    @objc func folder(){NSWorkspace.shared.open(PilotWire.directory.appendingPathComponent("exports"))}
    @objc func reconnect(){
        if connected {wire.send(["kind":"status"]);return}
        if wire.connect(){connected=true;return}
        if child?.isRunning != true {
            do{
                let dir=PilotWire.directory
                for sub in ["","recipes","exports"]{
                    try FileManager.default.createDirectory(at:dir.appendingPathComponent(sub),withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
                }
                guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{update("Engine missing","Check app bundle");return}
                try Peer.writeIndex(peers.map(\.peer),to:dir)
                let config=dir.appendingPathComponent("config.toml")
                if !FileManager.default.fileExists(atPath:config.path){
                    let defaults="[server]\nhost='127.0.0.1'\nport=8010\n[rust]\nbackground=true\noverlay=false\ntakeover_on_input=false\n[hub]\nenabled=true\nname=\"This Mac\"\nnodes_file=\"pilot-peers.json\"\nhealth_interval=15\n"
                    try defaults.write(to:config,atomically:true,encoding:.utf8)
                }
                let proc=Process()
                proc.executableURL=core
                proc.arguments=["serve","--config",config.path,"--host","127.0.0.1","--port","8010"]
                var env=ProcessInfo.processInfo.environment
                env["PILOT_SOCKET"]=PilotWire.path
                env["PILOT_STATE_DIR"]=dir.path
                env["PILOT_DESKTOP"]="1"
                env["PILOT_PARENT_PID"]=String(getpid())
                if diagnostics.providerTest{env["PILOT_NO_TURNS"]="1"}
                env["PILOT_DUAL"]="1"
                env["MAC_MCP_OVERLAY_SOCK"]=dir.appendingPathComponent("overlay.sock").path
                proc.environment=env
                proc.standardOutput=FileHandle.nullDevice
                proc.standardError=FileHandle.nullDevice
                proc.terminationHandler={ [weak self] process in DispatchQueue.main.async {
                    if let self,self.child===process {self.update("Engine stopped",process.terminationStatus==3 ? "Check port 8010":"Use Reconnect")}
                }}
                try proc.run()
                child=proc
            }catch{update("Cannot start Pilot",error.localizedDescription);return}
        }
        pollConnection(40)
    }
    private func pollConnection(_ count:Int){
        if connected{return}
        if wire.connect(){connected=true;return}
        if count>0 && child?.isRunning==true{
            DispatchQueue.main.asyncAfter(deadline:.now()+0.1){[weak self] in self?.pollConnection(count-1)}
        }else{ update("Engine offline","Check port 8010") }
    }
    @objc func toggle(){
        if visible{endAgentReview(allow:false)}
        visible.toggle()
        if visible{hub.orderFrontRegardless();if showingShelf {presentShelf()}}else{guides.clear();showingShelf=shelf.isVisible;hub.orderOut(nil);shelf.orderOut(nil);entry.orderOut(nil);glass.orderOut(nil)}
        panelTitle.title=visible ? "Hide controls":"Show controls"
    }
    @objc func toggleAwake(){workSession.toggleLease()}
    @objc func observe(){
        guard connected,workSession.phase.available else{return}
        feed.toggle()
        wire.send(["kind":"observe","on":feed])
    }
    @objc func pause(){
        wire.send(["kind":pill.stopped ? "resume":"pause"])
    }
    @objc func stop(){
        workSession.finishLease()
        endSpeech()
        wire.send(["kind":"stop"])
        interrupt("Stopped")
    }
    @objc func keyboard(){
        if !visible{toggle()}
        if entry.isVisible{entry.orderOut(nil);return}
        let below=hub.frame.minY-entry.frame.height-5
        let y=below>(hub.screen?.visibleFrame.minY ?? 0) ? below:hub.frame.maxY+5
        entry.anchoredAbove=y>hub.frame.maxY
        entry.setFrameOrigin(CGPoint(x:hub.frame.minX+1,y:y))
        entry.fit()
        entry.makeKeyAndOrderFront(nil)
        entry.makeFirstResponder(entry.editor)
        if shelf.isVisible{shelf.place(by:hub,entry:entry)}
    }
    // An explicit Stop, lock or disconnect invalidates pending callbacks.
    // A normal second tap instead drains the current utterance.
    func endSpeech(){
        if speechID != 0{RunMonitor.shared.finish(speechID,.interrupted,"Dictation ended before a final transcript.")}
        controlPreview.clear(.speech,in:self)
        generation &+= 1
        voicePhase = .off
        speechID = 0
        speech?.stop();speech=nil
        guides.endCaption()
        listening?.cancel();listening=nil
        pill.isListening=false
        micTitle?.title="Start listening"
        status?.button?.image=Pip.menuIcon()
    }
    @objc func microphone(){
        guard connected else{reconnect();return}
        switch voicePhase{
        case .listening:
            voicePhase = .finishing
            micTitle.title="Cancel last phrase"
            pill.isListening=false
            update("Finishing","Last words")
            speech?.stop()
            return
        case .starting,.finishing:
            endSpeech();update("Ready","Mic off");return
        case .off:break
        }
        guard workSession.phase.available else{update("Mic off","Desktop unavailable");return}
        let token=generation
        let bridge=wire
        #if PILOT_SESSION_PROOF
        guard let source=SessionProof.shared.audio else{return}
        #endif
        let rec=PilotSpeech(result:{[weak self] _,final,text,_ in
            DispatchQueue.main.async{ [weak self] in
                guard let self,generation==token else{return}
                #if PILOT_SESSION_PROOF
                SessionProof.shared.transcript(final,text)
                #endif
                if self.speechID==0{self.speechID=DispatchTime.now().uptimeNanoseconds;artStudio.directed(self.speechID)}
                if final{self.controlPreview.clear(in:self);self.phone.redirected()}
                else{self.controlPreview.update(text,source:.speech,in:self)}
                RunMonitor.shared.begin(self.speechID,origin:.macVoice)
                RunMonitor.shared.heard(self.speechID,text:text,final:final)
                bridge.send(["id":self.speechID,"kind":final ? "final":"partial","text":text,"voice":true])
                // Dispatch the action first. Presentation never waits on inference.
                if visible && !pill.stopped && workSession.phase.available && !text.isEmpty {
                    let now=CACurrentMediaTime()
                    if final || now-lastCaption>0.075{
                        lastCaption=now
                        guides.caption(text,final:final,hub:hub)
                    }
                }
                if final{
                    providers.prepareForRequest(self)
                    activity.receive(["kind":"final","text":text])
                    self.speechID=0
                }
                if !pill.stopped && !final && voicePhase == .listening{update("Listening",text)}
            }
        },level:{[weak self] amount in DispatchQueue.main.async{ [weak self] in
            guard let self,generation==token,voicePhase == .listening else{return}
            pill.meter(amount)
        }},
        state:{ [weak self] value in DispatchQueue.main.async{ [weak self] in
            guard let self, generation==token else{return}
            #if PILOT_SESSION_PROOF
            SessionProof.shared.status(value)
            #endif
            guard voicePhase != .finishing else{return}
            if value=="Listening"{voicePhase = .listening}
            update(value,"On device")
            pill.isListening=value=="Listening"
        }})
        speechID=0
        voicePhase = .starting
        speech=rec
        micTitle.title="Finish speaking"
        status.button?.image=NSImage(systemSymbolName:"mic.fill",accessibilityDescription:"Pilot is listening")
        update("Starting mic","On device")
        listening=Task.detached(priority:.userInitiated){[weak self] in
            do{
                #if PILOT_SESSION_PROOF
                try await rec.run(file:source)
                #else
                try await rec.run()
                // All result deliveries use the same serial queue. Process
                // the final transcript before clearing its generation.
                DispatchQueue.main.async{[weak self] in
                    guard let self,generation==token else{return}
                    let noTask=pill.status=="Finishing" || pill.status=="Listening"
                    endSpeech()
                    if noTask{update("Ready","Mic off")}
                }
                #endif
            }catch{
                DispatchQueue.main.async{[weak self] in
                    guard let self,generation==token else{return}
                    let attempt=speechID==0 ? DispatchTime.now().uptimeNanoseconds:speechID
                    RunMonitor.shared.begin(attempt,origin:.macVoice)
                    RunMonitor.shared.finish(attempt,.blocked,"Dictation stopped. "+error.localizedDescription)
                    endSpeech()
                    update("Mic off",error.localizedDescription)
                    if let issue=error as? SpeechIssue,issue.needsSetup,!diagnostics.enabled,workSession.phase.available{
                        settings(.privacy);models.shell.privacy.select(.microphone)
                    }
                }
            }
        }
    }
    var speechID:UInt64=0
    func update(_ title:String,_ note:String){
        settled?.cancel()
        pill.status=title;pill.note=note
        phone.update(title,note)
        switch title {
        case "Listening","Starting mic": pill.react(.listening)
        case "Ready": pill.react(.ready)
        case "Stopped","Paused","Resume first":pill.react(.paused)
        case "Disconnected","Engine offline","Check result","Review needed","No agent listening":pill.react(.puzzled)
        case "Pilot","Handed to agent":pill.react(.thinking)
        default:break
        }
    }
    func idle(){
        let item=DispatchWorkItem{[weak self] in
            guard let self,!pill.stopped else{return}
            update(pill.isListening ? "Listening":"Ready",feed ? "Vision active":idleLabel)
        }
        settled=item
        DispatchQueue.main.asyncAfter(deadline:.now()+1.8,execute:item)
    }
    func interrupt(_ label:String){
        RunMonitor.shared.stopAll(.interrupted,label)
        controlPreview.clear(in:self)
        artStudio.cancel();endOverlaySharing()
        phone.interrupted(label)
        providers.clear()
        agentMode(.local)
        documentTask.cancel()
        maintenance.cancel()
        savedItems.cancel()
        cancelWriter();shelf.clear();guides.clear();replies.clear(self);showingShelf=false;entry.orderOut(nil)
        pill.stopped=true;update(label,"Press play to resume")
        let point=canvas.map{$0.motion.point(CACurrentMediaTime()-$0.motion.began)}
        if glass.isVisible,let p=point{canvas?.animate(.interrupted,from:p,to:p,box:.zero)}
    }
    func receive(_ v:[String:Any]){
        RunMonitor.shared.packet(v)
        phone.withSource(v){receiveEvent(v)}
    }
    private func receiveEvent(_ v:[String:Any]){
        if v["phase"] as? String=="point_preview" {controlPreview.receive(v,in:self);return}
        #if PILOT_FILM
        if diagnostics.enabled && CommandLine.arguments.contains("--record-demo"){Film.shared.event(v)}
        #endif
        #if PILOT_SESSION_PROOF
        SessionProof.shared.event(v)
        #endif
        if diagnostics.enabled{diagnostics.record(v)}
        activity.receive(v)
        let phase=v["phase"] as? String ?? ""
        phone.observeAction(phase,v)
        let detail=v["detail"] as? String ?? ""
        if phase=="excel_access"{access.apply(v);return}
        if phase=="access_status"{access.apply(v);return}
        if phase=="hello" {
            access.apply(v)
            if let info=v["availability"] as? [String:Any]{workSession.receive(info)}
            wire.send(["kind":"companion"])
        }
        if phase=="availability"{workSession.receive(v);return}
        if let sessions=v["live"] as? [String:Any],["agents","companion"].contains(phase){
            models.directory.sessions(sessions)
            if phase=="agents"{return}
        }
        if phase=="companion" {
            companionAttached=v["accepted"] as? Bool==true
            if companionAttached && (!diagnostics.enabled || diagnostics.providerTest || diagnostics.planTest || diagnostics.livePhoneTest){providers.start(self)}
            if companionAttached{phone.restoreIfNeeded(self);access.render()}
            return
        }
        if phase=="guides" {
            let nonce=(v["nonce"] as? NSNumber)?.uint64Value ?? 0
            let top=NSScreen.screens.first?.frame.maxY ?? 0
            let home=CGPoint(x:hub.frame.midX,y:top-hub.frame.minY+5)
            let count: Int?
            if workSession.phase.available && (visible || diagnostics.guideTest) && !pill.stopped,let items=v["items"] as? [[String:Any]] {
                count=guides.apply(items,home:home)
            }else{count=nil}
            if nonce>0 {
                wire.send(["kind":"painted","nonce":nonce,"drawn":count ?? 0,"visible":count != nil])
            }
            return
        }
        if providers.hasOffer && ["scope","results","document","draft","report","grid","note_ready","queued","typing","navigating","click","review"].contains(phase){
            providers.clear();shelf.clear()
        }
        if !pill.stopped && savedItems.receive(v,self){return}
        if !pill.stopped && artStudio.receive(v,self){return}
        if !pill.stopped && maintenance.receive(v,self){return}
        if !pill.stopped && documentTask.receive(v,self){return}
        if !pill.stopped && handleAgent(v){return}
        if !pill.stopped && deskEvent(v){return}
        switch phase{
        case "hello","status","ready":
            let wasStopped=pill.stopped
            if pill.stopped && phase=="ready" && detail.lowercased() != "stopped"{peers.forEach{$0.control("resume")}}
            readerCount=(v["waiting"] as? Int) ?? (detail=="Agent listening" ? 1:0)
            if detail=="paused"||detail=="stopped"{interrupt(detail.capitalized);return}
            pill.stopped=false
            if wasStopped{phone.resumed();providers.prepareForRequest(self)}
            update(pill.isListening ? "Listening":"Ready",idleLabel)
        case "point_result":
            guard !pill.stopped,let body=v["body"] as? String else{return}
            let ok=v["ok"] as? Bool==true
            let ms=((v["elapsed_us"] as? NSNumber)?.doubleValue ?? 0)/1000
            providers.clear()
            if agent.active{agentMode(.ready)}
            showingAgent=false
            phone.finish(ok ? "Marked":"Check result",body,ok ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(ok ? "Marked":"Check result",ok ? "On this Mac · "+String(format:"%.0f ms",ms):body)
            if !ok && !phone.presentingOnPhone{replies.present(self,title:"Check result",text:body,final:true)}
            pill.react(ok ? .done:.puzzled,force:true);finishMotion();idle()
        case "press_result":
            guard !pill.stopped,let report=v["body"] as? String else{return}
            let changed=v["ok"] as? Bool==true
            let label=changed ? "Button pressed":"Check result"
            providers.clear()
            if agent.active{agentMode(.ready)}
            showingAgent=false
            phone.finish(label,report,changed ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(label,changed ? "On this Mac":report)
            if !changed && !phone.presentingOnPhone{replies.present(self,title:label,text:report,final:true)}
            pill.react(changed ? .done:.puzzled,force:true)
            finishMotion();idle()
        case "form_result":
            guard !pill.stopped,let report=v["body"] as? String else{return}
            let done=v["ok"] as? Bool==true
            providers.clear()
            writing.detach()
            showingAgent=false
            let heading=done ? "Form checked":"Check result"
            phone.finish(heading,report,done ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(heading,"On this Mac")
            if !phone.presentingOnPhone{replies.present(self,title:heading,text:report,final:true)}
            pill.react(done ? .done:.puzzled,force:true)
            idle()
        case "calculation":
            guard !pill.stopped,let answer=v["body"] as? String,let expression=v["expression"] as? String else{return}
            providers.clear()
            writing.detach()
            showingAgent=false
            if !phone.presentingOnPhone{replies.present(self,title:expression,text:answer,final:true)}
            phone.answer(expression+" = "+answer)
            update(phone.presentingOnPhone ? "Calculated":answer,"Local · Calculator")
            pill.react(.done,force:true)
            idle()
        case "grid":
            update("Excel",detail)
            pill.react(.pouncing)
        case "grid_saved":
            update("Excel saved","\(v["verified"] as? Int ?? 0) cells checked")
            pill.react(.done);idle()
        case "stats":return
        case "observation":
            feed=v["active"] as? Bool ?? false
            displayTitle.state=feed ? .on:.off
            update(feed ? "Vision active":"Ready",feed ? "Local capture":"On demand")
        case "interrupted":
            peers.forEach{$0.control(detail.lowercased()=="paused" ? "pause":"stop")}
            if detail.lowercased()=="stopped" {endSpeech();workSession.finishLease()}
            interrupt(detail.capitalized)
        case "review":phone.finish("Review needed","No action taken.",.blocked);update("Review needed","No action taken")
        case "unavailable":
            let why:String
            if detail.isEmpty || detail=="No agent listening" {
                if providers.choice.startup == .local {why="Local only. Say “Use ChatGPT” to connect."}
                else if case .unavailable(let reason)=providers.state {why=reason}
                else {why="No agent is ready. Try connecting ChatGPT."}
            } else {why=detail}
            phone.finish("Request not sent",why,.blocked)
            update("Request not sent",why)
            pill.react(.puzzled)
        case "listener_closed":readerCount=0;idle()
        case "queued":
            readerCount=(v["waiting"] as? Int) ?? 0
            let count=v["pending"] as? Int ?? 1
            update(count>1 ? "\(count) requests queued":"Handed to agent","Waiting for action")
        case "steered":guides.clear();update("Direction updated","Next safe step")
        case "failed":
            if !pill.stopped{
                phone.finish("Check result",detail,.blocked)
                update("Check result",detail)
                if !phone.presentingOnPhone,!diagnostics.enabled,workSession.phase.available,visible,
                   detail.localizedCaseInsensitiveContains("permission is not granted"){
                    if let service=PrivacyMenu.Service.allCases.first(where:{$0 == .control ? detail.contains("Accessibility"):$0 == .vision && detail.contains("Screen Recording")}),
                       access.states[service] == .off{
                        settings(.privacy);models.shell.privacy.select(service)
                    }
                }
            }
        case "complete":
            guard !pill.stopped else{return}
            let ms=((v["elapsed_us"] as? NSNumber)?.intValue ?? 0)/1000
            if v["route"] as? String=="local"{
                let label=detail.replacingOccurrences(of:"Microsoft ",with:"")
                let opened=v["operation"] as? String=="run" ? " finished":(v["already_open"] as? Bool==true ? " already open":" opened")
                phone.finish(label+opened,label+opened+".",.applied,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
                update(label+opened,"On this Mac")
            }else{
                update(detail,ms==0 ? "Done":"Done in \(ms) ms")
            }
            pill.react(.done,force:true)
            idle()
            finishMotion()
        default:
            if pill.stopped{return}
            update(detail.isEmpty ? "Pilot":detail,phase.capitalized)
            showMotion(phase,v)
        }
    }
    func showMotion(_ phase:String,_ v:[String:Any]){
        guard visible,workSession.phase.available,let canvas,let primary=NSScreen.screens.first else{return}
        let xy=v["point"] as? [CGFloat]
        if xy == nil && canvas.hasActiveTarget{return}
        if phase=="thinking" && xy==nil{pill.react(.thinking);return}
        let pt:CGPoint
        if let xy,xy.count==2{guides.setTarget(.init(x:xy[0],y:xy[1]));pt=CGPoint(x:xy[0],y:primary.frame.maxY-xy[1])}
        else{pt=CGPoint(x:hub.frame.midX,y:hub.frame.minY-18)}
        guard let screen=NSScreen.screens.first(where:{$0.frame.contains(pt)}) else{return}
        let frame=screen.frame
        func local(_ p:CGPoint)->CGPoint{CGPoint(x:p.x-frame.minX,y:frame.maxY-p.y)}
        let target=local(pt)
        var box=CGRect(x:pt.x-17,y:pt.y-11,width:34,height:22)
        if let r=v["rect"] as? [CGFloat],r.count==4 {
            box=CGRect(x:r[0],y:primary.frame.maxY-r[1]-r[3],width:r[2],height:r[3])
        }else if phase=="reading"{
            box=screen.visibleFrame.insetBy(dx:48,dy:64)
        }
        if xy != nil && !dragging && !entry.isVisible && hub.screen==screen {
            let adjusted=Placement.dodge(home:.init(origin:anchor,size:hub.frame.size),visible:screen.visibleFrame,avoid:box,dragging:false)
            if adjusted != hub.frame.origin {
                hub.setFrameOrigin(adjusted)
                if shelf.isVisible{shelf.place(by:hub,entry:entry)}
                returnWork?.cancel()
                let item=DispatchWorkItem{[weak self] in
                    guard let self,!dragging,!entry.isVisible else{return}
                    hub.setFrameOrigin(anchor)
                    if shelf.isVisible{shelf.place(by:hub,entry:entry)}
                }
                returnWork=item;DispatchQueue.main.asyncAfter(deadline:.now()+1.4,execute:item)
            }
        }
        let g:Gesture=switch phase {case "reading":.reading;case "click":.click;case "typing":.typing;case "drag":.drag;case "thinking":.thinking;default:.navigating}
        if (g == .click || g == .typing) && v["rect"] != nil{
            recentFields.removeAll{$0.0==box}
            recentFields.append((box,CACurrentMediaTime()))
            if recentFields.count>5{recentFields.removeFirst()}
        }
        let face:Expression = switch g {case .drag:.carrying;case .reading:.reading;case .click:.pouncing;case .typing:.carrying;case .thinking:.thinking;default:.following}
        let gaze=CGPoint(x:(pt.x-hub.frame.midX)/128,y:(hub.frame.midY-pt.y)/128)
        pill.react(face,toward:gaze,force:true)
        let panelRect=CGRect(x:box.minX-frame.minX,y:frame.maxY-box.maxY,width:box.width,height:box.height)
        let from:CGPoint
        if let src=v["from"] as? [CGFloat],src.count==2 {from=local(CGPoint(x:src[0],y:primary.frame.maxY-src[1]))}
        else if let prev=recentPoint,frame.contains(prev){from=local(prev)}
        else{from=local(CGPoint(x:hub.frame.midX,y:hub.frame.minY-5))}
        recentPoint=pt;activeSince=CACurrentMediaTime()
        if glass.frame != frame {canvas.resetTrail()}
        glass.setFrame(frame,display:false)
        canvas.frame=CGRect(origin:.zero,size:frame.size)
        #if PILOT_SESSION_PROOF
        SessionProof.shared.show(glass)
        #else
        glass.orderFrontRegardless()
        #endif
        canvas.animate(g,from:from,to:target,box:(g == .click || g == .typing || g == .reading) ? panelRect:.zero)
    }
    func finishMotion(){
        guard let canvas,visible,glass.isVisible else{return}
        let began=activeSince
        let hold=canvas.motion.gesture == .typing ? 0.77:canvas.motion.gesture == .click ? 0.63:0.34
        DispatchQueue.main.asyncAfter(deadline:.now()+max(0,hold-(CACurrentMediaTime()-began))){[weak self] in
            guard let self,activeSince==began,!pill.stopped,glass.isVisible,canvas.motion.gesture != .complete else{return}
            let frame=glass.frame
            let destination=status.button?.window?.frame ?? hub.frame
            let end=CGPoint(x:destination.midX-frame.minX,y:max(0,frame.maxY-destination.midY))
            canvas.animate(.complete,from:canvas.motion.end,to:end,box:.zero)
            recentPoint=nil
        }
    }
}
