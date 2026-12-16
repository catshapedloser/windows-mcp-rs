import AppKit
import AVFoundation

/// A read-only activity window. Live activity is retained only while this
/// window is open. Playback uses a separate synthetic test file and has no wire.
@MainActor final class ActivityPanel:NSPanel,NSWindowDelegate{
    typealias Row=[String:Any]
    private final class Layout:NSView{override var isFlipped:Bool{true}}
    private let surface=Layout(frame:.init(x:0,y:0,width:650,height:484))
    private let source=NSSegmentedControl(labels:["This session","Voice test"],trackingMode:.selectOne,target:nil,action:nil)
    private let state=NSTextField(labelWithString:"")
    private let clock=NSTextField(labelWithString:"")
    private let heard=NSTextField(wrappingLabelWithString:"")
    private let detail=NSTextField(wrappingLabelWithString:"")
    private let task=NSTextField(labelWithString:"")
    private var lines=[(NSTextField,NSTextField)]()
    private let play=PilotButton("pause.fill","Pause playback")
    private let sound=PilotButton("speaker.slash.fill","Play synthetic voice")
    private let seek=NSSlider(value:0,minValue:0,maxValue:1,target:nil,action:nil)
    private let follow=NSButton(title:"Go live",target:nil,action:nil)
    private var ticker:Timer?
    private var voice:AVAudioPlayer?
    private var rows=[Event]()
    private var checks=[(Double,Bool)]()
    private var start=CACurrentMediaTime()
    private var sourceEpoch=0.0
    private var soundOffset=0.0
    private var elapsed=0.0
    private var limit=0.0
    private var lastRefresh=0.0
    private var newest=0.0
    private var lastDrawn = -1
    private var pauseStamp=0.0
    private var stream:FileHandle?
    private var background:FileHandle?
    private var work=Data(),side=Data()
    private enum Playback{case session,live,playing,paused}
    private enum TestState{case pending,running,finished,stopped,unavailable}
    private var mode=Playback.session
    private var progress=TestState.pending
    private struct Event{
        let t:Double,label:String,text:String
        let phrase:Bool
    }
    static var example:URL?{
        if let root=Bundle.main.resourceURL?.appendingPathComponent("VoiceTest",isDirectory:true),
           FileManager.default.isReadableFile(atPath:root.appendingPathComponent("live.jsonl").path) {
            return root
        }
        guard let ref=Bundle.main.url(forResource:"Trial",withExtension:"txt"),
            let raw=try? String(contentsOf:ref,encoding:.utf8).trimmingCharacters(in:.whitespacesAndNewlines),
            raw.hasPrefix("/"),!raw.contains("\n") else{return nil}
        let folder=URL(fileURLWithPath:raw,isDirectory:true)
        guard folder.lastPathComponent=="third90",FileManager.default.isReadableFile(atPath:folder.appendingPathComponent("live.jsonl").path)else{return nil}
        return folder
    }
    override var canBecomeKey:Bool{true}
    init(){
        super.init(contentRect:surface.bounds,styleMask:[.titled,.closable,.fullSizeContentView],backing:.buffered,defer:false)
        title="Pilot Activity"
        isReleasedWhenClosed=false;hidesOnDeactivate=false;delegate=self
        isMovableByWindowBackground=true;titlebarAppearsTransparent=true;titleVisibility = .hidden
        appearance=NSAppearance(named:.darkAqua)
        backgroundColor = .pilotInk
        contentView=surface
        func place(_ field:NSTextField,_ box:NSRect,_ font:NSFont,_ color:NSColor){
            field.frame=box;field.font=font;field.textColor=color;surface.addSubview(field)
        }
        func rule(_ y:CGFloat){
            let rule=NSBox(frame:.init(x:24,y:y,width:602,height:1));rule.boxType = .separator;surface.addSubview(rule)
        }
        let icon=NSImageView(image:Pip.menuIcon());icon.contentTintColor = .pilotSky
        icon.frame = .init(x:24,y:44,width:24,height:24);surface.addSubview(icon)
        place(NSTextField(labelWithString:"Activity"),.init(x:57,y:39,width:175,height:38),.systemFont(ofSize:23,weight:.semibold),.pilotText)
        source.frame = .init(x:383,y:39,width:246,height:32)
        source.target=self;source.action = #selector(change);source.selectedSegment=0
        source.setEnabled(Self.example != nil,forSegment:1)
        surface.addSubview(source)
        rule(84)
        place(state,.init(x:24,y:102,width:433,height:23),.systemFont(ofSize:13,weight:.semibold),.pilotSky)
        place(clock,.init(x:460,y:100,width:166,height:25),.monospacedDigitSystemFont(ofSize:15,weight:.medium),.pilotSecondary)
        clock.alignment = .right
        place(heard,.init(x:24,y:136,width:600,height:64),.systemFont(ofSize:21,weight:.medium),.pilotText)
        place(task,.init(x:24,y:205,width:604,height:23),.systemFont(ofSize:14,weight:.semibold),.pilotSky)
        place(detail,.init(x:24,y:230,width:600,height:64),.systemFont(ofSize:14,weight:.regular),.pilotText)
        rule(302)
        for i in 0..<4{
            let time=NSTextField(labelWithString:""),info=NSTextField(labelWithString:"")
            let y=CGFloat(316+i*24)
            place(time,.init(x:24,y:y,width:66,height:22),.monospacedDigitSystemFont(ofSize:13,weight:.regular),.pilotSecondary)
            place(info,.init(x:100,y:y,width:523,height:22),.systemFont(ofSize:13,weight:.medium),.pilotText)
            info.lineBreakMode = .byTruncatingTail
            lines.append((time,info))
        }
        rule(422)
        play.frame = .init(x:18,y:434,width:34,height:34)
        play.fire={ [weak self] in self?.togglePlay() }
        sound.frame = .init(x:60,y:434,width:34,height:34)
        sound.fire={ [weak self] in self?.toggleSound() }
        seek.frame = .init(x:106,y:438,width:391,height:26)
        seek.target=self;seek.action = #selector(scrub)
        follow.frame = .init(x:510,y:435,width:120,height:32)
        follow.target=self;follow.action = #selector(tail)
        for item in [play,sound,seek,follow] as [NSView]{surface.addSubview(item)}
        center()
    }
    func open(test:Bool=false,reveal:Bool=true){
        source.selectedSegment=test && Self.example != nil ? 1:0
        change()
        if reveal{makeKeyAndOrderFront(nil)}
    }
    private func clear(){
        ticker?.invalidate();ticker=nil
        voice?.stop();voice=nil
        try? stream?.close();stream=nil;try? background?.close();background=nil
        rows.removeAll();checks.removeAll();work.removeAll();side.removeAll()
        start=CACurrentMediaTime();elapsed=0;limit=0;lastRefresh=0;newest=0;lastDrawn = -1
        sourceEpoch=0;soundOffset=0;progress = .pending
        for row in lines{row.0.stringValue="";row.1.stringValue=""}
        state.stringValue="";task.stringValue="";detail.stringValue="";heard.stringValue=""
    }
    func windowWillClose(_ notification:Notification){ clear();mode = .session }
    @objc private func change(){
        clear()
        mode = .session
        if source.selectedSegment==1,let base=Self.example{
            stream=try? FileHandle(forReadingFrom:base.appendingPathComponent("live.jsonl"))
            background=try? FileHandle(forReadingFrom:base.appendingPathComponent("background.jsonl"))
            mode = .live
            scan()
            if progress == .finished || progress == .stopped{mode = .playing;elapsed=0}
        }
        updatePlayback()
        lastRefresh=CACurrentMediaTime()
        tick()
        let timer=Timer(timeInterval:0.12,repeats:true){ [weak self] _ in MainActor.assumeIsolated{self?.tick()} }
        RunLoop.main.add(timer,forMode:.common);ticker=timer
    }
    private func updatePlayback(){
        let tape=mode != .session
        for item in [play,sound,seek,follow] as [NSControl]{item.isEnabled=tape}
        play.symbol(mode == .paused ? "play.fill":"pause.fill",mode == .paused ? "Play recording":"Pause recording")
        sound.symbol(voice==nil ? "speaker.slash.fill":"speaker.wave.2.fill",voice==nil ? "Play synthetic voice":"Mute",voice==nil ? .pilotText:.pilotSky)
        follow.title=progress == .running ? "Go live":"From start"
    }
    private static func read(_ file:FileHandle?,_ rest:inout Data)->[Row]{
        guard let file,let packet=try? file.read(upToCount:4*1024*1024),!packet.isEmpty else{return []}
        rest.append(packet);var events=[Row]()
        // Keep a fragmented final line. Move the unread bytes once per read
        // instead of shifting the rest of a long trial after every record.
        var first=rest.startIndex
        while first < rest.endIndex,let i=rest[first...].firstIndex(of:10){
            if i>first,let row=try? JSONSerialization.jsonObject(with:rest[first..<i]) as? Row{events.append(row)}
            first=rest.index(after:i)
        }
        if first>rest.startIndex{rest.removeSubrange(..<first)}
        if rest.count>262144{rest.removeAll()}
        return events
    }
    private func scan(){
        if progress == .finished || progress == .stopped{return}
        guard stream != nil else{progress = .unavailable;return}
        let activity=Self.read(stream,&work)
        if !activity.isEmpty{newest=CACurrentMediaTime()}
        for item in activity{
            guard let ms=item["ms"] as? Double else{continue}
            let t=ms/1000
            if item["source"] as? String=="Listening"{soundOffset=t;progress = .running}
            if item["source"] as? String=="End of recording"{progress = .finished}
            if item["phase"] as? String=="interrupted"{progress = .stopped}
            add(item,time:t)
            limit=max(t,limit)
        }
        for check in Self.read(background,&side){
            guard let t=check["t"] as? Double else{continue}
            if sourceEpoch==0{sourceEpoch=t}
            checks.append((t-sourceEpoch,check["passed"] as? Bool==true))
        }
        if let file=Self.example,let last=try? file.appendingPathComponent("live.jsonl").resourceValues(forKeys:[.contentModificationDateKey]).contentModificationDate{
            let age=max(0,-last.timeIntervalSinceNow)
            if age>30 && progress == .running {progress = .unavailable}
            if progress == .running{newest=CACurrentMediaTime()-age}
        }
        if progress == .finished || progress == .stopped{updatePlayback()}
    }
    private func add(_ packet:Row,time:Double){
        let phase=packet["phase"] as? String ?? ""
        let heading:String
        var text=packet["detail"] as? String ?? ""
        if packet["kind"] as? String=="final",let phrase=packet["text"] as? String{
            rows.append(.init(t:time,label:"Heard",text:String(phrase.prefix(200)),phrase:true));return
        }
        if let w=packet["writer"] as? String{
            heading=switch w {case "reply":"Unsent reply";case "shorter":"Revised reply";case "summary":"Summary";default:"Writing"}
            text=packet["body"] as? String ?? w
        }else{
            switch phase{
            case "review":heading="Held for review";text="Nothing was sent or changed."
            case "results":
                guard packet["final"] as? Bool==true else{return}
                heading="Found";text=(packet["items"] as? [String])?.first ?? "No matches"
            case "document":heading="Reading";text=packet["name"] as? String ?? "Selected document"
            case "draft":
                guard packet["final"] as? Bool==true else{return}
                heading="Note";text=packet["body"] as? String ?? "Unsaved"
            case "complete":
                let us=(packet["elapsed_us"] as? NSNumber)?.doubleValue ?? 0
                heading="Finished";text += String(format:"   %.1f ms",us/1000)
            case "queued":heading="Handed to agent"
            case "status":heading="Status"
            case "failed","unavailable":heading="Check result"
            case "interrupted":heading="Stopped"
            case "model_used":heading="Model";text=packet["model"] as? String ?? ""
            case "report":heading="Report";text=packet["summary"] as? String ?? ""
            default:return
            }
        }
        rows.append(.init(t:time,label:heading,text:String(text.prefix(350)),phrase:false))
    }
    func receive(_ packet:Row){
        guard isVisible,mode == .session else{return}
        add(packet,time:CACurrentMediaTime()-start)
        if rows.count>250{rows.removeFirst(50);lastDrawn = -1}
    }
    @objc func scrub(){elapsed=seek.doubleValue;mode = .paused;voice?.pause();lastDrawn = -1;updatePlayback();tick()}
    @objc func tail(){
        if progress == .running{mode = .live}else{mode = .playing;elapsed=0}
        lastDrawn = -1;updatePlayback();tick();sync()
    }
    func pauseForPrivacy(){
        if mode == .playing || mode == .live {togglePlay()}
        voice?.stop()
        voice=nil
        updatePlayback()
    }
    func togglePlay(){
        if mode == .session{return}
        if mode == .paused{
            if elapsed>=limit{elapsed=0}
            mode = .playing;lastRefresh=CACurrentMediaTime();sync()
        }else{mode = .paused;voice?.pause()}
        updatePlayback();tick()
    }
    func toggleSound(){
        if let player=voice{player.stop();voice=nil}
        else if let base=Self.example{
            let compressed=base.appendingPathComponent("program.m4a")
            voice=try? AVAudioPlayer(contentsOf:FileManager.default.isReadableFile(atPath:compressed.path) ? compressed : base.appendingPathComponent("program.wav"))
            sync()
        }
        updatePlayback()
    }
    private func sync(){
        if mode == .session || mode == .paused{return}
        guard let player=voice else{return}
        player.currentTime=max(0,elapsed-soundOffset)
        player.play()
    }
    private func tick(){
        let now=CACurrentMediaTime()
        if mode != .session {scan()}
        let liveEdge=limit+min(4,max(0,now-newest))
        switch mode{
        case .session:elapsed=now-start;limit=elapsed
        case .live:
            elapsed=progress == .running ? liveEdge:limit
            if let p=voice,abs(p.currentTime-elapsed+soundOffset)>0.5{sync()}
            if progress != .running{mode = .paused;voice?.pause();updatePlayback()}
        case .playing:
            elapsed+=max(0,now-lastRefresh)
            if elapsed >= (progress == .running ? liveEdge:limit){
                if progress == .running {mode = .live}
                else{mode = .paused;voice?.pause();elapsed=limit}
                updatePlayback()
            }
        case .paused:break
        }
        lastRefresh=now
        func clockText(_ t:Double)->String{String(format:"%02d:%02d",Int(t)/60,Int(t)%60)}
        clock.stringValue=clockText(elapsed)+(mode == .session ? "":"   /   90:00")
        if mode == .session {state.stringValue="Live on this Mac   ·   Cleared when you close this window"}
        else{
            let modeText=progress == .unavailable ? "Offline":mode == .live ? "Live":progress == .stopped ? "Stopped":mode == .paused ? "Paused":"Replay"
            let done=checks.prefix(while:{$0.0<=elapsed})
            state.stringValue="\(modeText)    ·    Synthetic voice    ·    \(done.filter{$0.1}.count) of \(done.count) background checks"
        }
        seek.maxValue=max(1,mode == .live ? liveEdge:limit);seek.doubleValue=elapsed
        var l=0,r=rows.count
        while l<r{let mid=(l+r)/2;if rows[mid].t<=elapsed {l=mid+1}else{r=mid}}
        if l==lastDrawn{return}
        lastDrawn=l
        var phrase:String?,latest:Event?
        var previous=[Event]()
        for v in rows[..<l].reversed(){
            if v.phrase{if phrase==nil{phrase=v.text}}
            else if latest==nil{latest=v}
            if previous.count<4{previous.append(v)}
            if previous.count==4 && latest != nil && phrase != nil{break}
        }
        heard.stringValue=phrase ?? (mode == .session ? "Waiting for your next instruction.":"Waiting for speech.")
        task.stringValue=latest?.label ?? ""
        detail.stringValue=latest?.text ?? ""
        for (index,row) in lines.enumerated(){
            row.0.stringValue=index<previous.count ? clockText(previous[index].t):""
            row.1.stringValue=index<previous.count ? previous[index].label+"    "+previous[index].text.replacingOccurrences(of:"\n",with:" "):""
        }
    }
}
