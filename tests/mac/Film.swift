#if PILOT_FILM
import Foundation
import AppKit
import AVFoundation

@MainActor final class Film {
    static let shared=Film()
    var lastID:UInt64=0
    var audibleBins=[Double]()
    func loadMeter(_ url:URL)throws{
        // Score endpoint lag from the actual clip, not the end of its silence.
        let file=try AVAudioFile(forReading:url)
        let n=AVAudioFrameCount(file.processingFormat.sampleRate/100)
        let buffer=AVAudioPCMBuffer(pcmFormat:file.processingFormat,frameCapacity:n)!
        while file.framePosition<file.length{
            try file.read(into:buffer,frameCount:n)
            guard buffer.frameLength>0,let p=buffer.floatChannelData?[0] else{break}
            var sum:Float=0
            for i in 0..<Int(buffer.frameLength){sum+=p[i]*p[i]}
            if sum>0.00001*Float(buffer.frameLength){
                audibleBins.append(Double(file.framePosition)/file.processingFormat.sampleRate)
            }
        }
    }
    var start=0.0
    var phrase=""
    var settled=false
    var level=Array(repeating:CGFloat.zero,count:62)
    var line="Listening"
    var detail="Speech stays on this Mac"
    var bubble=""
    var audible=0.0
    var speechStart=0.0
    var updateAt=0.0
    var began=0.0
    var asked=0
    var agent=false
    var events=[[String:Any]]()
    var verifiedInventory=false
    var localLatency=0
    var noticeTime=0.0
    var measures=[Int]()
    static let accent=NSColor.pilotSky
    static let mist=NSColor(white:0.69,alpha:1)
    static let paper=NSColor(white:0.96,alpha:1)
    static let sheet=NSColor(srgbRed:0.156,green:0.164,blue:0.18,alpha:1)

