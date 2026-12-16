#if PILOT_SESSION_PROOF
import AppKit
import ScreenCaptureKit
import AVFoundation

/// The OS records its own window composition. No drawing or frame processing.
/// Only the test process and its private fixture are in the allowlist.
private final class RecordingDelegate:NSObject,SCRecordingOutputDelegate,@unchecked Sendable{
    var began:Double=0
    var ended=false
    var failure=false
    func recordingOutputDidStartRecording(_ recordingOutput:SCRecordingOutput){
        let t=CACurrentMediaTime()
        DispatchQueue.main.async{self.began=t}
    }
    func recordingOutput(_ recordingOutput:SCRecordingOutput,didFailWithError error:Error){
        DispatchQueue.main.async{self.failure=true}
    }
    func recordingOutputDidFinishRecording(_ recordingOutput:SCRecordingOutput){
        DispatchQueue.main.async{self.ended=true}
    }
}

@MainActor final class SessionProof {
    static let shared=SessionProof()
    typealias Packet=[String:Any]
    let dir=PilotWire.directory
    let environment=ProcessInfo.processInfo.environment
    var audio:URL?{environment["PILOT_DEMO_AUDIO"].map{URL(fileURLWithPath:$0)}}
    private let rec=RecordingDelegate()
    private var anchor=0
    private var began=0.0
    private var done=false
    private var log=[Packet]()
    private var stop=false
    private var started=false
    func show(_ panel:NSWindow){
        guard anchor>0 || environment["PILOT_REPORT"]=="1" else{return}
        panel.sharingType = .readOnly
        panel.level = .normal
        panel.ignoresMouseEvents=true
        if anchor>0{panel.order(.above,relativeTo:anchor)}else{panel.orderBack(nil)}
    }
    func event(_ packet:Packet){
        guard let phase=packet["phase"] as? String else{return}
        if phase=="interrupted"{stop=true}
        if phase=="hello"{started=true}
        if rec.began>0 {
            var v:Packet=["time":CACurrentMediaTime()-rec.began,"phase":phase]
            if phase=="guides",let item=(packet["items"] as? [Packet])?.first{v["guide"]=item["title"]}
            for k in ["mode","detail","elapsed_us","count","final","total","drawn"] where packet[k] != nil{v[k]=packet[k]}
            log.append(v)
        }
    }
    func transcript(_ final:Bool,_ s:String){
        if final{log.append(["time":CACurrentMediaTime()-rec.began,"heard":s])}
    }
    func status(_ s:String){
        if s=="Listening"{began=CACurrentMediaTime()-rec.began}
        if s=="End of recording"{done=true}
    }
    func start(_ app:Controller){
        Task { @MainActor in
            do{try await perform(app)}catch{fputs("Cannot record \(error)\n",stderr)}
            app.leave()
        }
    }
    func perform(_ app:Controller)async throws{
        #if PILOT_DOCUMENT_TEST
        if environment["PILOT_REPORT"]=="1"{try await reportRun(app);return}
        #endif
        let front=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let paste=NSPasteboard.general.changeCount
        let recordingRequested = !CommandLine.arguments.contains("--exercise")
        guard let aud=audio,let base=environment["PILOT_ORDERS"],let folder=environment["PILOT_FOLDER"],
              let token=environment["PILOT_ORDER_PID"],let pid=Int32(token),
              let info=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:base+"/result.json"))) as? Packet,
              let wid=info["window"] as? Int,info["pid"] as? Int32==pid,
              let proc=NSRunningApplication(processIdentifier:pid),proc.executableURL?.lastPathComponent=="orders",
              let screen=NSScreen.screens.first,screen.frame.width>=1100,screen.frame.height>=680,
              let sid=screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID,
              (!recordingRequested || CGPreflightScreenCaptureAccess()) else{throw CocoaError(.featureUnsupported)}
        let duration=try await AVURLAsset(url:aud).load(.duration).seconds
        for _ in 0..<150 where !started{try await Task.sleep(for:.milliseconds(25))}
        guard started,app.connected else{throw CocoaError(.executableNotLoadable)}
        anchor=wid
        app.anchor = .init(x:725,y:screen.frame.maxY-148-app.hub.frame.height)
        app.hub.setFrameOrigin(app.anchor)
        app.visible=true
        show(app.hub)
        app.useFolder(URL(fileURLWithPath:folder,isDirectory:true))
        try await Task.sleep(for:.milliseconds(250))
        let stream: SCStream?
        if recordingRequested {
            stream = try await beginRecording(pid, wid, sid)
        } else {
            stream = nil
            rec.began = CACurrentMediaTime()
        }
        try await Task.sleep(for:.milliseconds(600))
        app.pill.mic.performClick(nil)
        let deadline=CACurrentMediaTime()+duration+6
        while !done && !stop && !rec.failure && CACurrentMediaTime()<deadline {
            try await Task.sleep(for:.milliseconds(50))
        }
        if !stop,app.speech != nil {app.pill.mic.performClick(nil)}
        try await Task.sleep(for:.milliseconds(500))
        if let stream {
            try? await stream.stopCapture()
            for _ in 0..<120 where !rec.ended && !rec.failure {try await Task.sleep(for:.milliseconds(25))}
        }
        let report:Packet=["audioOffset":began,"speechEnded":done,"seconds":CACurrentMediaTime()-rec.began,
            "recorded":recordingRequested && rec.ended,"ended":rec.ended || !recordingRequested,
            "stop":stop,"events":log,"sameForeground":front==NSWorkspace.shared.frontmostApplication?.processIdentifier,
            "sameClipboard":paste==NSPasteboard.general.changeCount,"clickThrough":app.guides.safe]
        try JSONSerialization.data(withJSONObject:report,options:[.sortedKeys]).write(to:dir.appendingPathComponent("session.json"))
    }
    private func beginRecording(_ pid: Int32, _ wid: Int, _ sid: CGDirectDisplayID) async throws -> SCStream {
        let all=try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:false)
        let own=all.applications.filter{$0.processID==pid || $0.processID==getpid()}
        guard own.count==2,let display=all.displays.first(where:{$0.displayID==sid}),
              all.windows.contains(where:{$0.windowID==wid && $0.owningApplication?.processID==pid})else{throw CocoaError(.fileNoSuchFile)}
        let filter=SCContentFilter(display:display,including:own,exceptingWindows:[])
        filter.includeMenuBar=false
        return try await capture(filter:filter,area:CGRect(x:64,y:78,width:1024,height:576))
    }
    private func capture(filter:SCContentFilter,area:CGRect)async throws->SCStream{
        let options=SCStreamConfiguration()
        options.showsCursor=false
        options.capturesAudio=false
        options.captureMicrophone=false
        options.sourceRect=area
        options.width=Int(area.width)*2;options.height=Int(area.height)*2
        let baseColor=CGColor(srgbRed:0.2,green:0.22,blue:0.24,alpha:1)
        defer{withExtendedLifetime(baseColor){}}
        options.backgroundColor=baseColor
        options.queueDepth=6
        options.minimumFrameInterval=CMTime(value:1,timescale:60)
        let stream=SCStream(filter:filter,configuration:options,delegate:nil)
        let recording=SCRecordingOutputConfiguration()
        recording.outputURL=dir.appendingPathComponent("window.mp4")
        recording.outputFileType = .mp4
        recording.videoCodecType = .h264
        let output=SCRecordingOutput(configuration:recording,delegate:rec)
        try stream.addRecordingOutput(output)
        try await stream.startCapture()
        for _ in 0..<100 where rec.began==0 && !rec.failure{try await Task.sleep(for:.milliseconds(20))}
        guard rec.began>0 else{try? await stream.stopCapture();throw CocoaError(.fileWriteUnknown)}
        return stream
    }
}
#endif

