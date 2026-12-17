#if PILOT_REMOTE_PROOF
import AppKit
import Vision
import Foundation

// Retain only the class of an activation. Never log unrelated app names.
@MainActor private final class TestFocus {
    let before=NSWorkspace.shared.frontmostApplication?.processIdentifier
    let fixture=Int32(ProcessInfo.processInfo.environment["PILOT_ORDER_PID"] ?? "")
    var path=[String]()
    var watch:NSObjectProtocol?
    func begin(){
        let center=NSWorkspace.shared.notificationCenter
        watch=center.addObserver(forName:NSWorkspace.didActivateApplicationNotification,object:nil,queue:.main){[weak self] note in
            let pid=(note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.processIdentifier
            MainActor.assumeIsolated{self?.append(pid)}
        }
        append(before)
    }
    func append(_ pid:pid_t?){
        let kind=pid==nil ? "none":pid==getpid() ? "tester":pid==fixture ? "form":pid==before ? "initial":"other"
        if path.last != kind,path.count<32{path.append(kind)}
    }
    func end()->Bool{
        if let watch{NSWorkspace.shared.notificationCenter.removeObserver(watch)}
        let current=NSWorkspace.shared.frontmostApplication?.processIdentifier
        append(current)
        return before==current && !path.contains("form") && !path.contains("tester")
    }
}

@MainActor extension Diagnostics{
    func exercisePhone(_ app:Controller)async throws{
        let files=FileManager.default
        let root=PilotWire.directory
        let folder=root.appendingPathComponent("orders")
        let config=root.appendingPathComponent("invite")
        let started=ProcessInfo.processInfo.systemUptime
        let focus=TestFocus();focus.begin()
        let clipboard=NSPasteboard.general.changeCount
        let mode=ProcessInfo.processInfo.environment["PILOT_PHONE_CASE"] ?? "form"
        let agentForm=mode=="agentform"
        let connectedForm=agentForm || mode=="autoform"
        let localForm=mode=="localform" || mode=="autoform"
        let pairedForm=mode=="pairedform" || localForm || agentForm
        let background=mode=="tasks" || mode=="journey" || mode=="choices" || mode=="digits" || mode=="care" || mode=="trust" || mode=="restore" || mode=="space"
        let awake=await until{app.connected && app.workSession.phase.available}
        check("online_before",awake)
        if mode=="view"{try await exerciseView(app);return}
        var originalSize=0,objects=0
        if mode=="space"{
            let cache=root.appendingPathComponent("rebuildable")
            let filesBefore=try files.contentsOfDirectory(at:cache,includingPropertiesForKeys:[.fileSizeKey])
            for f in filesBefore where f.pathExtension=="pilotcache"{originalSize += (try f.resourceValues(forKeys:[.fileSizeKey])).fileSize ?? 0;objects+=1}
            check("build_cache_found",objects>0 && originalSize>1_000_000)
            info["objectsBefore"]=objects;info["bytesBefore"]=originalSize
            info["freeBefore"]=(try? files.attributesOfFileSystem(forPath:root.path)[.systemFreeSize] as? NSNumber) ?? 0
            guard livePhoneTest else{check("live_plan_enabled",false);return}
            check("automatic_ready",await until{app.agent == .ready && app.models.phoneCatalog != nil})
        }
        if mode=="care" {
            guard livePhoneTest else{check("test_configured",false);return}
            let previews=root.appendingPathComponent("previews")
            try files.createDirectory(at:previews,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700])
            let old=Date().addingTimeInterval(-2*86400)
            for name in ["Reading copy 9A76D09F.pdf","Reading copy 1BBFD1B1.pdf","original.pdf"] {
                let target=previews.appendingPathComponent(name)
                try Data(repeating:88,count:32768).write(to:target,options:.withoutOverwriting)
                if !name.contains("1BBF"){try files.setAttributes([.modificationDate:old],ofItemAtPath:target.path)}
            }
            try files.createSymbolicLink(at:previews.appendingPathComponent("Reading copy AABBCCDD.pdf"),withDestinationURL:previews.appendingPathComponent("original.pdf"))
            try files.linkItem(at:previews.appendingPathComponent("original.pdf"),to:previews.appendingPathComponent("Reading copy 01234567.pdf"))
            check("drive_labels",DriveHealth.State.match("Syncing paused") == .paused && DriveHealth.State.match("Syncing…") == .syncing && DriveHealth.State.match("All files are up to date") == .current && DriveHealth.State.match("syncing yesterday.txt")==nil)
            let ok=await until{app.agent == .ready && app.models.phoneCatalog?.items.isEmpty==false}
            info["readyMs"]=Int((ProcessInfo.processInfo.systemUptime-started)*1000)
            check("agent_available",ok)
        }
        if mode=="choices"{
            let data=try Data(contentsOf:root.appendingPathComponent("models.json"))
            guard let local=try JSONSerialization.jsonObject(with:data) as? [String:Any] else{
                check("fixture_catalog",false);return
            }
            app.models.load(local)
            check("fixture_catalog",app.models.phoneCatalog?.items.isEmpty==false)
            check("reject_unknown_model",app.models.phonePreference(Data("fixture-unknown".utf8))==nil)
            if let model=app.models.phoneCatalog?.items.first{
                let request=RemotePick(model:model.id,effort:"unknown",priority:.speed)
                let bytes=try JSONEncoder().encode(request)
                check("reject_unknown_effort",app.models.phonePreference(bytes)==nil)
                check("prior_id_protocol",app.models.phonePreference(Data(model.id.utf8)) != nil)
            }
        }
        if background{
            app.useFolder(root.appendingPathComponent("sample"))
            check("scope",await until{phases.contains("scope")})
        }
        let access:PhoneBridge.Access
        let points:[[Double]]
        if background{
            access = .tasks
            points=[]
        }else{
            guard awake,let pid=Int32(ProcessInfo.processInfo.environment["PILOT_ORDER_PID"] ?? ""),
                  let form=try JSONSerialization.jsonObject(with:Data(contentsOf:folder.appendingPathComponent("result.json"))) as? [String:Any],
                  let id=form["window"] as? UInt32,pid==form["pid"] as? Int32,
                  let fields=form["fields"] as? [[Double]],fields.count==5,
                  let row=(CGWindowListCopyWindowInfo(.optionIncludingWindow,id) as? [[String:Any]])?.first,
                  row[kCGWindowOwnerPID as String] as? Int32==pid,
                  row[kCGWindowName as String] as? String=="Parts desk",
                  let raw=row[kCGWindowBounds as String] as? NSDictionary,let rect=CGRect(dictionaryRepresentation:raw) else{
                check("fixture_window",false);return
            }
            check("fixture_window",true)
            if connectedForm || localForm{
                guard livePhoneTest==connectedForm,ProcessInfo.processInfo.environment["PILOT_LIMIT_WINDOW_PID"]==String(pid),
                      NSRunningApplication(processIdentifier:pid)?.executableURL?.lastPathComponent=="orders"
                else{check("scoped_test",false);return}
                if connectedForm{
                    guard await until({app.agent == .ready && app.models.phoneCatalog != nil}) else{check("automatic_ready",false);return}
                    check("automatic_ready",true)
                }else{check("disconnected",app.agent == .local)}
            }
            points=fields.map{field in
                [(field[0]+field[2]*0.5-rect.minX)/rect.width,(field[1]+field[3]*0.5-rect.minY)/rect.height]
            }
            let view=RemoteScreen.window(id,pid)
            access=mode=="watch" ? .watch(view):.control(view)
        }
        defer{
            app.phone.end()
            try? files.removeItem(at:config)
        }
        var encoded=""
        if mode=="restore"{
            check("saved_before_boot",app.phone.pairing.enabled)
            app.phone.resumeSaved(app)
            check("listening_again",await until{app.phone.host.phase == .reconnect})
        }else{
        app.phone.start(app,mode:pairedForm ? .tasks:access,detail:.responsive,remember:mode=="trust" || pairedForm)
        guard await until({app.phone.host.offer != nil || !app.phone.host.open}),
              let ticket=app.phone.host.offer,let image=PhoneBridge.code(ticket) else{
            info["pair"]=app.phone.banner;check("qr_offer",false);return
        }
        check("qr_offer",true)
        let scan=VNDetectBarcodesRequest()
        scan.symbologies=[.qr]
        try VNImageRequestHandler(cgImage:image,options:[:]).perform([scan])
        guard let decoded=scan.results?.first?.payloadStringValue,
              let actual=Invitation.decode(decoded),actual.key==ticket.key,actual.port==ticket.port,actual.address==ticket.address else{
            check("vision_read_qr",false);return
        }
        check("vision_read_qr",true)
        encoded=decoded
        }
        let wire=try JSONSerialization.data(withJSONObject:["invitation":encoded,"points":points,"mode":mode])
        try wire.write(to:config,options:[.atomic])
        try files.setAttributes([.posixPermissions:0o600],ofItemAtPath:config.path)
        let ready=ProcessInfo.processInfo.systemUptime
        info["offerMs"]=Int((ready-started)*1000)
        for _ in 0..<1500{
            if app.phone.host.linked || !app.phone.host.open || files.fileExists(atPath:root.appendingPathComponent("finish").path){break}
            try await Task.sleep(for:.milliseconds(50))
        }
        guard app.phone.host.linked else{info["pair"]=app.phone.banner;check("phone_joined",false);return}
        check("phone_joined",true)
        check("offer_consumed",app.phone.host.offer==nil)
        if pairedForm{
            guard await until({app.phone.host.persistence == .saved}),let target=access.target else{check("saved_first",false);return}
            check("saved_first",app.phone.pairing.enabled && app.phone.stream==nil)
            try await Task.sleep(for:.milliseconds(750))
            check("no_auto_capture",app.phone.stream==nil && app.phone.access == .tasks)
            let granted=app.phone.allowView(.control(target),detail:.responsive)
            check("only_this_window",granted && app.phone.chosenView.0.target==target && app.phone.pairing.marker?.sharing==nil)
        }
        if !background{
            guard await until({app.phone.stream != nil || !app.phone.host.linked}),let stream=app.phone.stream else{
                info["view"]=app.phone.banner;check("sharing",false);return
            }
            check("scoped_only",stream.screen==access.target)
            check("reject_unknown_frame",!stream.recent(UInt64.max))
        }
        try files.createDirectory(at:root.appendingPathComponent("joined"),withIntermediateDirectories:true)
        let then=ProcessInfo.processInfo.systemUptime
        var beforeClose:MacStream.Stats?
        for _ in 0..<(mode=="journey" ? 15200:1300){
            if (mode != "trust" && !app.phone.host.linked) || files.fileExists(atPath:root.appendingPathComponent("finish").path){break}
            if pairedForm,let stream=app.phone.stream,stream.isActive {
                if let measured=await stream.snapshot(){beforeClose=measured}
            }
            try await Task.sleep(for:.milliseconds(50))
        }
        info["activeSeconds"]=ProcessInfo.processInfo.systemUptime-then
        if !background,let stream=app.phone.stream,stream.isActive{
            if let measured=await stream.snapshot(){beforeClose=measured}
        }
        if let count=beforeClose{
            info["video"]=["width":count.width,"height":count.height,"frames":count.frames,"fresh":count.captured,"catchUps":count.requested,"backfills":count.recovered,
                           "skipped":count.skipped,"failed":count.failed,"hardware":count.hardware,
                           "submitAckMedianMs":count.median ?? -1,"bytes":count.mb] as [String:Any]
            check("confirmed",count.frames>1 && count.median != nil && count.failed==0)
        }else if !background{info["view"]=app.phone.banner;check("sharing",false)}
        if mode=="space"{
            let cache=root.appendingPathComponent("rebuildable")
            let left=try files.contentsOfDirectory(atPath:cache.path).count
            info["objectsAfter"]=left
            info["freeAfter"]=(try? files.attributesOfFileSystem(forPath:root.path)[.systemFreeSize] as? NSNumber) ?? 0
            let receipts=info["storageReceipts"] as? [String] ?? []
            check("storage_verified",left==0 && receipts.count==3 && receipts[0].contains("Cleared \(objects) retired build") && receipts[1].contains("free on this Mac") && receipts[2].contains("Nothing removed"))
            check("no_model_or_prompt",!phases.contains("model_used") && !phases.contains("codex_review") && !phases.contains("unavailable"))
        }
        if mode=="trust" || mode=="restore"{
            info["pairingState"]=app.phone.host.persistence.rawValue
            check("durable",app.phone.pairing.enabled && app.phone.host.persistence == .saved)
            check("local",!phases.contains("model_used"))
            check("named",phases.contains("saved_item"))
            if mode=="trust"{
                check("paused_and_resumed",phases.contains("interrupted") && phases.contains("ready") && !app.presence.held)
                check("no_replay",phases.filter{$0=="saved_item"}.count==1)
                check("tab_check",BrowserAddress.valid("https://example.invalid/Tickets") != nil && BrowserAddress.valid("https://example.invalid/q?code=example")==nil && !BrowserAddress.matches(URL(string:"https://example.invalid/A")!,URL(string:"https://other.invalid/A")!))
            }else{
                check("found_saved_board",app.shelf.text=="https://tickets.example.invalid/Dispatch")
                check("forgotten",app.phone.pairing.forget())
            }
        }
        if pairedForm{
            check("returned_to_tasks",app.phone.stream == nil && app.phone.host.linked && app.phone.access == .tasks)
            check("remembered_only_tasks",app.phone.pairing.marker?.sharing==nil)
            check("clean_pair",app.phone.pairing.forget())
        }
        app.phone.end()
        check("ended",!app.phone.host.open && app.phone.stream==nil)
        if mode=="care" {
            let previews=root.appendingPathComponent("previews")
            let after=try files.contentsOfDirectory(atPath:previews.path)
            check("only_expired_copy",Set(after)==Set(["Reading copy 1BBFD1B1.pdf","original.pdf","Reading copy AABBCCDD.pdf","Reading copy 01234567.pdf"]))
            let intact=try Data(contentsOf:previews.appendingPathComponent("original.pdf"))
            check("original_intact",intact==Data(repeating:88,count:32768))
            check("local_check",app.maintenance.last.contains("Cleared 1 old Pilot preview") && app.maintenance.last.contains("Google Drive is running"))
            check("no_assumed_sync",app.maintenance.last.contains("couldn’t confirm sync"))
            check("one_model_request",phases.filter{$0=="model_used"}.count==1)
            check("real_model_answer",app.cloudText.trimmingCharacters(in:.whitespacesAndNewlines.union(.punctuationCharacters))=="504")
            check("no_modal",!phases.contains("codex_review") && !phases.contains("review") && !phases.contains("pending_instruction") && !phases.contains("unavailable"))
            info["selected"]=app.usingModel
            info["maintenance"]=app.maintenance.last
            info["catalog"]=app.models.phoneCatalog?.items.count ?? 0
        }
        if mode=="tasks" || mode=="digits"{
            let body=app.shelf.text
            check("task_response",app.shelf.canSave && body.contains("$134.42") && body.contains("P441") && !body.contains("P447"))
            check("local_only",!phases.contains("codex_review"))
        }
        if mode=="choices"{
            let chosen=app.models.phoneCatalog?.selection
            check("model_change",chosen?.effort=="high" && chosen?.priority == .speed)
            check("model_confirmed",app.providers.choice.model==chosen?.model && app.providers.choice.effort=="high")
            check("no_provider_call",!phases.contains("model_used"))
        }
        if mode=="journey"{
            let events=Dictionary(grouping:phases,by:{$0}).mapValues{$0.count}
            info["phases"]=events
            check("sustained",app.connected && ProcessInfo.processInfo.systemUptime-then>=600)
            check("local_only",!phases.contains("codex_review"))
            check("served_reports",events["report",default:0]>10)
            check("did_calculations",events["calculation",default:0]>10)
            check("used_documents",events["document",default:0]>15)
        }
        if mode=="form" || pairedForm{
            let draft=try? String(contentsOf:folder.appendingPathComponent("Reply.txt"),encoding:.utf8)
            if localForm{
                check("no_agent_request",!phases.contains("model_used") && !phases.contains("codex_review"))
                check("one_local_job",phases.filter{$0=="form_result"}.count==1)
            }
            if agentForm{
                check("one_model_request",phases.filter{$0=="model_used"}.count==1)
                check("no_review",!phases.contains("codex_review"))
                let text=draft?.lowercased() ?? ""
                check("draft_saved",text.hasPrefix("p416\nparts\n") && text.contains("466.95") &&
                   text.contains("printer") && text.contains("stock") && text.range(of:#"\bpick(?:\s+\w+){0,2}\s*up\b"#,options:.regularExpression) != nil)
                check("only_matching_row",!["1,380","1380.90","37.50","28.64","858.00"].contains{ text.contains($0) })
            }else{
            check("reply_verified",draft=="P416\nParts\nThree desktop label printers total $466.95. Please confirm stock before pickup.\n")
            }
        }
        check("focus_stayed",focus.end())
        info["focusChanges"]=focus.path
        check("clipboard_stayed",NSPasteboard.general.changeCount==clipboard)
    }
    /// The Remote view follows what Pilot marks. A stand-in phone joins
    /// (phone/Tests/ViewProbe.swift), a mark is put up exactly as the engine
    /// reports it, and the phone keeps what it sees. The page behind it is our
    /// own and covers the screen, so nothing of the owner's is in the picture.
    private func exerciseView(_ app:Controller)async throws{
        let config=PilotWire.directory.appendingPathComponent("invite")
        guard let screen=NSScreen.screens.first else{check("screen",false);return}
        let size=screen.frame.size
        let page=NSWindow(contentRect:screen.frame,styleMask:.borderless,backing:.buffered,defer:false)
        page.level = .init(rawValue:NSWindow.Level.statusBar.rawValue+1)
        page.backgroundColor = .init(white:0.93,alpha:1)
        func words(_ text:String,_ x:Double,_ y:Double)->NSRect{
            let label=NSTextField(labelWithString:text)
            label.font = .boldSystemFont(ofSize:44);label.textColor = .black;label.sizeToFit()
            label.frame.origin=NSPoint(x:size.width*x,y:size.height*y)
            page.contentView?.addSubview(label)
            return label.frame
        }
        let board=words("BOARD",0.68,0.24)
        _=words("TOP LEFT",0.03,0.90);_=words("TOP RIGHT",0.82,0.90);_=words("BOTTOM LEFT",0.03,0.05)
        page.orderFrontRegardless()
        defer{app.guides.behind=true;app.phone.end();page.orderOut(nil);try? FileManager.default.removeItem(at:config)}
        let display=CGMainDisplayID()
        app.phone.start(app,mode:.control(.display(display)),detail:.responsive,remember:false)
        guard await until({app.phone.host.offer != nil || !app.phone.host.open}),
              let ticket=app.phone.host.offer,let image=PhoneBridge.code(ticket) else{
            info["pair"]=app.phone.banner;check("qr_offer",false);return
        }
        let scan=VNDetectBarcodesRequest();scan.symbologies=[.qr]
        try VNImageRequestHandler(cgImage:image,options:[:]).perform([scan])
        guard let encoded=scan.results?.first?.payloadStringValue else{check("vision_read_qr",false);return}
        try JSONSerialization.data(withJSONObject:["invitation":encoded]).write(to:config,options:[.atomic])
        try FileManager.default.setAttributes([.posixPermissions:0o600],ofItemAtPath:config.path)
        guard await until({app.phone.stream != nil}) else{info["pair"]=app.phone.banner;check("phone_sees",false);return}
        check("phone_sees",true)
        // With PILOT_VIEW_ASK the stand-in phone asks for the mark itself and a
        // real model has to make it. Without, the mark is put up here.
        if ProcessInfo.processInfo.environment["PILOT_VIEW_ASK"]=="1"{
            for _ in 0..<150 where app.phone.stream != nil{try await Task.sleep(for:.milliseconds(500))}
            return
        }
        try await Task.sleep(for:.seconds(4))
        // Screen points from the top left, as the engine reports them.
        let bounds=CGDisplayBounds(display)
        let mark=CGRect(x:bounds.minX+board.minX-24,y:bounds.minY+size.height-board.maxY-14,width:board.width+48,height:board.height+28)
        app.guides.behind=false
        app.receiveEvent(["phase":"guides","nonce":0,"items":[["shape":"rect","x":mark.minX,"y":mark.minY,"w":mark.width,"h":mark.height,"color":"#ff2d55","ttl_ms":30000]]])
        app.receiveEvent(["phase":"mark","rect":[mark.minX,mark.minY,mark.width,mark.height],"drawing":false])
        info["marked"]=[mark.minX,mark.minY,mark.width,mark.height]
        try await Task.sleep(for:.seconds(11))
        check("still_streaming",app.phone.stream != nil)
        // Zoom on an ordinary window, let it move, then zoom off. The page joins
        // the ordinary windows so that the window above it is the one found.
        page.level = .normal;page.orderFrontRegardless()
        try Data().write(to:PilotWire.directory.appendingPathComponent("zoom"))
        func followed()->CGRect?{
            let all=CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]] ?? []
            let found=all.first{($0[kCGWindowOwnerName as String] as? String)=="followwin" && $0[kCGWindowLayer as String] as? Int==0}
            return (found?[kCGWindowBounds as String] as? NSDictionary).flatMap{CGRect(dictionaryRepresentation:$0)}
        }
        guard await until({followed() != nil}),let first=followed() else{check("zoom_window",false);return}
        app.receiveEvent(["phase":"zoom","rect":[Double(first.minX),Double(first.minY),Double(first.width),Double(first.height)]])
        try await Task.sleep(for:.seconds(9))
        check("zoom_window_moved",followed().map{$0.origin != first.origin} ?? false)
        app.receiveEvent(["phase":"zoom"])
        try await Task.sleep(for:.seconds(3))
    }
}
#endif