    private func eventLine(_ v:String,_ note:String=""){
        line=v;detail=note;updateAt=CACurrentMediaTime()
    }
    func event(_ v:[String:Any]){
        let phase=v["phase"] as? String ?? ""
        let now=CACurrentMediaTime()
        if start>0{events.append(["at":now-start,"event":phase,"mode":v["mode"] as? String ?? "","final":v["final"] as? Bool ?? false])}
        switch phase {
        case "scope":eventLine("Folder ready","Two sample requests")
        case "results":
            if let name=(v["items"] as? [String])?.first{
                eventLine(name.lowercased().contains("scanner") ? "Scanner request":"Printer request","Found in the selected folder")
            }
        case "document":
            if v["mode"] as? String=="preview" {eventLine("Preview","Opened the selected file locally")}
            else{eventLine("Writing","On this Mac with Apple Intelligence")}
        case "note_ready":eventLine("Taking a note","Waiting for the next line")
        case "shorten":eventLine("Revising","The first version stays in Recent Drafts")
        case "review":eventLine("Held for review","Nothing was sent")
        case "queued":eventLine("Checking inventory","Via the connected MCP client")
        case "complete":
            if v["detail"] as? String=="Batch"{
                let micros=(v["elapsed_us"] as? NSNumber)?.intValue ?? 0
                eventLine("Three checks",String(format:"%.1f ms in the engine",Double(micros)/1000))
                verifiedInventory=true;noticeTime=now
            }
        case "draft":eventLine("Note","Unsaved on this Mac")
        case "unavailable":eventLine("Waiting for an agent")
        case "failed","interrupted":eventLine("Stopped","No success recorded")
        default:break
        }
    }
    func run(_ app:Controller){
        Task{@MainActor in
            do{try await perform(app)}
            catch{fputs("Recording failed. \(error.localizedDescription)\n",stderr)}
            NSApp.terminate(nil)
        }
    }
    func caption(_ s:String,_ x:Double,_ y:Double,_ size:Double,_ color:NSColor,_ width:Double=340,_ height:Double=28,_ weight:NSFont.Weight = .medium,mono:Bool=false,align:NSTextAlignment = .left){
        let font=mono ? NSFont.monospacedDigitSystemFont(ofSize:size,weight:weight):NSFont.systemFont(ofSize:size,weight:weight)
        let p=NSMutableParagraphStyle()
        p.lineBreakMode = .byWordWrapping;p.lineSpacing=3;p.alignment=align
        (s as NSString).draw(with:.init(x:x,y:y,width:width,height:height),options:[.usesLineFragmentOrigin,.usesFontLeading,.truncatesLastVisibleLine],attributes:[.font:font,.foregroundColor:color,.paragraphStyle:p])
    }
    func snap(_ view:NSView,at p:CGPoint,zoom:CGFloat=1){
        let r=view.bounds
        guard let rep=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:Int(r.width*2),pixelsHigh:Int(r.height*2),bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0) else{return}
        rep.size=r.size
        rep.bitmapData?.initialize(repeating:0,count:rep.bytesPerRow*rep.pixelsHigh)
        view.layoutSubtreeIfNeeded()
        view.cacheDisplay(in:r,to:rep)
        _=rep.draw(in:CGRect(origin:p,size:.init(width:r.width*zoom,height:r.height*zoom)),from:r,operation:.sourceOver,fraction:1,respectFlipped:true,hints:nil)
    }
    func frame(_ ctx:CGContext,_ app:Controller,_ elapsed:Double){
        let now=CACurrentMediaTime()
        let white=Self.paper,a=Self.accent,m=Self.mist
        Self.sheet.setFill();ctx.fill(.init(x:0,y:0,width:800,height:450))
        NSColor(white:1,alpha:0.1).setFill()
        ctx.fill(.init(x:34,y:64,width:732,height:0.5))
        ctx.fill(.init(x:34,y:390,width:732,height:0.5))
        var pip=Pip();pip.began=start;pip.mode = .ready
        pip.draw(in:.init(x:33,y:16,width:32,height:32),time:now)
        caption("CircuitPaw Pilot",74,21,17,white,220,26,.semibold)
        caption("Voice control",291,24,13,m,218,22)
        caption("1×",598,24,13,m,34,20,.medium)
        caption(String(format:"%02d:%05.2f",Int(elapsed/60),elapsed.truncatingRemainder(dividingBy:60)),635,20,19,white,130,28,.medium,mono:true,align:.right)
        if (line=="Writing" || line=="Revising"),!app.writing.showingWork,
           let item=app.writing.recent.first,app.shelf.text==item.body{
            eventLine(item.title,String(format:"%.2f s on this Mac",Double(item.elapsed)/1e6))
        }
        if verifiedInventory && now-noticeTime<1.25{
            caption("MCP",34,111,12,a,134,24,.semibold)
            caption("File, browser\nand display",33,144,28,white,342,158,.semibold)
        }else{
            caption(settled && localLatency>0 ? "Recognized   ·   \(localLatency) ms after speech":"Listening",34,111,13,a,340,24,.semibold)
            caption(phrase.isEmpty ? "Say what you need.":phrase,33,144,phrase.count>50 ? 24:27,white,334,152,.semibold)
        }
        for i in level.indices{
            let height=2+min(26,23*sqrt(level[i]))
            (i>46 ? a:NSColor(white:0.78,alpha:0.8)).setFill()
            NSBezierPath(roundedRect:.init(x:35+Double(i)*4.9,y:302-height/2,width:2.7,height:height),xRadius:1.3,yRadius:1.3).fill()
        }
        caption(line,34,331,15,white,333,22,.semibold)
        caption(detail,34,354,12,m,345,25)
        let size=app.shelf.frame.size
        let visible=app.shelf.hasContent
        let pos=visible ? min(138,225-(66+size.height)/2):186
        snap(app.pill,at:.init(x:417,y:pos))
        if visible,let v=app.shelf.contentView{snap(v,at:.init(x:417,y:pos+65))}
        caption("Local speech recognition    /    Synthetic voice",34,410,12,m,421,18)
        caption("Live recording    /    No microphone",491,410,12,m,274,18,.regular,align:.right)
    }
    func perform(_ app:Controller)async throws{
        let dir=PilotWire.directory
        for _ in 0..<250{if app.connected {break};try await Task.sleep(for:.milliseconds(20))}
        guard app.connected,let file=ProcessInfo.processInfo.environment["PILOT_DEMO_AUDIO"],
              let scope=ProcessInfo.processInfo.environment["PILOT_FOLDER"] else{throw CocoaError(.fileReadUnknown)}
        try loadMeter(URL(fileURLWithPath:file))
        app.useFolder(URL(fileURLWithPath:scope))
        let clip=try Clip(output:dir.appendingPathComponent("live.mp4"))
        let initial=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let clipboard=NSPasteboard.general.changeCount
        let speech=PilotSpeech(result:{id,final,text,t in
            DispatchQueue.main.async{
                let now=CACurrentMediaTime()
                self.phrase=text
                self.settled=final
                if final{
                    self.asked+=1
                    if let end=self.audibleBins.last(where:{$0<=t+0.01}){
                        self.localLatency=Int(((now-self.speechStart-end)*1000).rounded())
                        self.measures.append(self.localLatency)
                    }
                }
                self.events.append(["at":now-self.start,"heard":text,"audio":t,"final":final])
                if !final && !app.pill.stopped{app.update("Listening",text)}
                app.wire.send(["id":id,"kind":final ? "final":"partial","text":text])
            }
        },level:{amount in DispatchQueue.main.async{
            self.level.removeFirst();self.level.append(CGFloat(amount))
            app.pill.meter(amount)
        }},state:{s in DispatchQueue.main.async{
            if s=="Listening"{
                self.speechStart=CACurrentMediaTime()
                app.pill.isListening=true;app.update("Listening","On this Mac")
            }
        }})
        try await Task.sleep(for:.milliseconds(400))
        start=CACurrentMediaTime()
        var ready=false
        let task=Task{
            defer{ready=true}
            try await Task.sleep(for:.milliseconds(700))
            try await speech.run(file:URL(fileURLWithPath:file))
        }
        var endTime=Double.infinity
        var peak=0.0
        while CACurrentMediaTime()<endTime{
            let t=CACurrentMediaTime()-start
            if ready && !endTime.isFinite{endTime=CACurrentMediaTime()+0.5}
            if t>180{throw CocoaError(.fileReadUnknown)}
            peak=max(peak,t-clip.last)
            autoreleasepool {clip.push(t){self.frame($0,app,t)}}
            try await Task.sleep(for:.milliseconds(26))
        }
        try await task.value
        try await clip.end()
        let data:[String:Any]=["seconds":clip.last,"audioStart":speechStart-start,"frames":clip.count,"dropped":clip.dropped,"largest_gap":peak,"turns":asked,"actions":events,"speech_ms":measures,"inventory":verifiedInventory,
            "foreground_unchanged":NSWorkspace.shared.frontmostApplication?.processIdentifier==initial,
            "clipboard_unchanged":clipboard==NSPasteboard.general.changeCount]
        try JSONSerialization.data(withJSONObject:data,options:[.sortedKeys]).write(to:dir.appendingPathComponent("film.json"))
    }
}
#endif
