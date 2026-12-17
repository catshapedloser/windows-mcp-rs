import AppKit
import Foundation

/// Opt in with --self-test in an isolated launch directory. No microphone,
/// activation, live window manipulation, clipboard writes or real documents.
@MainActor final class Diagnostics {
    let enabled = CommandLine.arguments.contains("--self-test")
    var automaticTest:Bool {enabled && CommandLine.arguments.contains("--automatic-test")}
    #if PILOT_ACCOUNT_PROOF
    let plan=PlanProbe()
    #endif
    var planTest:Bool{
        #if PILOT_ACCOUNT_PROOF
        return enabled && CommandLine.arguments.contains("--plan-test")
        #else
        return false
        #endif
    }
    var livePhoneTest:Bool {
        #if PILOT_REMOTE_PROOF
        return enabled && CommandLine.arguments.contains("--phone-test") &&
            ["care","space","agentform","autoform"].contains(ProcessInfo.processInfo.environment["PILOT_PHONE_CASE"] ?? "") &&
            ProcessInfo.processInfo.environment["PILOT_INCLUDED_TEST"]=="synthetic-questions"
        #else
        return false
        #endif
    }
    var providerTest:Bool {enabled && (automaticTest || CommandLine.arguments.contains("--provider-test"))}
    var guideTest:Bool {enabled && CommandLine.arguments.contains("--guide-test")}
    var info=[String:Any]()
    private var found=[String]()
    var phases=[String]()
    /// What each finished or failed command reported.
    private var details=[String]()
    private var began=DispatchTime.now().uptimeNanoseconds
    private var failed=false

