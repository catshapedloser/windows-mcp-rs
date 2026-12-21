import AppKit
import AVFoundation
import Foundation
import QuartzCore

@MainActor final class Controller:NSObject,NSApplicationDelegate {
    let wire=PilotWire()
    let hud=PilotHUD()
    let hub=Glass(clickThrough:false)
    let glass=Glass(clickThrough:true)
    let guides=GuideDeck()
    let goalTimeline=GoalTimelinePanel()
    let controlPreview=ControlPreview()
    let replies=Replies()
    let timers=PilotTimers(file:PilotWire.directory.appendingPathComponent("timers.json"))
    let countdown=CursorCountdown()
    let entry=EntryPanel()
    let shelf=DeskPanel()
    let writing=WritingDesk()
    let documentTask=DocumentTask()
    let maintenance=MacMaintenance()
    let artStudio=ArtStudio()
    /// Whether Pilot's own surfaces show up in screenshots and recordings.
    private enum Captured{case hidden, briefly(Task<Void,Never>), always}
    private var captured=Captured.hidden
    private var recordingItem:NSMenuItem?
    var showsOverlayInRecordings:Bool{if case .hidden=captured{return false};return true}
    private var standing:Captured{Glass.shownInCaptures ? .always:.hidden}
    /// The model asked to see Pilot's own windows: the next picture includes them.
    private func peek(){
        let mine:[NSWindow]=NSApp.windows.filter{($0 is Glass || $0===entry) && $0.sharingType == .none}
        mine.forEach{$0.sharingType = .readOnly}
        DispatchQueue.main.asyncAfter(deadline:.now()+2){[weak self] in
            guard let self,!showsOverlayInRecordings else{return}
            mine.forEach{$0.sharingType = .none}
        }
    }
    /// Events that must not touch the job on screen: a peek, and a second job
    /// running beside it.
    private func besides(_ v:[String:Any])->Bool{
        let phase=v["phase"] as? String
        if phase=="peek"{peek();return true}
        if phase=="timer"&&v["beside"] as? Bool==true{timed(v);return true}
        if phase=="side"{
            replies.present(self,title:v["state"] as? String=="started" ? "On it, on the side":"Couldn’t start that one",
                            text:v["text"] as? String ?? "",final:true)
            return true
        }
        // Done beside the running job (the volume): say so and leave the job be.
        if v["beside"] as? Bool==true{step(v["detail"] as? String ?? "");return true}
        // A countdown or a question needs the owner, whichever job asks.
        guard v["lane"] as? String=="side",phase != "hold",phase != "codex_review" else{return false}
        if phase=="codex_text",v["final"] as? Bool==true,let body=v["body"] as? String{
            NSSound(named:"Glass")?.play()
            replies.present(self,title:"Done on the side",text:body,final:true)
        }else if phase=="codex",["failed","offline","expired"].contains(v["state"] as? String ?? ""){
            replies.present(self,title:"The side job stopped",text:v["detail"] as? String ?? "",final:true)
        }
        return true
    }
    private func capture(_ next:Captured){
        if case .briefly(let timer)=captured{timer.cancel()}
        captured=next
        let shown=showsOverlayInRecordings
        let sharing:NSWindow.SharingType=shown ? .readOnly:.none
        hub.sharingType=sharing;glass.sharingType=sharing
        // The typed conversation only shows under the standing choice.
        if case .always=next{entry.sharingType = .readOnly}else{entry.sharingType = .none}
        guides.includeInRecording=shown
        recordingItem?.state=shown ? .on:.off
        recordingItem?.title=shown ? "Hide controls and replies from recordings":"Show controls and replies in recordings for 15 minutes"
    }
    func endOverlaySharing(){capture(standing)}
    @objc func toggleOverlaySharing(){
        if showsOverlayInRecordings{capture(.hidden);return}
        guard workSession.phase.available else{return}
        // A temporary user choice. Never expose the settings, pairing screen
        // or saved drafts. This changes visibility only. No recorder starts.
        capture(.briefly(Task{[weak self] in
            do{try await Task.sleep(for:.seconds(900))}catch{return}
            self?.endOverlaySharing()
        }))
    }
    let savedItems=SavedItems()
    var agent=AgentMode.local
    let models=ModelPanel()
    let providers=Providers()
    let activity=ActivityPanel()
    let runWindow=RunWindow()
    let workSession=WorkSession()
    let phone=PhoneBridge()
    let phoneControl=PhoneControl()
    let access=PrivacyMenu()
    var usingModel=""
    /// Whose model is answering and what pays for it, shown wherever Pilot is.
    var payer=Payer()
    private let payerLine=NSMenuItem()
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
    private var releaseWork:DispatchWorkItem?
    var status:NSStatusItem!
    var anchor=CGPoint.zero
    var dragging=false
    var showingShelf=false
    var connected=false{didSet{if connected{standByLater(1.5)}}}
    var companionAttached=false
    let diagnostics=Diagnostics()
    var child:Process?
    // One owner for where Pilot is and what the microphone is doing. The orb
    // and the line are drawn from these and from nothing else.
    private(set) var presence=Presence.idle{didSet{
        if case .working=presence{}else{workScreen=nil}
        render()
    }}
    /// The screen the request in flight last acted on.
    private var workScreen:NSScreen?
    private var pointerWatch:Any?
    private(set) var mic=Presence.Mic.off{didSet{render()}}
    var isListening:Bool{mic == .listening}
    /// "Hey Pilot". Off until she turns it on: it keeps the mic open.
    private(set) var handsFree=UserDefaults.standard.bool(forKey:"PilotHandsFree")
    private var wake=WakeWord()
    private var wakeItem:NSMenuItem?
    private var rearm:DispatchWorkItem?
    private var lull:DispatchWorkItem?
    private var screensAsleep=false
    private var slow=false{didSet{render()}}
    private var slowWork:DispatchWorkItem?
    private var expiry:DispatchWorkItem?
    private var lastReport=""
    var speech:PilotSpeech?
    let voiceReply=PilotVoiceReply()
    var listening:Task<Void,Never>?
    var generation:UInt64=0
    var returnWork:DispatchWorkItem?
    var recentPoint:CGPoint?
    /// The last thing Pilot acted on for this request: where its answer belongs.
    var interest:(point:CGPoint,at:Double)?
    var activeSince=0.0
    private var recentFields=[(CGRect,Double)]()
    var feed=false
    var micTitle:NSMenuItem!
    var displayTitle:NSMenuItem!
    var panelTitle:NSMenuItem!
    var visible=true
    var readerCount=0
    var peers=[PeerLink]()

