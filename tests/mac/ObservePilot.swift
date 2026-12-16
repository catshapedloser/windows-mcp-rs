// A passive recorder for interactive acceptance. No Pilot socket, events,
// command playback, generated frames, audio, overlays or window activation.
// Restrict the OS capture to a single Pilot process, optionally accompanied
// by one Calculator or Clock process, one specified lab note or new documents
// created inside an isolated Pilot lab. Never record a whole screen.
import AppKit
import ScreenCaptureKit
import AVFoundation

private final class Observer:NSObject,SCRecordingOutputDelegate,@unchecked Sendable{
    var started=false
    var ended=false
    var failed=false
    func recordingOutputDidStartRecording(_ o:SCRecordingOutput){
        DispatchQueue.main.async{self.started=true}
    }
    func recordingOutput(_ o:SCRecordingOutput,didFailWithError error:Error){
        DispatchQueue.main.async{self.failed=true}
    }
    func recordingOutputDidFinishRecording(_ o:SCRecordingOutput){
        DispatchQueue.main.async{self.ended=true}
    }
}

@main
enum ObservePilot{
    @MainActor static func main()async{
        guard CGPreflightScreenCaptureAccess() else{print("Recorder has no capture access.");exit(3)}
        let a=CommandLine.arguments
        guard (4...5).contains(a.count),let pid=Int32(a[1]),let seconds=Int(a[2]),(3...600).contains(seconds),
              a[3].hasSuffix(".mp4"),!FileManager.default.fileExists(atPath:a[3]) else{
            print("Use ObservePilot <Pilot PID> <seconds> <new file.mp4> [Calculator PID or clock:PID]")
            exit(2)
        }
        let docs:URL?
        var old=Set<String>()
        if a.count==5,a[4].hasPrefix("/"){
            let approved=URL(fileURLWithPath:a[4]).standardizedFileURL
            let single=approved.lastPathComponent.range(of:"^Pilot-Note-[A-Za-z0-9_-]{16}\\.txt$",options:.regularExpression) != nil
            let root=single ? approved.deletingLastPathComponent():approved
            guard root.path==root.resolvingSymlinksInPath().path,root.lastPathComponent=="exports",
                  root.deletingLastPathComponent().lastPathComponent.range(of:"^ui[0-9]{2}[a-z0-9]*$",options:.regularExpression) != nil,
                  ["work","pilot-lab-1215"].contains(root.deletingLastPathComponent().deletingLastPathComponent().lastPathComponent),
                  let first=try? FileManager.default.contentsOfDirectory(atPath:root.path) else{exit(9)}
            docs=root;old=Set(first)
            if single{
                guard approved.path==approved.resolvingSymlinksInPath().path,old.contains(approved.lastPathComponent) else{exit(9)}
                old.remove(approved.lastPathComponent)
            }
        }else{docs=nil}
        do{
            let catalog=try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:false)
            let displayID=CGMainDisplayID()
            guard let d=catalog.displays.first(where:{$0.displayID==displayID}),
                  let pilot=catalog.applications.first(where:{$0.processID==pid && $0.bundleIdentifier=="com.circuitpaw.pilot"}) else{exit(4)}
            var included=[pilot]
            if a.count==5,docs==nil{
                let clock=a[4].hasPrefix("clock:")
                let raw=clock ? String(a[4].dropFirst(6)):a[4]
                guard let other=Int32(raw),let app=catalog.applications.first(where:{
                    $0.processID==other && $0.bundleIdentifier==(clock ? "com.apple.clock":"com.apple.calculator")
                }) else{exit(5)}
                included.append(app)
            }
            let filter=SCContentFilter(display:d,including:included,exceptingWindows:[])
            filter.includeMenuBar=false
            let cfg=SCStreamConfiguration()
            cfg.showsCursor=false;cfg.capturesAudio=false;cfg.captureMicrophone=false
            let rect=CGRect(x:0,y:0,width:d.width,height:d.height)
            let crop: CGRect
            if included.count==1 && docs==nil {
                let w=min(rect.width,1024)
                crop=CGRect(x:floor((rect.width-w)/2),y:0,width:w,height:rect.height)
            }else{crop=rect}
            cfg.sourceRect=crop
            let factor=min(2,2560/crop.width,1800/crop.height)
            cfg.width=2*Int(crop.width*factor/2);cfg.height=2*Int(crop.height*factor/2)
            let gray=CGColor(srgbRed:0.126,green:0.13,blue:0.15,alpha:1)
            cfg.backgroundColor=gray;cfg.queueDepth=5
            cfg.minimumFrameInterval=CMTime(value:1,timescale:60)
            let stream=SCStream(filter:filter,configuration:cfg,delegate:nil)
            let config=SCRecordingOutputConfiguration()
            config.outputURL=URL(fileURLWithPath:a[3])
            config.outputFileType = .mp4;config.videoCodecType = .h264
            let events=Observer()
            let recorder=SCRecordingOutput(configuration:config,delegate:events)
            try stream.addRecordingOutput(recorder)
            try await stream.startCapture()
            for _ in 0..<100 where !events.started && !events.failed{try await Task.sleep(for:.milliseconds(20))}
            guard events.started else{try? await stream.stopCapture();exit(6)}
            print("Recording",cfg.width,cfg.height,"processes",included.count);fflush(stdout)
            let stop=URL(fileURLWithPath:a[3]+".finish")
            var selected=Set<CGWindowID>()
            var seen=false
            let deadline=ContinuousClock.now.advanced(by:.seconds(seconds))
            while ContinuousClock.now<deadline && !events.failed && !FileManager.default.fileExists(atPath:stop.path){
                if NSRunningApplication(processIdentifier:pid)?.isTerminated != false{break}
                if let root=docs {
                    let names=Set(try FileManager.default.contentsOfDirectory(atPath:root.path)).subtracting(old).filter{title in
                        guard let info=try? root.appendingPathComponent(title).resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey]),
                              info.isRegularFile==true,info.isSymbolicLink==false else{return false}
                        return title.hasSuffix(".xlsx") || (title.hasSuffix(".txt") && title.hasPrefix("Pilot-Note-"))
                    }
                    if !names.isEmpty || seen{
                        let content=try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:true)
                        let windows=content.windows.filter{w in
                            guard let app=w.owningApplication else{return false}
                            if app.processID==pid && app.bundleIdentifier=="com.circuitpaw.pilot"{return true}
                            guard let title=w.title,w.windowLayer==0 else{return false}
                            let file=title.components(separatedBy:" — ")[0]
                            let ext=app.bundleIdentifier=="com.microsoft.Excel" ? ".xlsx":(app.bundleIdentifier=="com.apple.TextEdit" ? ".txt":nil)
                            guard let ext else{return false}
                            let full=file.hasSuffix(ext) ? file:file+ext
                            return names.contains(full)
                        }
                        let ids=Set(windows.map(\.windowID))
                        if ids != selected {
                            let f=SCContentFilter(display:d,including:windows)
                            f.includeMenuBar=false
                            try await stream.updateContentFilter(f)
                            selected=ids
                            if !seen && windows.contains(where:{$0.owningApplication?.processID != pid}){
                                seen=true;print("Owned app document visible");fflush(stdout)
                            }
                        }
                    }
                }
                try await Task.sleep(for:.milliseconds(docs==nil ? 100:172))
            }
            try await stream.stopCapture()
            for _ in 0..<200 where !events.ended && !events.failed {try await Task.sleep(for:.milliseconds(25))}
            withExtendedLifetime((gray,events,recorder)){}
            guard events.ended && !events.failed else{exit(7)}
            print("Recorder closed.")
        }catch{ print("Recording failed with code",(error as NSError).code);exit(8) }
    }
}