    func record(_ v:[String:Any]){
        guard let event=v["phase"] as? String else{return}
        phases.append(event)
        if event=="complete"||event=="failed",let detail=v["detail"] as? String{details.append(detail)}
        #if PILOT_ACCOUNT_PROOF
        if planTest{plan.event(v)}
        #endif
        #if PILOT_REMOTE_PROOF
        if event=="form_result",let elapsed=v["elapsed_us"] as? Int{
            info["formMicros"]=elapsed
            info["resolveMicros"]=v["resolve_us"]
            info["stepMicros"]=v["steps_us"]
        }
        if livePhoneTest,let receipt=v["storage"] as? String{
            var collected=info["storageReceipts"] as? [String] ?? []
            collected.append(receipt);info["storageReceipts"]=collected
        }
        #endif
        switch event{
        case "hello":
            for k in ["version","accessibility","screen"] {info[k]=v[k]}
        case "stats":
            for k in ["monitor","metal","screen_active","frames","capture_fps","sequence"] {info[k]=v[k]}
        case "results":
            if let name=(v["items"] as? [String])?.first{found.append(name)}
        default:break
        }
    }
    func check(_ name:String,_ ok:Bool){
        info[name]=ok
        if !ok {failed=true}
    }
    func until(_ probe:()->Bool)async->Bool{
        for _ in 0..<500 {
            if probe(){return true}
            try? await Task.sleep(for:.milliseconds(20))
        }
        return false
    }
    // A settings layout test needs the app's own content view only. Do not
    // request screen sharing for a render inside this process.
    @discardableResult private func capture(_ window:NSWindow,_ name:String)throws->NSBitmapImageRep{
        guard let view=window.contentView else{throw CocoaError(.fileWriteUnknown)}
        let rect=view.bounds
        guard let rep=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:Int(rect.width)*2,pixelsHigh:Int(rect.height)*2,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0) else{throw CocoaError(.fileWriteUnknown)}
        rep.size=rect.size
        view.layoutSubtreeIfNeeded()
        view.cacheDisplay(in:rect,to:rep)
        let url=PilotWire.directory.appendingPathComponent(name+".png")
        guard let bytes=rep.representation(using:.png,properties:[:]) else{throw CocoaError(.fileWriteUnknown)}
        try bytes.write(to:url)
        return rep
    }
    private func renderSettings(_ window:NSWindow,_ name:String)throws{
        let rep=try capture(window,name)
        check("rendered_"+name,hasAccent(rep))
    }
    func captureGuide(_ window:NSWindow,_ title:String)async throws{
        // The actual committed layer is owned by this app. An in-process
        // check cannot verify how a different window composites on screen.
        guard let surface=window.contentView as? GuideSurface,let shot=surface.committedFrame
        else{check("captured_"+title,false);return}
        let rep=NSBitmapImageRep(cgImage:shot)
        try rep.representation(using:.png,properties:[:])!.write(to:PilotWire.directory.appendingPathComponent(title+".png"))
        check("captured_"+title,hasAccent(rep))
    }
    private func hasAccent(_ rep:NSBitmapImageRep)->Bool{
        var accent=0
        for y in stride(from:0,to:rep.pixelsHigh,by:3){for x in stride(from:0,to:rep.pixelsWide,by:3){
            if let c=rep.colorAt(x:x,y:y)?.usingColorSpace(.sRGB),c.alphaComponent>0.8,c.blueComponent>0.8,c.greenComponent>0.6,c.redComponent<0.7{accent+=1}
        }}
        return accent>8
    }
    private func testGuides(_ app:Controller)async throws{
        guard let screen=NSScreen.screens.first else{throw CocoaError(.fileReadUnknown)}
        let f=screen.visibleFrame
        var point=CGPoint(x:f.midX+52,y:f.midY+40)
        let anchor=Glass(clickThrough:true)
        anchor.contentView=NSView(frame:NSRect(x:0,y:0,width:200,height:55))
        anchor.setFrame(CGRect(origin:point,size:.init(width:200,height:55)),display:false)
        anchor.level = .normal
        anchor.orderBack(nil)
        defer{app.guides.clear();anchor.close()}
        let window=anchor.windowNumber
        let box:CGRect=GuideDeck.flip(anchor.frame,screen.frame.maxY)
        func rpc(_ name:String,_ args:[String:Any])async throws->Bool{
            let data=try JSONSerialization.data(withJSONObject:["jsonrpc":"2.0","id":3,"method":"tools/call","params":["name":name,"arguments":args]])
            let engine=Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/PilotCore")
            return try await Task.detached{
                let p=Process(),i=Pipe(),o=Pipe()
                p.executableURL=engine;p.arguments=["--stdio"]
                p.standardInput=i;p.standardOutput=o;p.standardError=FileHandle.nullDevice
                try p.run()
                try i.fileHandleForWriting.write(contentsOf:data+Data([10]));try i.fileHandleForWriting.close()
                let bytes=o.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                guard p.terminationStatus==0,let event=try JSONSerialization.jsonObject(with:bytes) as? [String:Any],
                      let result=event["result"] as? [String:Any],let err=result["isError"] as? Bool else{throw CocoaError(.fileReadCorruptFile)}
                if err,let a=result["content"] as? [[String:Any]],let t=a.first?["text"] as? String{fputs("guide test \(t.prefix(170))\n",stderr)}
                return !err
            }.value
        }
        let args:[String:Any]=["app_id":"CircuitPaw Pilot","title":"Parts desk","message":"I found the label printer request."]
        check("bubble_ack",try await rpc("Notification",args))
        try await Task.sleep(for:.milliseconds(240))
        if let overlay=app.guides.surfaces.first?.window{try await captureGuide(overlay,"Bubble")}
        let mark:[String:Any]=["action":"annotate","shape":"rect","x":box.minX+11,"y":box.minY+10,"w":178,"h":35,
            "title":"Check the request","message":"Unit 14 needs a label printer by Thursday.","tag":"request","window_handle":window,"ttl_ms":6000]
        check("guide_ack",try await rpc("Notification",mark))
        guard let old=app.guides.marks.last else{info["events"]=phases;throw CocoaError(.fileReadUnknown)}
        check("no_occlusion",!old.box.intersects(old.target) && !old.box.isEmpty)
        point.x+=68;point.y-=55
        anchor.setFrameOrigin(point)
        check("live_tracking",await until({app.guides.marks.contains{$0.tag=="request" && abs($0.target.minX-old.target.minX-68)<1 && abs($0.target.minY-old.target.minY-55)<1}}))
        check("guide_click_through",app.guides.safe)
        try await Task.sleep(for:.milliseconds(230))
        if let overlay=app.guides.surfaces.first(where:{$0.items.contains(where:{$0.tag=="request"})})?.window{ try await captureGuide(overlay,"Tracked")}
        let swap=mark.merging(["message":"The spare still needs confirmation.","ttl_ms":500]){_,v in v}
        check("replace_ack",try await rpc("Notification",swap))
        check("one_per_tag",app.guides.marks.filter{$0.tag=="request"}.count==1)
        check("expired",await until({!app.guides.marks.contains{$0.tag=="request"}}))
        check("clear_ack",try await rpc("Notification",["action":"clear_card"]))
        check("batch_ack",try await rpc("Batch",["action":"annotate","shapes":[["kind":"rect","x":300,"y":130,"w":120,"h":60,"label":"Check stock"],["kind":"arrow","x":460,"y":240,"x2":420,"y2":180]]]))
        check("batch_marks",app.guides.marks.count==2)
        check("batch_clear",try await rpc("Batch",["action":"annotate_clear"]))
        check("no_panels",app.guides.surfaces.isEmpty)
        check("missing_target_fails",try await !rpc("Notification",["action":"annotate","shape":"rect","x":-89000,"y":-89000]))
    }
    private func exercise(_ app:Controller)async throws{
        let base=PilotWire.directory
        let test=base.appendingPathComponent("sample",isDirectory:true)
        try FileManager.default.createDirectory(at:test,withIntermediateDirectories:true)
        let same=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let clip=NSPasteboard.general.changeCount
        try "Unit 14 needs a replacement label printer by Thursday. Can Jamie pick it up after 2 pm? Stock has not been confirmed.".write(to:test.appendingPathComponent("Label printer for Unit 14.txt"),atomically:true,encoding:.utf8)
        try "Unit 3 needs a scanner cable. Check stock first.".write(to:test.appendingPathComponent("Scanner request.md"),atomically:true,encoding:.utf8)
        try "ID,Status,Item,Amount\nP440,Open,Scanner,34.22\nP441,Open,Printer,100.20\nP447,Closed,Printer,1499.00\n".write(to:test.appendingPathComponent("parts.csv"),atomically:true,encoding:.utf8)
        guard await until({phases.contains("hello")}) else{throw CocoaError(.executableNotLoadable)}
        check("bundled_core",app.child?.isRunning==true)
        check("nonactivating",!app.hub.canBecomeKey && !app.shelf.canBecomeKey && app.glass.ignoresMouseEvents)
        check("metal_available",app.canvas != nil)
        app.wire.send(["kind":"stats"])
        #if PILOT_REMOTE_PROOF
        #if PILOT_APP_PAIR_CHECK
        if CommandLine.arguments.contains("--paired-restarts"),ProcessInfo.processInfo.environment["PILOT_LOOPBACK"]=="1"{
            let temp=PilotWire.directory.appendingPathComponent("trust-checks")
            try FileManager.default.createDirectory(at:temp,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700])
            defer{try? FileManager.default.removeItem(at:temp)}
            do{try await TrustedPairChecks.run(temp)}
            catch{check("pair_runs",false)}
            for (name,value) in TrustedPairChecks.verified{check("pair_"+name,value)}
            check("pair_complete",TrustedPairChecks.verified["forgotten"]==true)
            return
        }
        #endif
        if CommandLine.arguments.contains("--phone-test"){try await exercisePhone(app);return}
        #endif
        #if PILOT_ACCOUNT_PROOF
        if planTest {try await exercisePlan(app);return}
        #endif
        #if PILOT_DOCUMENT_TEST
        if CommandLine.arguments.contains("--document-test"){
            try await exerciseDocument(app);return
        }
        #endif
        // The last answer comes back with no model call, as a mark or in the open chat.
        if CommandLine.arguments.contains("--replay-test"){
            if !app.visible{app.toggle()}
            app.instruct("Use local mode")
            check("local",await until({app.agent == .local}))
            app.instruct("nine times eight")
            check("answered",await until({app.replies.preview.hasSuffix("72")}))
            let first=app.replies.preview
            info["first"]=first;info["marks"]=app.guides.marks.map{$0.text}
            app.instruct("Clear annotations")
            check("cleared",await until({app.guides.marks.isEmpty}))
            app.instruct("what did you say")
            check("replay_drawn",await until({app.guides.marks.contains{$0.text.hasSuffix("72")}}))
            app.keyboard()
            app.entry.editor.stringValue="say that again"
            app.entry.send()
            check("replay_in_chat",app.entry.turns.last?.kind == .answered && app.entry.turns.last?.text.hasSuffix("72")==true)
            app.entry.orderOut(nil)
            check("no_turn",!phases.contains("model_used"))
            info["events"]=phases;info["preview"]=app.replies.preview
            return
        }
        // A timer is set, asked about and rings with no model call, controls hidden.
        if CommandLine.arguments.contains("--timer-test"){
            app.instruct("Use local mode")
            check("local",await until({app.agent == .local}))
            app.instruct("set a timer for two seconds")
            check("set",await until({app.timers.waiting.count==1}))
            app.instruct("how long is left on the timer")
            check("left",await until({app.replies.preview.hasSuffix("left")}))
            app.instruct("Clear annotations")
            check("rang",await until({app.guides.marks.contains{$0.text.hasPrefix("Time’s up")}}))
            check("forgotten",app.timers.waiting.isEmpty)
            app.instruct("remind me in an hour to stretch")
            check("saved",await until({PilotTimers(file:PilotWire.directory.appendingPathComponent("timers.json")).waiting.map(\.what)==["stretch"]}))
            app.instruct("cancel the reminder")
            check("cancelled",await until({app.timers.waiting.isEmpty}))
            check("no_turn",!phases.contains("model_used"))
            info["marks"]=app.guides.marks.map{$0.text}
            return
        }
        if CommandLine.arguments.contains("--media-test"){
            app.instruct("Use local mode")
            check("local",await until({app.agent == .local}))
            app.instruct("next song")
            check("next",await until({self.details.last=="Next song"}))
            app.instruct("previous song")
            check("previous",await until({self.details.last=="Previous song"}))
            app.instruct("pause the music")
            check("answered",await until({["Paused","Nothing is playing"].contains(self.details.last ?? "")}))
            info["pause"]=details.last ?? ""
            check("no_turn",!phases.contains("model_used"))
            return
        }
        if CommandLine.arguments.contains("--enrollment-test"){
            try await exerciseSetup(app);return
        }
        if CommandLine.arguments.contains("--connections-test"){
            try await exerciseConnections(app);return
        }
        if automaticTest {
            app.access.check()
            check("refresh_access",await until({phases.contains("access_status")}))
            let arrears=QueueFinding.read("12 of the 20 overdue invoices are awaiting payment.")
            check("numeric_review",arrears?.total==20 && arrears?.affected==12 && arrears?.concise.contains("payment")==true)
            check("numeric_ambiguity",QueueFinding.read("21 of 20 cases are pending review.")==nil && QueueFinding.read("3 of 8 cases are pending review. 4 of 6 tickets are pending approval.")==nil)
            check("numeric_negation",QueueFinding.read("3 of 8 orders are not waiting for approval.")==nil)
            check("readback",DocumentTask.groundedNumbers("12 of 20","12 items of 20.") && !DocumentTask.groundedNumbers("11 outstanding","111 items"))
            check("access_menu",app.access.states.count==3 && app.access.options.count==3 && PrivacyMenu.Service.allCases.allSatisfy{ $0.location != nil })
            var flow=PrivacyMenu.Guide.opening
            for _ in 0..<60{flow.observe(ready:false,settings:false)}
            check("cold_settings",flow == .opening)
            flow.observe(ready:false,settings:true)
            check("settings_visible",flow == .beside)
            var dismissed=flow
            dismissed.observe(ready:false,settings:false)
            flow.observe(ready:true,settings:false)
            check("closed_settings",dismissed == .closed && flow == .confirmed)
            let coreMissing=PrivacyMenu.Access(app:true,core:false)
            let host=PrivacyMenu.Access(app:false,core:true)
            check("actual_permission_owner",!coreMissing.ready && coreMissing.needsHelper && !host.ready && !host.needsHelper && PrivacyMenu.Access(app:true,core:true).ready)
            check("account_ready",await until({app.agent == .ready}))
            check("automatic",Providers().choice.startup == .automatic)
            check("no_prompt",!app.providers.hasOffer && !phases.contains("codex_review"))
            check("catalog",!app.models.choices.isEmpty)
            check("catalog_prevents_duplicate",app.registrationItems["codex"]?.isEnabled==false)
            app.models.chooseProvider(.codex)
            app.models.ignoresMouseEvents=true
            app.models.sharingType = .readOnly
            app.models.level = .normal
            app.models.orderBack(nil)
            try await Task.sleep(for:.milliseconds(200))
            try renderSettings(app.models,"MyModels")
            app.models.bookButton.performClick(nil)
            check("agents_visible",!app.models.book.isHidden)
            _=await until({app.models.directory.entry("desktop").registration != .checking})
            try await Task.sleep(for:.milliseconds(130))
            try renderSettings(app.models,"Agents")
            app.models.bookButton.performClick(nil)
            check("models_restored",app.models.book.isHidden)
            let shell=app.models.shell
            let window=app.models.windowNumber
            for page in [SettingsPage.general,.devices,.privacy,.timing]{
                shell.button(for:page).performClick(nil)
                check("same_panel_"+page.rawValue,shell.page==page && app.models.windowNumber==window)
                try await Task.sleep(for:.milliseconds(160))
                try renderSettings(app.models,page.rawValue)
            }
            let badge=shell.privacy.badge
            check("app_drag",(badge.item().item as? URL)==Bundle.main.bundleURL)
            badge.helper=true
            let helper=badge.item().item as? URL
            let target=Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/PilotCore")
            check("helper_drag",helper?.resolvingSymlinksInPath().path==target.resolvingSymlinksInPath().path && FileManager.default.isExecutableFile(atPath:target.path))
            badge.helper=false
            shell.button(for:.models).performClick(nil)
            app.models.orderOut(nil)
            check("speed",Providers().choice.priority=="speed")
            let start=CACurrentMediaTime()
            app.entry.editor.stringValue="What's seventeen times twenty three?"
            app.entry.send()
            check("math",await until({app.replies.preview=="391"}))
            check("no_window",!app.shelf.isVisible && app.guides.safe)
            check("math_drawn",app.guides.marks.contains{$0.text=="391"} && !app.guides.surfaces.isEmpty)
            info["math_visible_upper_ms"]=(CACurrentMediaTime()-start)*1000
            app.instruct("Keep that up")
            check("voice_pin",await until({app.guides.marks.last?.until.isInfinite==true}))
            app.instruct("nine times eight")
            check("two_bubbles",await until({app.guides.marks.count==2 && app.guides.marks.last?.text=="72"}))
            check("separated",app.guides.marks.count==2 && !app.guides.marks[0].box.intersects(app.guides.marks[1].box))
            app.instruct("Clear that")
            check("kept_original",await until({app.guides.marks.count==1 && app.guides.marks.last?.text=="391"}))
            app.instruct("Clear annotations")
            check("clear_all",await until({app.guides.marks.isEmpty && app.guides.surfaces.isEmpty}))
            check("local_without_prompt",phases.contains("calculation") && !phases.contains("codex_review"))
            check("no_turn",!phases.contains("model_used"))
            return
        }
        if providerTest {
            check("detected",await until({app.providers.state == .available}))
            check("catalog",!app.models.choices.isEmpty && !app.agent.connected)
            guard app.providers.state == .available else{return}
            app.instruct("What is the capital of France?")
            check("held_before_opt_in",await until({phases.contains("pending_instruction") && !app.agent.connected}))
            app.dismissDesk()
            let t=CACurrentMediaTime()
            app.instruct("Use ChatGPT")
            check("warm_voice_switch",await until({app.agent == .ready}))
            info["switch_ms"]=(CACurrentMediaTime()-t)*1000
            check("route_saved",Providers().choice.startup == .automatic)
            app.instruct("Use local mode")
            check("back_to_local",await until({app.agent == .local && Providers().choice.startup == .local}))
            check("no_turn",!phases.contains("model_used") && !phases.contains("codex_text"))
            return
        }
        if CommandLine.arguments.contains("--model-test"){
            let data=try Data(contentsOf:base.appendingPathComponent("models.json"))
            let values=try JSONSerialization.jsonObject(with:data) as! [String:Any]
            let picker=app.models
            picker.ignoresMouseEvents=true
            picker.sharingType = .readOnly
            picker.level = .normal
            picker.orderBack(nil)
            defer{picker.orderOut(nil)}
            func photo(_ name:String)async throws{
                picker.contentView?.layoutSubtreeIfNeeded()
                picker.displayIfNeeded()
                try await Task.sleep(for:.milliseconds(170))
                try capture(picker,name)
            }
            picker.checkOtherAgents()
            _=await until({picker.directory.claude.account != nil && picker.directory.codex.registration != .checking})
            picker.load(values)
            picker.chooseProvider(.codex)
            try await photo("Automatic")
            let n=(values["models"] as? [[String:Any]])?.count ?? 0
            check("catalog",n>0 && picker.model.numberOfItems==n+1)
            app.instruct("Use Astra on high.")
            check("spoken_choice",await until({picker.effort.titleOfSelectedItem=="High" && picker.model.titleOfSelectedItem?.contains("Astra")==true}))
            try await photo("Selected")
            if let options=values["models"] as? [[String:Any]],options.contains(where:{$0["id"] as? String=="gpt-6.2-astra"}) {
                app.instruct("Use GPT six point two Astra on extra high")
                check("version_pinned",await until({picker.model.titleOfSelectedItem?.contains("6.2-Astra")==true && picker.effort.titleOfSelectedItem=="Extra high"}))
                app.instruct("Use Sol on high")
                check("family_pin",await until({picker.model.titleOfSelectedItem?.contains("Sol")==true && picker.effort.titleOfSelectedItem=="High"}))
            }
            app.instruct("Choose automatically")
            check("spoken_auto",await until({picker.model.titleOfSelectedItem=="Automatic" && picker.priority.isEnabled}))
            picker.chooseProvider(.local);try await photo("Local")
            app.instruct("Use Claude Opus on high")
            check("claude_staged",await until({picker.model.titleOfSelectedItem=="Opus" && picker.effort.titleOfSelectedItem=="High"}))
            try await photo("Claude")
            picker.chooseProvider(.gemini);try await photo("Gemini")
            check("no_turn",!app.agent.connected)
            if ActivityPanel.example != nil{
                app.activity.open(test:true,reveal:false)
                app.activity.ignoresMouseEvents=true;app.activity.orderBack(nil)
                try await Task.sleep(for:.milliseconds(220))
                try capture(app.activity,"Activity")
                app.activity.togglePlay()
                app.activity.close()
                check("activity_closed",!app.activity.isVisible)
            }
            return
        }
        if guideTest{try await testGuides(app)}
        app.useFolder(test)
        check("scope",await until({phases.contains("scope")}))
        let id=DispatchTime.now().uptimeNanoseconds
        app.wire.send(["kind":"partial","id":id,"text":"Find the scanner"])
        check("first_result",await until({found.last=="Scanner request.md"}))
        app.wire.send(["kind":"partial","id":id,"text":"Find the scanner, actually, find the printer"])
        check("redirect",await until({found.last=="Label printer for Unit 14.txt"}))
        app.wire.send(["kind":"final","id":id,"text":"Find the scanner, actually, find the printer instead"])
        try await Task.sleep(for:.milliseconds(90))
        try capture(app.shelf,"Search")
        app.shelf.right.performClick(nil)
        check("reply_target",await until({phases.contains("document")}))
        if LocalWriter.available {
            check("reply_ready",await until({!app.writing.showingWork && !app.shelf.text.isEmpty && !app.shelf.left.isHidden}))
            try await Task.sleep(for:.milliseconds(75))
            try capture(app.shelf,"Reply")
            info["reply_words"]=app.shelf.text.split(separator:" ").count
            check("reply_contains_target",app.shelf.text.lowercased().contains("printer") && !app.shelf.text.lowercased().contains("scanner"))
            app.shelf.right.performClick(nil)
            app.instruct("Take a note, Check stock at two.")
            check("superseded",await until({!app.writing.showingWork && app.shelf.text=="Check stock at two."}))
            check("detached_finished",await until({!app.writing.busy && app.writing.recent.count>=2}))
            check("no_late_reply",app.shelf.text=="Check stock at two.")
        }else{
            info["writer_available"]=false
            app.instruct("Take a note, Check stock at two.")
            _=await until({app.shelf.text=="Check stock at two."})
        }
        app.shelf.left.performClick(nil)
        try await Task.sleep(for:.milliseconds(80))
        let files=try FileManager.default.contentsOfDirectory(at:base.appendingPathComponent("exports"),includingPropertiesForKeys:nil)
        check("saved_exact",files.count==1 && (try? String(contentsOf:files[0],encoding:.utf8))=="Check stock at two.\n")
        app.instruct("Total the open parts requests and draft a reply for the largest one")
        check("report",await until({app.shelf.canSave && app.shelf.text.contains("$134.42") && app.shelf.text.contains("P441") && app.shelf.text.contains("$100.20") && !app.shelf.text.contains("P447")}))
        let report=app.shelf.text
        try capture(app.shelf,"Report")
        app.shelf.orderBack(nil)
        app.instruct("Save a copy")
        check("voice_saved",await until({phases.contains("save_draft") && !app.shelf.canSave}))
        app.instruct("Save a copy")
        _=await until({phases.filter{$0=="save_draft"}.count>=2})
        app.shelf.orderOut(nil)
        let exports=try FileManager.default.contentsOfDirectory(at:base.appendingPathComponent("exports"),includingPropertiesForKeys:nil)
        check("one_copy",exports.count==2 && exports.filter{(try? String(contentsOf:$0,encoding:.utf8))==report+"\n"}.count==1)
        app.instruct("Send the reply")
        check("held",await until({phases.contains("review")}))
        app.stop()
        check("stopped",await until({phases.contains("interrupted")}))
        app.pause()
        check("resumed",await until({!app.presence.held}))
        check("preserved_clipboard",clip==NSPasteboard.general.changeCount)
        info["frontmost_unchanged"]=same==NSWorkspace.shared.frontmostApplication?.processIdentifier
        info["events"]=phases
        info["total_ms"]=(DispatchTime.now().uptimeNanoseconds-began)/1_000_000
    }
    func start(_ app:Controller) {
        Task { @MainActor in
            do {try await exercise(app)}
            catch{info["failure"]=error.localizedDescription;failed=true}
            info["passed"] = !failed
            if let data=try? JSONSerialization.data(withJSONObject:info,options:[.sortedKeys]){
                FileHandle.standardOutput.write(data)
                FileHandle.standardOutput.write(Data([10]))
            }
            app.leave()
        }
    }
}
