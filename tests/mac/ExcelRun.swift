import AppKit
import AVFoundation
import CoreImage
import ScreenCaptureKit
import QuartzCore

// Single-window recording at native speed. Only workbook IDs signalled by
// the core after verifying a newly created blank BookN are eligible.
final class WindowTape:NSObject,SCStreamOutput,@unchecked Sendable {
    let queue=DispatchQueue(label:"Pilot.book.frames",qos:.userInitiated)
    let renderer=CIContext(options:[.cacheIntermediates:false])
    var stream:SCStream?
    var frames=[(Double,CGImage)]()
    let dir:URL
    let start:Double
    var marker:URL?
    init(dir:URL,start:Double){self.dir=dir;self.start=start}
    func attach(_ window:UInt32,_ pid:Int32) async throws{
        let catalog=try await SCShareableContent.excludingDesktopWindows(true,onScreenWindowsOnly:false)
        guard let target=catalog.windows.first(where:{
            $0.windowID==window && $0.owningApplication?.processID==pid && $0.owningApplication?.bundleIdentifier=="com.microsoft.Excel"
        }) else{throw CocoaError(.fileNoSuchFile)}
        let config=SCStreamConfiguration()
        config.showsCursor=false
        config.capturesAudio=false
        config.minimumFrameInterval=CMTime(value:1,timescale:60)
        config.queueDepth=6
        config.ignoreShadowsSingleWindow=true
        config.pixelFormat=kCVPixelFormatType_32BGRA
        let w=min(870,Int(target.frame.width)/2*2),h=min(850,Int(target.frame.height)/2*2)
        config.sourceRect=CGRect(x:0,y:0,width:w,height:h)
        config.width=w*2;config.height=h*2
        let filter=SCContentFilter(desktopIndependentWindow:target)
        let s=SCStream(filter:filter,configuration:config,delegate:nil)
        marker=dir.appendingPathComponent("exports/frame-\(window).ready")
        try s.addStreamOutput(self,type:.screen,sampleHandlerQueue:queue)
        stream=s
        try await s.startCapture()
    }
    func stream(_ stream: SCStream,didOutputSampleBuffer sampleBuffer: CMSampleBuffer,of type: SCStreamOutputType){
        guard type == .screen,let pixel=sampleBuffer.imageBuffer,frames.count<80,
              let info=(CMSampleBufferGetSampleAttachmentsArray(sampleBuffer,createIfNecessary:false) as? [[SCStreamFrameInfo:Any]])?.first,
              let status=info[.status] as? Int,status==SCFrameStatus.complete.rawValue else{return}
        let when=sampleBuffer.presentationTimeStamp.seconds
        let canvas=CIImage(cvPixelBuffer:pixel)
        guard let image=renderer.createCGImage(canvas,from:canvas.extent,format:.BGRA8,colorSpace:CGColorSpace(name:CGColorSpace.sRGB)!,deferred:false) else{return}
        frames.append((when-start,image))
        if frames.count==1,let marker{try? Data("ready".utf8).write(to:marker,options:.withoutOverwriting)}
    }
    func save() async throws->[[String:Any]]{
        try? await stream?.stopCapture()
        return try queue.sync {
            var output=[[String:Any]]()
            for (i,(time,frame)) in frames.enumerated(){
                let item="workbook\(i).png"
                let rep=NSBitmapImageRep(cgImage:frame)
                try rep.representation(using:.png,properties:[:])!.write(to:dir.appendingPathComponent(item))
                output.append(["t":time,"file":item,"w":frame.width,"h":frame.height])
            }
            frames.removeAll()
            return output
        }
    }
}
@main struct ExcelTrial {
    @MainActor static func main() async throws{
        let env=ProcessInfo.processInfo.environment
        let dir=PilotWire.directory
        guard let path=env["PILOT_DEMO_AUDIO"],env["PILOT_TEST_PROOF"]=="live_excel",
              PilotWire.path==dir.appendingPathComponent("private.sock").path,
              CGPreflightScreenCaptureAccess() else{exit(64)}
        let origin=CACurrentMediaTime()
        let wire=PilotWire()
        let tape=WindowTape(dir:dir,start:origin)
        var events=[[String:Any]]()
        var sent=false,ended=false,ok=false,attached=false,stopped=false
        let front=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let clip=NSPasteboard.general.changeCount
        wire.receive={ v in
            let time=CACurrentMediaTime()-origin
            DispatchQueue.main.async{
                let phase=v["phase"] as? String ?? ""
                var line=v
                line["at"]=time
                events.append(line)
                if phase=="interrupted"{stopped=true;ended=true}
                if phase=="excel_book",let win=v["window"] as? UInt32,let pid=v["pid"] as? Int32{
                    Task{do{try await tape.attach(win,pid);attached=true}catch{fputs("Could not record Excel window \(error.localizedDescription)\n",stderr)}}
                }
                if phase=="grid_saved"{ok=v["verified"] as? Int==1024 && v["colors"] as? Int==6}
                if phase=="failed" || (phase=="complete" && v["detail"] as? String=="excel cat"){ended=true}
            }
        }
        guard wire.connect()else{exit(65)}
        var begin=0.0
        let voice=PilotSpeech(result:{id,final,words,end in
            let now=CACurrentMediaTime()-origin
            DispatchQueue.main.async{
                events.append(["at":now,"text":words,"final":final,"audioEnd":end])
                // Only the recorded test command can reach the real core.
                let phrase=words.lowercased().split(whereSeparator:{!$0.isLetter}).joined(separator:" ")
                if final && !stopped && !sent && ["draw a pixel cat in excel","draw a cat in excel","draw a pixel cat in microsoft excel"].contains(phrase) {
                    sent=true
                    wire.send(["kind":"final","id":id,"text":words])
                }
            }
        },state:{state in
            let now=CACurrentMediaTime()-origin
            DispatchQueue.main.async{if state=="Listening"{begin=now}}
        })
        try await Task.sleep(for:.milliseconds(380))
        try await voice.run(file:URL(fileURLWithPath:path))
        for _ in 0..<850 {
            try await Task.sleep(for:.milliseconds(20))
            if ended {break}
        }
        wire.close()
        let frames=try await tape.save()
        let report:[String:Any]=["events":events,"frames":frames,"start":begin,"sent":sent,"passed":ok,"attached":attached,"stopped":stopped,"sameForeground":front==NSWorkspace.shared.frontmostApplication?.processIdentifier,"sameClipboard":clip==NSPasteboard.general.changeCount]
        let data=try JSONSerialization.data(withJSONObject:report,options:[.sortedKeys])
        try data.write(to:dir.appendingPathComponent("excel-timing.json"))
        if !ok || stopped{exit(1)}
    }
}
