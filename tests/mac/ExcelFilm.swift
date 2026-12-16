import AppKit
import AVFoundation

@main struct ExcelFilm {
    typealias Obj=[String:Any]
    @MainActor static func main()async throws {
        _=NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let dir=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
        let sound=URL(fileURLWithPath:CommandLine.arguments[2])
        let report=try JSONSerialization.jsonObject(with:Data(contentsOf:dir.appendingPathComponent("excel-timing.json"))) as! Obj
        let events=report["events"] as! [Obj]
        let frames=report["frames"] as! [Obj]
        guard let end=events.first(where:{$0["phase"] as? String=="grid_saved"}),let first=frames.first?["t"] as? Double,let last=frames.last?["t"] as? Double,
          let words=events.first(where:{$0["final"] as? Bool==true}),
          let complete=events.last?["at"] as? Double,report["passed"] as? Bool==true,
          end["verified"] as? Int==1024,end["colors"] as? Int==6,frames.count>5 else{exit(2)}
        let request=words["text"] as! String
        let final=words["at"] as! Double
        let mic=report["start"] as! Double
        let total=complete-final
        let stream=events.first{$0["phase"] as? String=="excel_stream"}?["wait_ms"] as? Int ?? 0
        let groups=events.filter{$0["phase"] as? String=="grid"}
        let paints=groups.map{$0["at"] as! Double}
        let checks=end["at"] as! Double
        let window=events.first{$0["phase"] as? String=="excel_book"}!["at"] as! Double
        let framesAt=frames.map{$0["t"] as! Double}
        let images=frames.map{NSImage(contentsOf:dir.appendingPathComponent($0["file"] as! String))!}
        let audio=try AVAudioFile(forReading:sound)
        let buf=AVAudioPCMBuffer(pcmFormat:audio.processingFormat,frameCapacity:AVAudioFrameCount(audio.length))!
        try audio.read(into:buf)
        let n=Int(buf.frameLength)
        let p=buf.floatChannelData![0]
        let sampleRate=audio.processingFormat.sampleRate
        let ink=NSColor(srgbRed:0.082,green:0.087,blue:0.096,alpha:1)
        let white=NSColor.pilotText,accent=NSColor.pilotSky,mist=NSColor(white:0.67,alpha:1)
        func text(_ s:String,_ x:Double,_ y:Double,_ size:Double,_ col:NSColor,_ w:Double=370,_ weight:NSFont.Weight = .medium,_ mono:Bool=false,_ align:NSTextAlignment = .left){
            let font=mono ? NSFont.monospacedDigitSystemFont(ofSize:size,weight:weight):NSFont.systemFont(ofSize:size,weight:weight)
            let st=NSMutableParagraphStyle();st.lineBreakMode = .byWordWrapping;st.lineSpacing=3;st.alignment=align
            (s as NSString).draw(with:.init(x:x,y:y,width:w,height:220),options:[.usesLineFragmentOrigin,.usesFontLeading],attributes:[.font:font,.foregroundColor:col,.paragraphStyle:st])
        }
        func background(_ box:CGRect,_ col:NSColor,_ corner:CGFloat=0){
            col.setFill();NSBezierPath(roundedRect:box,xRadius:corner,yRadius:corner).fill()
        }
        func bars(_ t:Double,_ x:Double,_ mid:Double)->CGFloat{
            let point=Int(max(0,t-mic)*sampleRate)
            var volume:CGFloat=0
            for i in 0..<65{
                let a=point+(i-64)*200
                var level:Float=0
                for j in stride(from:max(a,0),to:min(a+200,n),by:5){level=max(level,abs(p[j]))}
                let v=min(1,CGFloat(level)*2.7)
                if i>58{volume=max(volume,v)}
                let h=3+v*51
                background(.init(x:x+Double(i)*5.2,y:mid-h/2,width:2.5,height:h),i>51 ? accent:mist,1.2)
            }
            return volume
        }
        let replay=complete+1.05
        let finish=replay+10*(last-first)+2.12
        let film=try Clip(output:dir.appendingPathComponent("cat-raw.mp4"),width:1920,height:1080)
        let frameCount=Int(finish*60)
        for i in 0..<frameCount{
            let t=Double(i)/60
            while !film.input.isReadyForMoreMediaData {
                guard film.writer.status == .writing else{throw film.writer.error ?? CocoaError(.fileWriteUnknown)}
                try await Task.sleep(for:.milliseconds(2))
            }
            autoreleasepool{
                film.push(t){ctx in
                    background(.init(x:0,y:0,width:960,height:540),ink)
                    var cat=Pip()
                    cat.began=0
                    if t<first{
                        let heard=t>=final
                        let level=bars(t,430,359)
                        cat.mode=heard ? .thinking:.listening
                        cat.began=heard ? final:mic
                        cat.gaze=CGPoint(x:0.9,y:0.15)
                        cat.draw(in:.init(x:125,y:143,width:211,height:211),time:t,volume:level)
                        text("CircuitPaw Pilot",42,34,17,white,280,.semibold)
                        text("1×     REAL TIME",681,36,13,accent,234,.bold,false,.right)
                        text(heard ? "Recognized on this Mac":"Spoken request",430,128,16,accent,375,.semibold)
                        text("“"+request+"”",427,166,43,white,454,.semibold)
                        text(heard ? (t>=window ? "Checking the blank workbook":"Starting Microsoft Excel"):"Synthetic voice",430,304,20,mist,456)
                        text(heard ? "After recognition":"Audio",43,475,14,mist)
                        text(String(format:"%.2f s",max(0,t-(heard ? final:mic))),661,471,18,white,251,.medium,true,.right)
                        background(.init(x:43,y:453,width:871,height:1),.init(white:1,alpha:0.14))
                        return
                    }
                    let repeatPart=t>=replay
                    let clock=repeatPart ? first+(t-replay)*0.1:t
                    let done=repeatPart ? clock>=last : clock>=checks
                    let frame=framesAt.lastIndex(where:{$0<=clock+0.00001}) ?? 0
                    let visible=images[frame]
                    let ratio=visible.size.width/visible.size.height
                    let rect=CGRect(x:24,y:24,width:492*ratio,height:492)
                    NSGraphicsContext.saveGraphicsState()
                    NSBezierPath(roundedRect:rect,xRadius:8,yRadius:8).addClip()
                    visible.draw(in:rect,from:.zero,operation:.copy,fraction:1,respectFlipped:true,hints:[.interpolation:NSImageInterpolation.high.rawValue])
                    NSGraphicsContext.restoreGraphicsState()
                    let steps=paints.filter{$0<=clock}.count
                    let fills=max(0,steps-1)
                    cat.mode=done ? .done:steps==0 ? .reading:.pouncing
                    cat.began=done ? (repeatPart ? replay+10*(last-first):checks) : max(0,t-((clock-(paints.last(where:{$0<=clock}) ?? first))*(repeatPart ? 10:1)))
                    cat.gaze=CGPoint(x:-0.82,y:0.28)
                    cat.draw(in:.init(x:570,y:33,width:54,height:54),time:t)
                    text("Pilot   /   Excel",637,47,18,white,247,.semibold)
                    text(repeatPart ? "0.1×     SLOW REPLAY":"1×     REAL TIME",573,119,13,accent,358,.bold)
                    text(done ? "Saved and closed" : (steps==0 ? "Blank workbook":fills==0 ? "Square cells":(fills<8 ? "Filling the cells":"Checking the file")),572,152,33,white,373,.semibold)
                    text(done ? "All 1,024 cell colors match." : (steps==0 ? "A new sheet in Microsoft Excel." : "\(fills) of 8 groups applied."),574,203,18,mist,356)
                    for j in 0..<8{
                        background(.init(x:575+Double(j)*42,y:257,width:36,height:5),j<fills ? accent:NSColor(white:0.32,alpha:1),2)
                    }
                    if done{
                        text(String(format:"%.2f s",total),570,295,52,white,375,.semibold,true)
                        text("From recognition through save",574,364,16,mist,352)
                        text("Includes Excel startup and \(stream) ms\nfor the recorder to attach.",574,391,14,mist,356)
                    }else{
                        text(String(format:"%.3f s",max(0,min(clock,last)-first)),571,296,50,white,369,.medium,true)
                        text("Since the first workbook frame",574,363,15,mist,356)
                    }
                    text(done ? "Final recorded frame" : "Window capture   /   32 × 32",574,480,13,mist,360)
                }
            }
        }
        try await film.end()
        print("encoded",film.count,"dropped",film.dropped,"length",film.last,"replay",replay,"audio",mic)
    }
}