#if PILOT_SESSION_PROOF && PILOT_DOCUMENT_TEST
extension SessionProof{
    func reportRun(_ app:Controller)async throws{
        guard PreviewFixture.idle,let lab=DocumentRequest.labRoot,let audio,let screen=NSScreen.screens.first,
              screen.frame.width>=1360,screen.frame.height>=825,
              let id=screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID,
              CGPreflightScreenCaptureAccess(),AXIsProcessTrusted() else{throw CocoaError(.featureUnsupported)}
        let original=try Diagnostics.sampleReport(in:lab.appendingPathComponent("Downloads"))
        let bytes=try Data(contentsOf:original)
        let duration=try await AVURLAsset(url:audio).load(.duration).seconds
        for _ in 0..<150 where !started{try await Task.sleep(for:.milliseconds(25))}
        guard started,app.connected,app.workSession.phase.available else{throw CocoaError(.executableNotLoadable)}
        let front=NSWorkspace.shared.frontmostApplication?.processIdentifier,clipboard=NSPasteboard.general.changeCount
        app.anchor = .init(x:882,y:screen.frame.maxY-142-app.hub.frame.height)
        app.hub.setFrameOrigin(app.anchor)
        app.visible=true;show(app.hub)
        try await Task.sleep(for:.milliseconds(200))
        let catalog=try await SCShareableContent.current
        guard let pilot=catalog.applications.first(where:{$0.processID==getpid()}),
              let display=catalog.displays.first(where:{$0.displayID==id}) else{throw CocoaError(.fileNoSuchFile)}
        let allow=SCContentFilter(display:display,including:[pilot],exceptingWindows:[])
        allow.includeMenuBar=false
        let stream=try await capture(filter:allow,area:.init(x:64,y:78,width:1280,height:720))
        var allowed=false
        PreviewFixture.shared.positioned={ [weak self] doc in
            guard let self else{return}
            let filter=SCContentFilter(display:display,including:[pilot],exceptingWindows:[doc])
            filter.includeMenuBar=false
            try await stream.updateContentFilter(filter)
            allowed=true
            self.anchor=Int(doc.windowID)
            self.show(app.hub)
            for surface in app.guides.surfaces{if let panel=surface.window{self.show(panel)}}
            self.log.append(["time":CACurrentMediaTime()-self.rec.began,"phase":"preview","x":doc.frame.minX,"y":doc.frame.minY,"w":doc.frame.width,"h":doc.frame.height])
        }
        try? await Task.sleep(for:.milliseconds(470))
        app.pill.mic.performClick(nil)
        let deadline=CACurrentMediaTime()+duration+9
        var previous=DocumentTask.Phase.idle,marks=0,priorDraft=""
        while !done && !stop && !rec.failure && CACurrentMediaTime()<deadline {
            guard PreviewFixture.idle,app.workSession.phase.available else{stop=true;break}
            if app.documentTask.phase != previous{
                previous=app.documentTask.phase
                log.append(["time":CACurrentMediaTime()-rec.began,"phase":"report_"+previous.rawValue])
            }
            if marks != app.documentTask.marksPlaced{
                marks=app.documentTask.marksPlaced
                let mark=app.guides.marks.first{$0.tag=="pilot.report"}
                log.append(["time":CACurrentMediaTime()-rec.began,"phase":"matched_line","index":app.documentTask.highlighted,"box":NSStringFromRect(mark?.box ?? .zero),"rect":NSStringFromRect(mark?.target ?? .zero)])
            }
            if !app.shelf.text.isEmpty && priorDraft != app.shelf.text {
                priorDraft=app.shelf.text
                log.append(["time":CACurrentMediaTime()-rec.began,"phase":"draft","characters":priorDraft.count])
            }
            try? await Task.sleep(for:.milliseconds(45))
        }
        if app.speech != nil {app.endSpeech()}
        try? await Task.sleep(for:.milliseconds(400))
        try? await stream.stopCapture()
        for _ in 0..<120 where !rec.ended && !rec.failure{try? await Task.sleep(for:.milliseconds(20))}
        PreviewFixture.shared.positioned=nil
        let verified=PreviewFixture.shared.owned() != nil
        let closed=await PreviewFixture.shared.close()
        let saved=(try? FileManager.default.contentsOfDirectory(at:dir.appendingPathComponent("exports"),includingPropertiesForKeys:nil)) ?? []
        let checked=saved.count==1 && !priorDraft.isEmpty && (try? String(contentsOf:saved[0],encoding:.utf8).trimmingCharacters(in:.whitespacesAndNewlines))==priorDraft.trimmingCharacters(in:.whitespacesAndNewlines)
        let result=app.documentTask.last
        let report:Packet=["audioOffset":began,"speechEnded":done,"seconds":CACurrentMediaTime()-rec.began,"ended":rec.ended,
          "stop":stop,"events":log,"sameForeground":front==NSWorkspace.shared.frontmostApplication?.processIdentifier,
          "sameClipboard":clipboard==NSPasteboard.general.changeCount,"clickThrough":app.guides.safe,
          "previewAdded":allowed,"previewVerified":verified,"closed":closed,"marks":marks,"saved":checked,
          "correctFile":result?.file.url.standardizedFileURL.path==original.standardizedFileURL.path,
          "opinion":result?.opinion ?? "","unchanged":(try? Data(contentsOf:original))==bytes]
        try JSONSerialization.data(withJSONObject:report,options:[.sortedKeys]).write(to:dir.appendingPathComponent("session.json"))
    }
}
#endif