    private func installMenu(){
        status=NSStatusBar.system.statusItem(withLength:NSStatusItem.squareLength)
        // AppKit remembers a hidden icon for good, and with no Dock icon that
        // leaves no way into the menu. Self tests keep their own memory.
        status.autosaveName=diagnostics.enabled ? "PilotSelfTest":"PilotMenu"
        status.isVisible = !diagnostics.enabled
        status.button?.image=Pip.menuIcon()
        status.button?.toolTip="CircuitPaw Pilot"
        let menu=NSMenu()
        func item(_ title:String,_ action:Selector,_ shortcut:String="")->NSMenuItem{
            let entry=NSMenuItem(title:title,action:action,keyEquivalent:shortcut)
            entry.target=self;menu.addItem(entry);return entry
        }
        payerLine.title=payer.sentence;payerLine.image=payer.icon()
        menu.addItem(payerLine)
        _=item("Settings…",#selector(openSettings),",")
        menu.addItem(.separator())
        micTitle=item("Start listening",#selector(microphone),"d")
        wakeItem=item("Start by saying “Hey Pilot”",#selector(toggleHandsFree))
        wakeItem?.state=handsFree ? .on:.off
        _=item("Type an instruction",#selector(keyboard))
        _=item("Models and reasoning…",#selector(openModels),"m")
        _=item("Add Claude API key…",#selector(addClaudeKey))
        _=item("Add OpenAI API key…",#selector(addOpenAIKey))
        attachAccount(menu)
        access.install(self,on:menu)
        _=item("History…",#selector(openRuns))
        _=item("Activity",#selector(openActivity))
        recordingItem=item("Show controls and replies in recordings for 15 minutes",#selector(toggleOverlaySharing))
        recordingItem?.toolTip="Includes the pill, replies and annotations. Turns off when this Mac locks."
        if ActivityPanel.example != nil{_=item("Watch the voice test",#selector(watchDemo))}
        panelTitle=item("Hide controls",#selector(toggle))
        displayTitle=item("Observe while idle",#selector(observe))
        let awake = item("Keep awake for 90 minutes", #selector(toggleAwake))
        workSession.install(on:self,menu:awake)
        let onMac=item("Ask: My Mac",#selector(askMyMac))
        let control=item("Ask: My iPhone",#selector(askMyPhone))
        onMac.state = .on
        phoneControl.linked={ [weak self] in self?.peers.map{($0.peer.name,$0.peer.ssh)} ?? []}
        phoneControl.changed={ [weak self,weak onMac,weak control] in
            guard let self else{return}
            let state=self.phoneControl.state
            let phone=self.phoneControl.chosen
            control?.state=phone ? .on:.off
            onMac?.state=phone ? .off:.on
            control?.toolTip=self.phoneControl.summary
            control?.title=state == .locked ? "Ask: My iPhone (unlock it)":"Ask: My iPhone"
            self.phone.phoneControlChanged()
            self.models.shell.refresh()
        }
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
                link.changed={ [weak self,weak link] state in
                    guard let self,let link else{return}
                    switch state{
                    case .connecting: if !link.quiet {update("Connecting",profile.name);hud.react(.thinking)}
                    case .online:
                        wire.send(["kind":"refresh_peers"])
                        if presence.held{link.control("stop")}
                        else{wire.send(["kind":"saved_sync","peer":profile.id,"explicit":false])}
                        update("Connected",profile.name);if !link.quiet {hud.react(.done)}
                    case .failed:if !link.quiet {update("Can’t connect",profile.name);hud.react(.puzzled)}
                    case .offline:
                        wire.send(["kind":"refresh_peers"])
                        update("Disconnected",profile.name)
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
    @objc func addClaudeKey(){
        models.show(.claude,focus:true,focusAPIKey:true)
    }
    @objc func addOpenAIKey(){
        models.show(.codex,focus:true,focusAPIKey:true)
    }
    /// Saves an API key directly into the owner's Keychain via `/usr/bin/security -i`
    /// off the main actor so Keychain prompts never stall UI rendering.
    func saveAPIKey(provider:String,rawKey:String,completion:@escaping (Bool,String)->Void){
        let isClaude = provider == "claude"
        let name = isClaude ? "Claude" : "OpenAI"
        let prefix = isClaude ? "sk-ant-" : "sk-"
        let item = isClaude ? "Pilot Claude API key" : "Pilot OpenAI API key"
        let key=rawKey.trimmingCharacters(in:.whitespacesAndNewlines)
        guard key.hasPrefix(prefix), isClaude || !key.hasPrefix("sk-ant-"),
            key.allSatisfy({$0.isASCII && ($0.isLetter || $0.isNumber || $0=="-" || $0=="_")}) else{
            completion(false,"That is not a valid \(name) API key")
            return
        }
        DispatchQueue.global(qos:.userInitiated).async { [weak self] in
            let tool=Process(),input=Pipe()
            tool.executableURL=URL(fileURLWithPath:"/usr/bin/security")
            tool.arguments=["-i"];tool.standardInput=input
            var status:Int32 = -1
            do{
                try tool.run()
                input.fileHandleForWriting.write(Data("add-generic-password -U -a pilot -s \"\(item)\" -w \(key)\n".utf8))
                try input.fileHandleForWriting.close()
                tool.waitUntilExit()
                status = tool.terminationStatus
            }catch{
                DispatchQueue.main.async { completion(false,"Could not open Keychain") }
                return
            }
            DispatchQueue.main.async {
                guard status==0 else{ completion(false,"Keychain refused to save the key"); return }
                guard let self else{ completion(true,"\(name) API key saved in Keychain"); return }
                try? FileManager.default.removeItem(at:PilotWire.directory.appendingPathComponent("openai-dry"))
                self.models.refreshReadiness()
                self.update("\(name) API key saved","Ready to use")
                if self.connected && self.agent.connected {
                    self.restartEngine()
                }
                completion(true,"\(name) API key saved in Keychain")
            }
        }
    }
    /// Removes a saved Pilot API key from Keychain off the main actor.
    func removeAPIKey(provider:String,completion:@escaping (Bool,String)->Void){
        let isClaude = provider == "claude"
        let name = isClaude ? "Claude" : "OpenAI"
        let item = isClaude ? "Pilot Claude API key" : "Pilot OpenAI API key"
        DispatchQueue.global(qos:.userInitiated).async { [weak self] in
            let tool=Process()
            tool.executableURL=URL(fileURLWithPath:"/usr/bin/security")
            tool.arguments=["delete-generic-password","-s",item]
            tool.standardOutput=FileHandle.nullDevice;tool.standardError=FileHandle.nullDevice
            do{
                try tool.run()
                tool.waitUntilExit()
            }catch{
                DispatchQueue.main.async { completion(false,"Could not open Keychain") }
                return
            }
            DispatchQueue.main.async {
                guard let self else{ completion(true,"\(name) API key removed"); return }
                try? FileManager.default.removeItem(at:PilotWire.directory.appendingPathComponent("openai-dry"))
                self.models.refreshReadiness()
                self.update("\(name) API key removed","Using plan when signed in")
                if self.connected && self.agent.connected {
                    self.restartEngine()
                }
                completion(true,"\(name) API key removed")
            }
        }
    }
    /// A running engine picks up a new key only when it connects again.
    private func restartEngine(){
        guard let old=child,old.isRunning else{return reconnect()}
        old.terminationHandler={ [weak self] _ in DispatchQueue.main.asyncAfter(deadline:.now()+0.3){
            guard let self else{return}
            self.child=nil;self.connected=false;self.reconnect()
        }}
        wire.send(["kind":"stop"]);old.terminate()
    }
    func applicationDidFinishLaunching(_ note:Notification){
        installMenu()
        attachDesk()
        configureModels()
        guides.behind=diagnostics.enabled
        startTimers()
        guides.changed={ [weak self] in self?.phone.guidesChanged() }
        guides.avoid={ [weak self] in
            guard let self else{return []}
            let cutoff=CACurrentMediaTime()-3.5
            recentFields.removeAll{$0.1<cutoff}
            return ([hub,entry,shelf] as [NSWindow]).compactMap{$0.isVisible ? $0.frame:nil} + recentFields.map{$0.0}
        }
        hub.contentView=hud
        if let screen=NSScreen.main {
            let v=screen.visibleFrame
            anchor=CGPoint(x:(v.midX-PilotHUD.size.width/2).rounded(),y:v.maxY-PilotHUD.size.height-6)
        }
        hub.setFrame(.init(origin:anchor,size:PilotHUD.size),display:true)
        capture(standing)
        if diagnostics.enabled{visible=false}
        else if PilotWire.phoneOnly || (CommandLine.arguments.contains("--prepare-paired-iphone") &&
                 ProcessInfo.processInfo.environment["PILOT_PHONE_COMPANION"]=="1"){
            // A second menu bar controller can share tasks without placing a
            // second pill over a Mac already attached to another MCP client.
            visible=false
            status.button?.image=NSImage(systemSymbolName:"iphone",accessibilityDescription:"Pilot for iPhone")
            status.button?.toolTip="Pilot for iPhone"
            panelTitle.title="Show controls"
        }else{showControls()}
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
        hud.dragState={ [weak self] moving in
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
        hud.orb.click={ [weak self] _ in
            guard let self else{return}
            if presence.held{pause()}else{microphone()}
        }
        hud.orb.makeMenu={ [weak self] in self?.orbMenu() ?? NSMenu() }
        hud.pill.type={ [weak self] in self?.keyboard() }
        pointerWatch=NSEvent.addGlobalMonitorForEvents(matching:[.mouseMoved,.leftMouseUp]){ [weak self] _ in
            MainActor.assumeIsolated{self?.followPointer()}
        }
        hud.pill.stop={ [weak self] in self?.stop() }
        entry.changed={ [weak self] text in
            guard let self,!presence.held,!isListening else{return}
            controlPreview.update(text,source:.editor,in:self)
            hud.react(.following,toward:CGPoint(x:0.34*CGFloat(min(text.count,36))/36-0.17,y:0.7))
            if shelf.isVisible{shelf.place(by:hub,entry:entry)}
        }
        entry.hidden={ [weak self] in
            guard let self else{return}
            controlPreview.clear(.editor,in:self)
        }
        entry.submit={ [weak self] text in
            self?.instruct(text)
        }
        goalTimeline.onUndo={ [weak self] in
            self?.wire.send(["kind":"undo_last"])
        }
        goalTimeline.onPauseResume={ [weak self] in
            self?.pause()
        }
        goalTimeline.onReplayGoal={ [weak self] goalId in
            self?.wire.send(["kind":"replay_goal","goal_id":goalId])
        }
        goalTimeline.onInjectConstraint={ [weak self] constraint in
            self?.wire.send(["kind":"goal_edit","op":"inject_constraint","constraint":constraint])
        }
        goalTimeline.onAutopsyRepair={ [weak self] card in
            guard let self else{return}
            switch card.action{
            case "open_local_models","switch_provider":
                self.openModels()
            case "run_ready_check","open_client_tool_check":
                self.openSettings()
            case "undo_and_retry":
                self.wire.send(["kind":"undo_last"])
            case "inspect_and_resume":
                self.wire.send(["kind":"autopsy_repair","action":card.action])
            default:
                if card.autoRepairAllowed{
                    self.wire.send(["kind":"autopsy_repair","action":card.action])
                }
            }
        }
        goalTimeline.onLaunchRecipe={ [weak self] card in
            self?.wire.send(["kind":"launch_recipe","recipe_id":card.recipeID])
        }
        goalTimeline.onHandoffSession={ [weak self] targetNode in
            self?.wire.send(["kind":"handoff_session","target_node":targetNode])
        }
        goalTimeline.onReconnectFleetPeer={ [weak self] nodeID in
            self?.wire.send(["kind":"reconnect_peer","node_id":nodeID])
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
            cancelWriter();shelf.clear();guides.clear();countdown.hide();goalTimeline.orderOut(nil)
            endSpeech()
            update("Disconnected","Use Reconnect");idle()
        }}
        awaitProvider()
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
        if !visible{toggle()}else{showControls()}
        hud.react(.following,force:true)
        return true
    }
    /// The one way the controls come up: the orb grows in and the microphone
    /// starts with it. It never opens a permission prompt by itself.
    func showControls(){
        hub.orderFrontRegardless()
        hud.appear()
        listenOnOpen()
    }
    private var openedAt:Date?
    /// An install reopens Pilot with nobody there, so that once it stays quiet.
    private var quiet=CommandLine.arguments.contains("--quiet")
    private func listenOnOpen(){
        if quiet {quiet=false;return}
        guard !diagnostics.enabled,mic == .off,!presence.held else{return}
        openedAt=Date()
        startOpening()
    }
    // Reopening at launch waits for the engine, so no first word is dropped.
    private func startOpening(){
        guard let asked=openedAt,connected,workSession.phase.available,visible,mic == .off,!presence.held else{return}
        openedAt=nil
        guard Date().timeIntervalSince(asked)<8,
              AVCaptureDevice.authorizationStatus(for:.audio) == .authorized,
              AVCaptureDevice.default(for:.audio) != nil else{return}
        microphone()
    }
    #if PILOT_FILM
    func filmListening(){mic = .listening}
    #endif
    func apply(_ event:Presence.Event){
        if case .started=event{interest=nil}
        let next=presence.after(event)
        guard next != presence else{return}
        expiry?.cancel();expiry=nil
        presence=next
        if case let .said(text)=next{
            let item=DispatchWorkItem{[weak self] in self?.apply(.expired)}
            expiry=item
            DispatchQueue.main.asyncAfter(deadline:.now()+Presence.resultSeconds(text),execute:item)
        }
    }
    private func render(){
        var away:String?
        if let work=workScreen,let here=hub.screen,work.frame != here.frame{away=Placement.name(of:work.frame,from:here.frame,among:NSScreen.screens.map(\.frame))}
        hud.show(presence,mic:mic,slow:slow,away:away)
        if case .working=presence{entry.letThrough(true)}else{entry.letThrough(false)}
    }
    /// The orb stays on the screen her pointer is on.
    private func followPointer(){
        guard visible,!dragging,!entry.isVisible,let here=hub.screen,
              let hers=NSScreen.screens.first(where:{$0.frame.contains(NSEvent.mouseLocation)}),hers.frame != here.frame else{return}
        anchor=Placement.carry(anchor,size:hub.frame.size,from:here.visibleFrame,to:hers.visibleFrame)
        hub.setFrameOrigin(anchor)
        if shelf.isVisible{shelf.place(by:hub,entry:entry)}
        render()
    }
    /// "Connecting" appears only when the engine or the agent is taking long.
    func awaitProvider(){
        let waiting = !connected || !companionAttached || agent == .connecting
        if !waiting{slowWork?.cancel();slowWork=nil;slow=false;return}
        guard slowWork==nil,!slow else{return}
        let item=DispatchWorkItem{[weak self] in self?.slowWork=nil;self?.slow=true}
        slowWork=item
        DispatchQueue.main.asyncAfter(deadline:.now()+1.2,execute:item)
    }
    private func orbMenu()->NSMenu{
        let menu=NSMenu()
        func item(_ title:String,_ action:Selector){
            let entry=NSMenuItem(title:title,action:action,keyEquivalent:"")
            entry.target=self;menu.addItem(entry)
        }
        // A line with no action reads as a label, not a button.
        let paying=NSMenuItem(title:payer.sentence,action:nil,keyEquivalent:"");paying.image=payer.icon()
        menu.addItem(paying);menu.addItem(.separator())
        item(presence.held ? "Resume":"Pause",#selector(pause))
        item("Goal timeline...",#selector(toggleGoalTimeline))
        item("Type an instruction",#selector(keyboard))
        item("History…",#selector(openRuns))
        item("Models and reasoning…",#selector(openModels))
        item("Settings…",#selector(openSettings))
        menu.addItem(.separator())
        item("Hide controls",#selector(toggle))
        item("Quit Pilot",#selector(leave))
        return menu
    }
    @objc private func toggleGoalTimeline(){
        wire.send(["kind":"goal_status"])
        goalTimeline.toggle(near:hub.frame,on:hub.screen)
    }
    func applicationWillTerminate(_ n:Notification){
        RunMonitor.shared.stopAll(.unverified,"Pilot closed before completion.")
        RunMonitor.shared.flush()
        access.dismiss()
        phone.end(quitting:true)
        phoneControl.stop()
        documentTask.cancel()
        maintenance.cancel()
        savedItems.cancel()
        models.directory.endObserving()
        workSession.close()
        cancelWriter();shelf.clear();guides.clear();countdown.hide()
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
        awaitProvider()
        if wire.connect(){connected=true;return}
        if child?.isRunning != true {
            do{
                let dir=PilotWire.directory
                for sub in ["","recipes","exports"]{
                    try FileManager.default.createDirectory(at:dir.appendingPathComponent(sub),withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
                }
                guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{update("Engine missing","Check app bundle");return}
                try Peer.writeIndex(peers.map(\.peer),to:dir)
                Peer.writeEngine(core,to:dir)
                let config=dir.appendingPathComponent("config.toml")
                if !FileManager.default.fileExists(atPath:config.path){
                    let defaults="[server]\nhost='127.0.0.1'\nport=8010\n[rust]\nbackground=true\noverlay=true\ntakeover_on_input=false\n[hub]\nenabled=true\nname=\"This Mac\"\nnodes_file=\"pilot-peers.json\"\nhealth_interval=15\n"
                    try defaults.write(to:config,atomically:true,encoding:.utf8)
                }else if let old=try? String(contentsOf:config,encoding:.utf8),old.contains("overlay=false"){
                    // Earlier builds wrote the click and typing marks off.
                    try old.replacingOccurrences(of:"overlay=false",with:"overlay=true").write(to:config,atomically:true,encoding:.utf8)
                }
                let proc=Process()
                proc.executableURL=core
                var env=ProcessInfo.processInfo.environment
                // A self test runs beside the installed app, which holds 8010.
                let port=diagnostics.enabled ? env["PILOT_LAB_PORT"] ?? "8010":"8010"
                proc.arguments=["serve","--config",config.path,"--host","127.0.0.1","--port",port]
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
        if visible{showControls();if showingShelf {presentShelf()}}else{guides.clear();showingShelf=shelf.isVisible;hub.orderOut(nil);shelf.orderOut(nil);entry.orderOut(nil);glass.orderOut(nil)}
        panelTitle.title=visible ? "Hide controls":"Show controls"
    }
    @objc func toggleAwake(){workSession.toggleLease()}
    @objc func observe(){
        guard connected,workSession.phase.available else{return}
        feed.toggle()
        wire.send(["kind":"observe","on":feed])
    }
    @objc func pause(){
        phoneControl.cancelTask()
        wire.send(["kind":presence.held ? "resume":"pause"])
    }
    @objc func stop(){
        phoneControl.cancelTask()
        workSession.finishLease()
        endSpeech()
        wire.send(["kind":"stop"])
        interrupt("Stopped")
    }
    /// "Pilot stop", said, typed or sent from the phone.
    func killSwitch(){
        if handsFree{toggleHandsFree()}
        rearm?.cancel()
        stop()
        update("Stopped","Mic off. Click the cat to talk again")
    }
    /// The chat holds everything asked, done and answered in this sitting.
    @objc func history(){
        if entry.isVisible{entry.ignoresMouseEvents=false;entry.makeKeyAndOrderFront(nil)}else{keyboard()}
    }
    @objc func keyboard(){
        if !visible{toggle()}
        if entry.isVisible && entry.isKeyWindow{entry.orderOut(nil);return}
        if entry.isVisible{
            entry.ignoresMouseEvents=false
            entry.makeKeyAndOrderFront(nil);entry.makeFirstResponder(entry.editor)
            return
        }
        followPointer()
        let area=(hub.screen ?? NSScreen.main)?.visibleFrame ?? hub.frame
        entry.widen(for:area)
        entry.anchoredAbove=false
        entry.fit()
        let below=hub.frame.minY-entry.frame.height-5
        let y=below>area.minY ? below:hub.frame.maxY+5
        entry.anchoredAbove=y>hub.frame.maxY
        entry.setFrameOrigin(Placement.clamp(.init(x:(hub.frame.midX-entry.frame.width/2).rounded(),y:y),size:entry.frame.size,in:area))
        entry.makeKeyAndOrderFront(nil)
        entry.makeFirstResponder(entry.editor)
        // Typing sends no partials, so ask for the front window read now.
        if connected,!presence.held{wire.send(["kind":"warm"])}
        if shelf.isVisible{shelf.place(by:hub,entry:entry)}
    }
    // An explicit Stop, lock or disconnect invalidates pending callbacks.
    // A normal second tap instead drains the current utterance.
    func endSpeech(){
        if speechID != 0{RunMonitor.shared.finish(speechID,.interrupted,"Dictation ended before a final transcript.")}
        controlPreview.clear(.speech,in:self)
        generation &+= 1
        mic = .off
        apply(.dropped)
        speechID = 0
        speech?.stop();speech=nil
        listening?.cancel();listening=nil
        micTitle?.title="Start listening"
        status?.button?.image=Pip.menuIcon()
        lull?.cancel();wake.sleep()
        standByLater()
    }
    @objc func toggleHandsFree(){
        handsFree.toggle()
        UserDefaults.standard.set(handsFree,forKey:"PilotHandsFree")
        wakeItem?.state=handsFree ? .on:.off
        if handsFree{
            // Turning it on is the moment to ask for the mic, if it was never asked.
            if AVCaptureDevice.authorizationStatus(for:.audio) == .notDetermined{
                AVCaptureDevice.requestAccess(for:.audio){_ in DispatchQueue.main.async{[weak self] in self?.standBy()}}
            }else{standBy()}
        }else if mic == .standby{endSpeech();update("Ready","Mic off")}
    }
    /// Waits for the wake phrase whenever nothing else holds the mic.
    private func standBy(){
        // Stopped or paused Pilot still waits: saying its name is asking for it.
        guard handsFree,!screensAsleep,mic == .off,connected,workSession.phase.available,!diagnostics.enabled,
              AVCaptureDevice.authorizationStatus(for:.audio) == .authorized,
              AVCaptureDevice.default(for:.audio) != nil else{return}
        openMic(waiting:true)
    }
    func standByLater(_ seconds:Double=0.6){
        rearm?.cancel()
        guard handsFree else{return}
        let work=DispatchWorkItem{[weak self] in self?.standBy()}
        rearm=work
        DispatchQueue.main.asyncAfter(deadline:.now()+seconds,execute:work)
    }
    /// An open mic keeps the Mac from sleeping, so waiting stops with the screen.
    func screens(asleep:Bool){
        screensAsleep=asleep
        if asleep{rearm?.cancel();if mic == .standby{endSpeech()}}
        else{standByLater()}
    }
    /// Awake until the talking stops, then back to waiting with the mic as it is.
    private func attendUntilQuiet(){
        lull?.cancel()
        guard let until=wake.deadline else{return}
        let work=DispatchWorkItem{[weak self] in
            guard let self,handsFree,mic == .listening,wake.lapsed(ProcessInfo.processInfo.systemUptime) else{return}
            if case .working=presence{wake.stay(at:ProcessInfo.processInfo.systemUptime);attendUntilQuiet();return}
            wake.sleep();mic = .standby
            controlPreview.clear(.speech,in:self)
            if !presence.held{apply(.dropped);update("Ready","Say “Hey Pilot”")}
        }
        lull=work
        DispatchQueue.main.asyncAfter(deadline:.now()+max(0,until-ProcessInfo.processInfo.systemUptime)+0.2,execute:work)
    }
    /// The words that are for Pilot, or nil while it waits for its name.
    private func wakeHears(_ text:String,final:Bool)->String?{
        var working=false
        if case .working=presence{working=true}
        let waiting=wake.phase == .waiting
        let heard=wake.hear(text,final:final,at:ProcessInfo.processInfo.systemUptime,working:working)
        if heard == .nothing{return nil}
        if waiting,wake.phase != .waiting{
            if presence.held{pause()}
            NSSound(named:"Tink")?.play()
            mic = .listening
            update("Listening","On device")
        }
        attendUntilQuiet()
        if case .words(let words)=heard{return words}
        return nil
    }
    @objc func microphone(){
        guard connected else{reconnect();return}
        switch mic{
        case .standby:
            // The key while it waits is the wake phrase without the words.
            wake.attend(at:ProcessInfo.processInfo.systemUptime)
            NSSound(named:"Tink")?.play()
            mic = .listening
            update("Listening","On device")
            attendUntilQuiet()
            return
        case .listening:
            mic = .finishing
            micTitle.title="Cancel last phrase"
            update("Finishing","Last words")
            speech?.stop()
            return
        case .starting,.finishing:
            endSpeech();update("Ready","Mic off");return
        case .off:break
        }
        openMic(waiting:false)
    }
    private func openMic(waiting:Bool){
        guard workSession.phase.available else{update("Mic off","Desktop unavailable");return}
        let token=generation
        let bridge=wire
        #if PILOT_SESSION_PROOF
        guard let source=SessionProof.shared.audio else{return}
        #endif
        let rec=PilotSpeech(result:{[weak self] _,final,spoken,_ in
            DispatchQueue.main.async{ [weak self] in
                guard let self,generation==token else{return}
                if KillSwitch.heard(spoken){killSwitch();return}
                var text=spoken
                if handsFree{
                    guard let asked=wakeHears(spoken,final:final) else{return}
                    text=asked
                }
                #if PILOT_SESSION_PROOF
                SessionProof.shared.transcript(final,text)
                #endif
                if self.speechID==0{self.speechID=DispatchTime.now().uptimeNanoseconds;artStudio.directed(self.speechID)}
                if final{self.controlPreview.clear(in:self);self.phone.redirected()}
                else{self.controlPreview.update(text,source:.speech,in:self)}
                RunMonitor.shared.begin(self.speechID,origin:.macVoice)
                RunMonitor.shared.heard(self.speechID,text:text,final:final)
                if final,Replies.asksAgain(text),replies.again(self){
                    // The engine may have started on the first words.
                    bridge.send(["kind":"abandon","id":self.speechID])
                    RunMonitor.shared.finish(self.speechID,.answer,"Showed the last answer again.")
                    self.speechID=0;return
                }
                if final,!text.isEmpty,routePhone(text,fromPhone:false){
                    // The engine may have started on the first words.
                    bridge.send(["kind":"abandon","id":self.speechID])
                    RunMonitor.shared.finish(self.speechID,.unverified,"Handed to iPhone control.")
                    entry.asked(text);self.speechID=0;return
                }
                if !final && !engineMayHearEarly(text){update("Listening",text);return}
                bridge.send(["id":self.speechID,"kind":final ? "final":"partial","text":text,"voice":true,"hold":holdsEarly])
                // Dispatch the action first. Presentation never waits on inference.
                if !text.isEmpty{apply(final ? .started(text):.heard(text))}
                if final{
                    if !text.isEmpty{entry.asked(text)}
                    providers.prepareForRequest(self)
                    activity.receive(["kind":"final","text":text])
                    self.speechID=0
                }
                if !presence.held && !final && mic == .listening{update("Listening",text)}
            }
        },level:{[weak self] amount in DispatchQueue.main.async{ [weak self] in
            guard let self,generation==token,mic == .listening else{return}
            hud.meter(amount)
        }},
        state:{ [weak self] value in DispatchQueue.main.async{ [weak self] in
            guard let self, generation==token else{return}
            #if PILOT_SESSION_PROOF
            SessionProof.shared.status(value)
            #endif
            guard mic != .finishing else{return}
            if value=="Listening",handsFree,wake.phase == .waiting{
                mic = .standby
                update("Ready","Say “Hey Pilot”")
                return
            }
            if value=="Listening"{mic = .listening}
            update(value,"On device")
        }},glance:{[weak self] words in
            DispatchQueue.main.async{ [weak self] in
                guard let self,generation==token else{return}
                if KillSwitch.heard(words){killSwitch();return}
                var text=words
                if handsFree{
                    // Only the sure ear may wake Pilot.
                    guard let asked=wake.glance(words) else{return}
                    text=asked
                }
                if speechID==0{speechID=DispatchTime.now().uptimeNanoseconds;artStudio.directed(speechID)}
                guard engineMayHearEarly(text) else{return}
                controlPreview.update(text,source:.speech,in:self)
                bridge.send(["id":speechID,"kind":"partial","text":text,"voice":true,"quick":true,"hold":holdsEarly])
            }
        },onCutTts:{[weak self] in
            DispatchQueue.main.async{ [weak self] in self?.voiceReply.stop() }
        },onBargeIn:{[weak self] badge in
            DispatchQueue.main.async{ [weak self] in self?.hud.pulseBargeIn(badge) }
        })
        speechID=0
        if waiting{wake.sleep()}else if handsFree{wake.attend(at:ProcessInfo.processInfo.systemUptime);attendUntilQuiet()}
        mic = .starting
        speech=rec
        micTitle.title="Finish speaking"
        status.button?.image=NSImage(systemSymbolName:"mic.fill",accessibilityDescription:waiting ? "Pilot is waiting for Hey Pilot":"Pilot is listening")
        if !waiting{update("Starting mic","On device")}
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
                    // Nothing answered this turn, so the phone must not stay on "Listening".
                    let unanswered=["Finishing","Listening"].contains(lastTitle)
                    endSpeech()
                    if unanswered{update("Ready","Mic off")}
                }
                #endif
            }catch{
                DispatchQueue.main.async{[weak self] in
                    guard let self,generation==token else{return}
                    // A long stretch of talk that was not for Pilot fills the recognizer.
                    // Nothing was asked, so start again without saying anything.
                    if mic == .standby,let issue=error as? SpeechIssue,!issue.needsSetup{endSpeech();return}
                    let attempt=speechID==0 ? DispatchTime.now().uptimeNanoseconds:speechID
                    RunMonitor.shared.begin(attempt,origin:.macVoice)
                    RunMonitor.shared.finish(attempt,.blocked,"Dictation stopped. "+error.localizedDescription)
                    endSpeech()
                    update("Mic off",error.localizedDescription)
                    // A broken mic or permission is not retried in a loop.
                    if (error as? SpeechIssue)?.needsSetup != false{rearm?.cancel()}
                    if let issue=error as? SpeechIssue,issue.needsSetup,!diagnostics.enabled,workSession.phase.available{
                        settings(.privacy);models.shell.privacy.select(.microphone)
                    }
                }
            }
        }
    }
    var speechID:UInt64=0
    // Words the microphone and the held state already put on the line.
    private static let quiet:Set<String>=["Listening","Starting mic","Finishing","Ready","Stopped","Paused","Pilot"]
    private var lastTitle=""
    func update(_ title:String,_ note:String){
        lastTitle=title
        phone.update(title,note)
        if Self.quiet.contains(title){lastReport=""}
        else{lastReport=title;apply(.report(title))}
        switch title {
        case "Listening","Starting mic": hud.react(.listening)
        case "Ready": hud.react(.ready)
        case "Stopped","Paused","Resume first":hud.react(.paused)
        case "Disconnected","Engine offline","Check result","Review needed","No agent listening":hud.react(.puzzled)
        case "Handed to agent":hud.react(.thinking)
        default:break
        }
    }
    /// The request in flight is over: the line shows what came of it.
    func idle(){apply(.settled(lastReport))}
    /// Events after which nothing more happens for the request in flight.
    /// Handlers that finish a request later call idle() themselves.
    private static func ends(_ v:[String:Any])->Bool{
        // A finished tool call, from any agent, says nothing about her request.
        if v["tool"] as? Bool==true{return false}
        switch v["phase"] as? String{
        case "ready","status","review","codex_review","queued","steered","unavailable","failed",
             "artifact_error","pending_instruction","complete","calculation","point_result",
             "press_result","form_result","dismissed","selection_error","show_models",
             "choose_agent","preference","model_feedback","display_command","save_draft",
             "note_ready","timer":return true
        case "codex":return ["failed","expired","offline"].contains(v["state"] as? String ?? "")
        case "codex_text":return v["final"] as? Bool==true
        default:return false
        }
    }
    func speakReply(_ text:String){
        voiceReply.speak(
            text,
            onStart:{ [weak self] spoken in self?.speech?.notifyTtsStarted(spoken) },
            onEnd:{ [weak self] in self?.speech?.notifyTtsEnded() }
        )
    }
    func interrupt(_ label:String){
        voiceReply.stop()
        RunMonitor.shared.stopAll(.interrupted,label)
        controlPreview.clear(in:self)
        artStudio.cancel();endOverlaySharing()
        phone.interrupted(label)
        providers.clear()
        agentMode(.local)
        documentTask.cancel()
        maintenance.cancel()
        savedItems.cancel()
        cancelWriter();shelf.clear();guides.clear();countdown.hide();replies.clear(self);showingShelf=false;entry.orderOut(nil)
        apply(label=="Paused" ? .pause:.stop);update(label,"Press play to resume")
        let point=canvas.map{$0.motion.point(CACurrentMediaTime()-$0.motion.began)}
        canvas?.holding=false;releaseWork?.cancel()
        if glass.isVisible,let p=point{canvas?.animate(.interrupted,from:p,to:p,box:.zero)}
    }
    func receive(_ v:[String:Any]){
        RunMonitor.shared.packet(v)
        if besides(v){return}
        if v["phase"] as? String == "speak_reply", let text = v["text"] as? String {
            speakReply(text)
            return
        }
        phone.withSource(v){receiveEvent(v)}
        awaitProvider();startOpening()
        if Self.ends(v){idle()}
        if Self.jobOver(v){finishMotion()}
    }
    /// Events after which no further action can follow for this request.
    private static func jobOver(_ v:[String:Any])->Bool{
        if v["tool"] as? Bool==true{return false}
        switch v["phase"] as? String{
        case "codex_text":return v["final"] as? Bool==true
        case "codex":return ["failed","expired","offline","quiet"].contains(v["state"] as? String ?? "")
        case "failed":return true
        default:return false
        }
    }
    private var quietWork:DispatchWorkItem?
    /// The pick for this job is a bigger or slower one than usual.
    private var harder=false
    /// Says what is happening now, and if nothing new comes, says who is thinking.
    private func step(_ words:String){
        apply(.doing(words))
        entry.did(words)
        quiet(since:CACurrentMediaTime(),after:4)
    }
    /// Nothing new for a while: say so, with the seconds, so a long think never
    /// looks stuck. The tag beside this line already names who.
    private func quiet(since:CFTimeInterval,after:Double){
        quietWork?.cancel()
        let item=DispatchWorkItem{[weak self] in
            guard let self,case .working=presence else{return}
            let waited=Int(CACurrentMediaTime()-since)
            let thinking=harder ? "Thinking harder":"Thinking it through"
            apply(.doing(waited<8 ? thinking:waited<14 ? "\(thinking) · \(waited) s":"Say a change any time · \(waited) s"))
            quiet(since:since,after:2)
        }
        quietWork=item
        DispatchQueue.main.asyncAfter(deadline:.now()+after,execute:item)
    }
    /// The model line a job sends first. A bigger or slower pick is said out loud.
    func picked(_ packet:[String:Any]){
        let source=packet["source"] as? String ?? ""
        harder=["Stepped up","Provider rerouted"].contains(source)
            || ["high","xhigh","max","ultra"].contains(packet["effort"] as? String ?? "")
        guard case .working=presence else{return}
        if harder{step(source=="Provider rerouted" ? "Moved to another model":"Harder one, thinking more")}
        else{quiet(since:CACurrentMediaTime(),after:4)}
    }
    /// An agent outside Pilot never says its job is over, so a quiet pointer goes home.
    private func armRelease(){
        releaseWork?.cancel()
        let item=DispatchWorkItem{[weak self] in
            guard let self else{return}
            if case .working=presence{armRelease()}else{finishMotion()}
        }
        releaseWork=item
        DispatchQueue.main.asyncAfter(deadline:.now()+20,execute:item)
    }
    /// A timer or reminder asked for in plain words: kept here, answered at once.
    @discardableResult private func timed(_ v:[String:Any])->String{
        let said=timers.ask(v["ask"] as? String ?? "",seconds:v["seconds"] as? Int ?? 0,what:v["what"] as? String ?? "")
        if !phone.presentingOnPhone{replies.present(self,title:"",text:said,final:true)}
        update(said,"Local · Timer")
        return said
    }
    private func startTimers(){
        timers.chime={ [weak self] in if self?.diagnostics.enabled==false{NSSound(named:"Glass")?.play()} }
        timers.show={ [weak self] text in
            guard let self,replies.ring(self,text) else{return false}
            hud.react(.done,force:true)
            return true
        }
        timers.start()
    }
    func receiveEvent(_ v:[String:Any]){
        if v["phase"] as? String=="point_preview" {controlPreview.receive(v,in:self);return}
        // Where Pilot just marked: only the phone's view cares.
        if v["phase"] as? String=="mark"{phone.observeAction("mark",v);return}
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
        // A call by an agent is said in plain words, never by the tool's name.
        let detail=(v["call"] as? String).map{Presence.step(for:$0)} ?? v["detail"] as? String ?? ""
        if phase=="excel_access"{access.apply(v);return}
        if phase=="access_status"{access.apply(v);return}
        if phase=="goal_progress"{
            goalTimeline.apply(v)
            if let qfs=v["quiet_focus_shield"] as? [String:Any],
               let mode=qfs["mode"] as? String{
                hud.applyFocusShield(mode:mode,palette:qfs["palette"] as? String ?? "pilotSky")
            }
            if !hud.focusShieldCompact,let summary=goalTimeline.current.pillSummary{
                hud.pill.show(summary)
            }
            return
        }
        if phase=="focus_shield"{
            if let qfs=v["quiet_focus_shield"] as? [String:Any],
               let mode=qfs["mode"] as? String{
                hud.applyFocusShield(mode:mode,palette:qfs["palette"] as? String ?? "pilotSky")
            }
            return
        }
        if phase=="failure_autopsy"{
            goalTimeline.applyAutopsyPacket(v)
            return
        }
        if phase=="goal_recipes"{
            goalTimeline.applyRecipesPacket(v)
            return
        }
        if phase=="session_continuity"{
            goalTimeline.applyContinuityPacket(v)
            return
        }
        if phase=="game_shield" || phase=="windows_game_shield"{
            goalTimeline.applyGameShieldPacket(v)
            return
        }
        if phase=="fleet_auto_heal"{
            goalTimeline.applyFleetHealPacket(v)
            return
        }
        if phase=="fleet_drawer"{
            let rows=FleetPeerRow.parseDrawer(v)
            if !rows.isEmpty{models.shell.devices.applyFleetDrawer(rows)}
            return
        }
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
            if workSession.phase.available && (visible || diagnostics.guideTest) && !presence.held,let items=v["items"] as? [[String:Any]] {
                count=guides.apply(items,home:home)
            }else{count=nil}
            if nonce>0 {
                var ack:[String:Any]=["kind":"painted","nonce":nonce,"drawn":count ?? 0,"visible":count != nil]
                if v["see"] as? Bool==true,count != nil,let fresh=guides.fresh{
                    guides.reveal(for:fresh.settle+1.5)
                    ack["box"]=[fresh.box.minX,fresh.box.minY,fresh.box.width,fresh.box.height]
                    ack["settle"]=fresh.settle
                }
                wire.send(ack)
            }
            return
        }
        if providers.hasOffer && ["scope","results","document","draft","report","grid","note_ready","queued","typing","navigating","click","review"].contains(phase){
            providers.clear();shelf.clear()
        }
        // Who pays is worth knowing even while Pilot is paused.
        if payer.read(v){hud.paid(payer);payerLine.title=payer.sentence;payerLine.image=payer.icon()}
        if phase=="payer"||phase=="meter"{return}
        if !presence.held && savedItems.receive(v,self){return}
        if !presence.held && artStudio.receive(v,self){return}
        if !presence.held && maintenance.receive(v,self){return}
        if !presence.held && documentTask.receive(v,self){return}
        if !presence.held && handleAgent(v){return}
        if !presence.held && deskEvent(v){return}
        switch phase{
        // PhoneBridge has already aimed the phone's view; the pill has nothing to add.
        case "zoom":break
        case "hello","status","ready":
            peers.forEach{$0.resume()}
            let wasStopped=presence.held
            if wasStopped && phase=="ready" && detail.lowercased() != "stopped"{peers.forEach{$0.control("resume")}}
            readerCount=(v["waiting"] as? Int) ?? (detail=="Agent listening" ? 1:0)
            if detail=="paused"||detail=="stopped"{interrupt(detail.capitalized);return}
            apply(.resume)
            if wasStopped{phone.resumed();providers.prepareForRequest(self)}
            update(isListening ? "Listening":"Ready",idleLabel)
        case "point_result":
            guard !presence.held,let body=v["body"] as? String else{return}
            let ok=v["ok"] as? Bool==true
            let ms=((v["elapsed_us"] as? NSNumber)?.doubleValue ?? 0)/1000
            providers.clear()
            if agent.active{agentMode(.ready)}
            showingAgent=false
            phone.finish(ok ? "Marked":"Check result",body,ok ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(ok ? "Marked":"Check result",ok ? "On this Mac · "+String(format:"%.0f ms",ms):body)
            if !ok && !phone.presentingOnPhone{replies.present(self,title:"Check result",text:body,final:true)}
            hud.react(ok ? .done:.puzzled,force:true);finishMotion();idle()
        case "press_result":
            guard !presence.held,let report=v["body"] as? String else{return}
            let changed=v["ok"] as? Bool==true
            let label=changed ? "Button pressed":"Check result"
            providers.clear()
            if agent.active{agentMode(.ready)}
            showingAgent=false
            phone.finish(label,report,changed ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(label,changed ? "On this Mac":report)
            if !changed && !phone.presentingOnPhone{replies.present(self,title:label,text:report,final:true)}
            hud.react(changed ? .done:.puzzled,force:true)
            finishMotion();idle()
        case "form_result":
            guard !presence.held,let report=v["body"] as? String else{return}
            let done=v["ok"] as? Bool==true
            providers.clear()
            writing.detach()
            showingAgent=false
            let heading=done ? "Form checked":"Check result"
            phone.finish(heading,report,done ? .applied:.blocked,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
            update(heading,"On this Mac")
            if !phone.presentingOnPhone{replies.present(self,title:heading,text:report,final:true)}
            hud.react(done ? .done:.puzzled,force:true)
            idle()
        case "calculation":
            guard !presence.held,let answer=v["body"] as? String,let expression=v["expression"] as? String else{return}
            providers.clear()
            writing.detach()
            showingAgent=false
            if !phone.presentingOnPhone{replies.present(self,title:"",text:expression+" = "+answer,final:true)}
            phone.answer(expression+" = "+answer)
            update(phone.presentingOnPhone ? "Calculated":answer,"Local · Calculator")
            hud.react(.done,force:true)
            idle()
        case "timer":
            guard !presence.held else{return}
            providers.clear()
            writing.detach()
            showingAgent=false
            phone.answer(timed(v))
            hud.react(.done,force:true)
            idle()
        case "grid":
            update("Excel",detail)
            hud.react(.pouncing)
        case "grid_saved":
            update("Excel saved","\(v["verified"] as? Int ?? 0) cells checked")
            hud.react(.done);idle()
        case "stats":return
        case "doing":
            if let words=v["body"] as? String{step(words)}
        case "run_step":
            // Each step the engine takes is said out loud on screen.
            if v["step"] as? String=="attempt",let action=v["action"] as? String{step(Presence.step(for:action))}
            else if v["step"] as? String=="failed"{step("Trying another way")}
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
                if providers.choice.startup == .local {
                    if models.hasVerifiedLocalModel {
                        useLocalModel()
                        return
                    }
                    why="No local model installed. Download one in Models or say “Use ChatGPT”."
                }
                else if case .unavailable(let reason)=providers.state {why=reason}
                else {why="No agent is ready. Try connecting ChatGPT."}
            } else {why=detail}
            phone.finish("Request not sent",why,.blocked)
            update("Request not sent",why)
            hud.react(.puzzled)
            explain("Request not sent",why)
        case "listener_closed":readerCount=0;idle()
        case "queued":
            readerCount=(v["waiting"] as? Int) ?? 0
            let count=v["pending"] as? Int ?? 1
            update(count>1 ? "\(count) requests queued":"Handed to agent","Waiting for action")
        case "steered":guides.clear(keeping:Replies.tag);update("Direction updated","Next safe step")
        case "failed":
            // One call failing is the agent's to sort out, not an alarm for the owner.
            if v["tool"] as? Bool==true{if !presence.held{update("Trying another way",detail)};return}
            if !presence.held{
                phone.finish("Check result",detail,.blocked)
                update("Check result",detail)
                explain("Check result",detail)
                if !phone.presentingOnPhone,!diagnostics.enabled,workSession.phase.available,visible,
                   detail.localizedCaseInsensitiveContains("permission is not granted"){
                    if let service=PrivacyMenu.Service.allCases.first(where:{$0 == .control ? detail.contains("Accessibility"):$0 == .vision && detail.contains("Screen Recording")}),
                       access.states[service] == .off{
                        settings(.privacy);models.shell.privacy.select(service)
                    }
                }
            }
        case "complete":
            guard !presence.held else{return}
            let ms=((v["elapsed_us"] as? NSNumber)?.intValue ?? 0)/1000
            if v["route"] as? String=="local"{
                let label=detail.replacingOccurrences(of:"Microsoft ",with:"")
                let opened=v["operation"] as? String=="do" ? "":v["operation"] as? String=="run" ? " finished":(v["already_open"] as? Bool==true ? " already open":" opened")
                phone.finish(label+opened,label+opened+".",.applied,controlMicros:(v["elapsed_us"] as? NSNumber)?.intValue)
                update(label+opened,"On this Mac")
            }else{
                update(detail,ms==0 ? "Done":"Done in \(ms) ms")
            }
            hud.react(.done,force:true)
            // One finished tool call is not the end of the job: the pointer stays.
            if v["tool"] as? Bool != true{idle();finishMotion()}
        default:
            if presence.held{return}
            update(detail.isEmpty ? "Pilot":detail,phase.capitalized)
            showMotion(phase,v)
        }
    }
    // The line holds a few words. The reason gets a bubble of its own.
    private func explain(_ title:String,_ text:String){
        guard !text.isEmpty,visible,workSession.phase.available,!diagnostics.enabled,!phone.presentingOnPhone else{return}
        replies.present(self,title:title,text:text,final:true)
    }
    func showMotion(_ phase:String,_ v:[String:Any]){
        guard visible,workSession.phase.available,let canvas,let primary=NSScreen.screens.first else{return}
        if ["reading","click","typing","drag"].contains(phase){apply(.doing(Presence.step(for:phase)))}
        let xy=v["point"] as? [CGFloat]
        if xy == nil && canvas.hasActiveTarget{return}
        if phase=="thinking" && xy==nil{hud.react(.thinking);return}
        let pt:CGPoint
        if let xy,xy.count==2{guides.setTarget(.init(x:xy[0],y:xy[1]));pt=CGPoint(x:xy[0],y:primary.frame.maxY-xy[1])}
        // Looking or pressing a shortcut has no spot of its own: stay put.
        // Flying back to the orb and out again reads as wandering.
        else{pt=recentPoint ?? CGPoint(x:hub.frame.midX,y:hub.frame.minY-18)}
        guard let screen=NSScreen.screens.first(where:{$0.frame.contains(pt)}) else{return}
        if xy != nil && workScreen?.frame != screen.frame{workScreen=screen;render()}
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
        hud.react(face,toward:gaze,force:true)
        let panelRect=CGRect(x:box.minX-frame.minX,y:frame.maxY-box.maxY,width:box.width,height:box.height)
        let from:CGPoint
        if let src=v["from"] as? [CGFloat],src.count==2 {from=local(CGPoint(x:src[0],y:primary.frame.maxY-src[1]))}
        else{
            // From where it last was. On another monitor, enter by the edge facing it.
            let last=local(recentPoint ?? CGPoint(x:hub.frame.midX,y:hub.frame.minY-5))
            from=CGPoint(x:min(max(last.x,0),frame.width),y:min(max(last.y,0),frame.height))
        }
        recentPoint=pt;activeSince=CACurrentMediaTime()
        if xy != nil{interest=(pt,CACurrentMediaTime())}
        if glass.frame != frame {canvas.resetTrail()}
        glass.setFrame(frame,display:false)
        canvas.frame=CGRect(origin:.zero,size:frame.size)
        #if PILOT_SESSION_PROOF
        SessionProof.shared.show(glass)
        #else
        glass.orderFrontRegardless()
        #endif
        canvas.holding=true;armRelease()
        canvas.animate(g,from:from,to:target,box:(g == .click || g == .typing || g == .reading) ? panelRect:.zero)
    }
    func finishMotion(){
        guard let canvas,visible,glass.isVisible else{return}
        let began=activeSince
        let hold=canvas.motion.gesture == .typing ? 0.77:canvas.motion.gesture == .click ? 0.63:0.34
        DispatchQueue.main.asyncAfter(deadline:.now()+max(0,hold-(CACurrentMediaTime()-began))){[weak self] in
            guard let self,activeSince==began,!presence.held,glass.isVisible,canvas.motion.gesture != .complete else{return}
            let frame=glass.frame
            let destination=status.button?.window?.frame ?? hub.frame
            // Fly home only on this screen. Home on another monitor would send
            // the streak off some edge: fade where the work was instead.
            let home=CGPoint(x:destination.midX,y:destination.midY)
            let end=frame.contains(home) ? CGPoint(x:home.x-frame.minX,y:max(0,frame.maxY-home.y)):canvas.motion.end
            canvas.holding=false;releaseWork?.cancel()
            canvas.animate(.complete,from:canvas.motion.end,to:end,box:.zero)
            recentPoint=nil
        }
    }
}
