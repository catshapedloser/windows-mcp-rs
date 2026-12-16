import AppKit

class Glass:NSPanel {
    override var canBecomeKey: Bool {false}
    override var canBecomeMain: Bool {false}
    init(clickThrough:Bool) {
        super.init(contentRect:.zero,styleMask:[.borderless,.nonactivatingPanel],backing:.buffered,defer:false)
        level = clickThrough ? .floating : .statusBar
        isOpaque=false
        backgroundColor = .clear
        ignoresMouseEvents=clickThrough
        hidesOnDeactivate=false
        hasShadow=false
        sharingType = .none
        becomesKeyOnlyIfNeeded=true
        isReleasedWhenClosed=false
        collectionBehavior=[.canJoinAllSpaces,.fullScreenAuxiliary,.ignoresCycle,.stationary]
    }
}

final class PilotButton:NSButton {
    override var acceptsFirstResponder:Bool{false}
    override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
    var fire:(()->Void)?
    private var track:NSTrackingArea?
    private var inside=false
    var filled=false {didSet{needsDisplay=true}}
    override func updateTrackingAreas(){
        super.updateTrackingAreas()
        if let track{removeTrackingArea(track)}
        let a=NSTrackingArea(rect:bounds,options:[.activeAlways,.mouseEnteredAndExited,.inVisibleRect],owner:self)
        addTrackingArea(a);track=a
    }
    override func mouseEntered(with event:NSEvent){inside=true;needsDisplay=true}
    override func mouseExited(with event:NSEvent){inside=false;needsDisplay=true}
    override func draw(_ dirtyRect:NSRect){
        if filled || inside || isHighlighted {
            let width=min(bounds.width-2,bounds.height-3) - (isHighlighted ? 3:0)
            let circle=NSBezierPath(ovalIn:.init(x:bounds.midX-width/2,y:bounds.midY-width/2,width:width,height:width))
            let tint=filled ? NSColor.pilotSky:NSColor.pilotViolet
            tint.withAlphaComponent(isHighlighted ? 0.34:filled ? 0.18:0.13).setFill()
            circle.fill()
            if filled{tint.withAlphaComponent(0.33).setStroke();circle.lineWidth=0.8;circle.stroke()}
        }
        super.draw(dirtyRect)
    }
    init(_ name:String,_ description:String){
        super.init(frame:.zero)
        title=""
        isBordered=false
        setButtonType(.momentaryChange)
        imagePosition = .imageOnly
        target=self
        action=#selector(hit)
        symbol(name,description)
    }
    required init?(coder:NSCoder){fatalError()}
    func symbol(_ name:String,_ label:String,_ tint:NSColor = .pilotText) {
        image=NSImage(systemSymbolName:name,accessibilityDescription:label)?.withSymbolConfiguration(.init(pointSize:14,weight:.medium))
        contentTintColor=tint
        toolTip=label
        setAccessibilityLabel(label)
    }
    @objc private func hit(){fire?()}
}
private func drawText(_ s:String,_ x:CGFloat,_ y:CGFloat,_ w:CGFloat,_ font:NSFont,_ c:NSColor) {
    let paragraph=NSMutableParagraphStyle()
    paragraph.lineBreakMode = .byTruncatingTail
    (s as NSString).draw(in:CGRect(x:x,y:y,width:w,height:22),withAttributes:[.font:font,.foregroundColor:c,.paragraphStyle:paragraph])
}

final class SteeringPill:NSView {
    static let size=CGSize(width:336,height:58)
    let mic=PilotButton("mic","Start listening")
    let key=PilotButton("keyboard","Type an instruction")
    let pause=PilotButton("pause","Pause")
    let stop=PilotButton("stop.fill","Stop")
    var openModels:(()->Void)?
    var dragState:((Bool)->Void)?
    var dropFolder:((URL)->Void)?
    var cloud=false {didSet{needsDisplay=true}}
    var status="Ready" {didSet{needsDisplay=true}}
    var note="On this Mac" {didSet{needsDisplay=true}}
    var isListening=false {didSet{
        mic.filled=isListening
        mic.symbol(isListening ? "mic.fill":"mic",isListening ? "Stop listening":"Start listening",isListening ? .pilotSky:.pilotText)
        needsDisplay=true
    }}
    var stopped=false {didSet{
        pause.symbol(stopped ? "play.fill":"pause", stopped ? "Resume":"Pause",stopped ? .pilotSky:.pilotText)
        needsDisplay=true
    }}
    var pip=Pip()
    var previewTime:Double?
    private var link:CADisplayLink?
    private var blinkTimer:Timer?
    private var awakeUntil=0.0
    private var mouth:CGFloat=0
    private var eyeTracking:NSTrackingArea?
    func react(_ mode:Expression, toward:CGPoint = .zero, force:Bool=false) {
        guard force || mode != pip.mode || pip.gaze != toward else {return}
        pip.mode=mode
        pip.gaze=toward
        pip.began=CACurrentMediaTime()
        pip.motion = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        animate(for:mode.duration)
    }
    private func animate(for duration:TimeInterval) {
        needsDisplay=true
        guard window?.isVisible == true,pip.motion else{return}
        awakeUntil=max(awakeUntil,CACurrentMediaTime()+duration)
        if link==nil {
            let next=displayLink(target:self,selector:#selector(tick))
            next.preferredFrameRateRange=CAFrameRateRange(minimum:30,maximum:120,preferred:120)
            next.add(to:.main,forMode:.common)
            link=next
        }
    }
    @objc private func tick(){
        setNeedsDisplay(.init(x:1,y:0,width:61,height:58))
        if CACurrentMediaTime()>=awakeUntil || window?.isVisible != true {
            link?.invalidate();link=nil
        }
    }
    override func viewDidMoveToWindow(){
        super.viewDidMoveToWindow()
        link?.invalidate();link=nil
        blinkTimer?.invalidate();blinkTimer=nil
        guard window != nil else{return}
        let timer=Timer.scheduledTimer(withTimeInterval:4.68,repeats:true){[weak self] _ in
            MainActor.assumeIsolated {
                guard let self,self.window?.isVisible==true,self.pip.mode == .ready,self.pip.motion else{return}
                self.pip.blink=CACurrentMediaTime()
                self.animate(for:0.17)
            }
        }
        timer.tolerance=0.8
        blinkTimer=timer
    }
    override func updateTrackingAreas(){
        super.updateTrackingAreas()
        if let eyeTracking{removeTrackingArea(eyeTracking)}
        let area=NSTrackingArea(rect:bounds,options:[.activeAlways,.mouseMoved,.mouseEnteredAndExited],owner:self)
        addTrackingArea(area)
        eyeTracking=area
    }
    override func mouseMoved(with event:NSEvent){
        guard pip.mode == .ready,pip.motion else{return}
        let p=convert(event.locationInWindow,from:nil)
        pip.gaze = .init(x:(p.x-31)/22,y:(p.y-29)/21)
        setNeedsDisplay(.init(x:7,y:3,width:51,height:52))
    }
    override func mouseExited(with event:NSEvent) {
        if pip.mode == .ready {pip.gaze = .zero;needsDisplay=true}
    }
    var levels=Array(repeating:CGFloat(0),count:9)
    override var isFlipped:Bool{true}
    override var mouseDownCanMoveWindow:Bool{false}
    override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
    init(){
        super.init(frame:CGRect(origin:.zero,size:Self.size))
        for (i,button) in [mic,key,pause,stop].enumerated(){
            button.frame=CGRect(x:200+i*31,y:12,width:31,height:34)
            addSubview(button)
        }
        stop.symbol("stop.fill","Stop",.pilotRose)
        toolTip="Drag to move Pilot. Drop a folder to search it."
        registerForDraggedTypes([.fileURL])
    }
    required init?(coder:NSCoder){fatalError()}
    private func folder(_ sender:NSDraggingInfo)->URL?{
        let list=sender.draggingPasteboard.readObjects(forClasses:[NSURL.self],options:[.urlReadingFileURLsOnly:true])
        guard list?.count==1,let url=list?.first as? URL,(try? url.resourceValues(forKeys:[.isDirectoryKey]).isDirectory)==true else{return nil}
        return url
    }
    override func draggingEntered(_ sender:NSDraggingInfo)->NSDragOperation{
        guard folder(sender) != nil else{return []}
        react(.carrying)
        return .copy
    }
    override func draggingExited(_ sender:NSDraggingInfo?){react(stopped ? .paused:.ready)}
    override func performDragOperation(_ sender:NSDraggingInfo)->Bool{
        guard let dir=folder(sender),!stopped,let dropFolder else{return false}
        dropFolder(dir);return true
    }
    override func mouseDown(with event:NSEvent){
        if convert(event.locationInWindow,from:nil).x<54,let openModels{
            react(.pouncing,force:true);openModels();return
        }
        let prior=pip.mode
        react(.carrying)
        dragState?(true)
        window?.performDrag(with:event)
        dragState?(false)
        if pip.mode == .carrying {react(prior)}
    }
    func meter(_ value:Float) {
        levels.removeFirst()
        levels.append(CGFloat(max(0,min(1,value))))
        mouth=max(levels.last ?? 0,mouth*0.68)
        needsDisplay=true
    }
    override func draw(_ dirtyRect:NSRect) {
        let now=previewTime ?? CACurrentMediaTime()
        let r=bounds.insetBy(dx:1,dy:2)
        let base=NSBezierPath(roundedRect:r,xRadius:27,yRadius:27)
        NSColor.pilotInk.setFill();base.fill()
        NSColor.pilotViolet.withAlphaComponent(0.35).setStroke();base.lineWidth=0.8;base.stroke()
        let bay=NSBezierPath(roundedRect:.init(x:197,y:8,width:131,height:42),xRadius:21,yRadius:21)
        NSColor.pilotText.withAlphaComponent(0.046).setFill();bay.fill()
        let seat=NSBezierPath(ovalIn:.init(x:7,y:7,width:44,height:44))
        NSColor.pilotBase.setFill();seat.fill()
        let line=NSBezierPath()
        line.appendArc(withCenter:.init(x:29,y:29),radius:21.7,startAngle:128,endAngle:246)
        let shade:NSColor=switch pip.mode{case .listening,.following,.reading:.pilotSky;case .thinking,.puzzled:.pilotViolet;case .done,.pouncing,.carrying,.paused:.pilotRose;case .ready:.pilotViolet}
        line.lineWidth=1.5;line.lineCapStyle = .round
        shade.withAlphaComponent(pip.mode == .ready ? 0.35:0.9).setStroke();line.stroke()
        pip.draw(in:.init(x:7.5,y:6,width:46,height:46),time:now,volume:isListening ? mouth:0)
        if isListening {
            for i in 0..<9 {
                (i<3 ? NSColor.pilotSky:i<6 ? NSColor.pilotViolet:NSColor.pilotRose).setFill()
                let h=1.5+5.5*sqrt(levels[i])
                NSBezierPath(roundedRect:.init(x:203+CGFloat(i)*2.9,y:44-h/2,width:1.75,height:h),xRadius:0.8,yRadius:0.8).fill()
            }
        }
        if cloud{
            NSColor.pilotViolet.setFill()
            NSBezierPath(ovalIn:.init(x:178,y:17,width:6,height:6)).fill()
        }
        drawText(status,60,11,cloud ? 114:131,.systemFont(ofSize:14,weight:.semibold),.pilotText)
        drawText(note,60,30,126,.systemFont(ofSize:11.5,weight:.regular),.pilotSecondary)
    }
}

struct Placement {
    static func clamp(_ p:CGPoint,size:CGSize,in rect:CGRect)->CGPoint{
        .init(x:max(rect.minX,min(p.x,rect.maxX-size.width)),y:max(rect.minY,min(p.y,rect.maxY-size.height)))
    }
    static func dodge(home:CGRect,visible:CGRect,avoid:CGRect,dragging:Bool)->CGPoint {
        if dragging{return home.origin}
        let safe=visible.insetBy(dx:12,dy:12)
        let area=avoid.insetBy(dx:-18,dy:-18)
        let homePoint=clamp(home.origin,size:home.size,in:safe)
        if !area.intersects(.init(origin:homePoint,size:home.size)){return homePoint}
        let picks=[CGPoint(x:home.minX,y:area.minY-home.height),CGPoint(x:home.minX,y:area.maxY),
                   CGPoint(x:area.minX-home.width,y:home.minY),CGPoint(x:area.maxX,y:home.minY),
                   CGPoint(x:safe.minX,y:safe.minY),CGPoint(x:safe.maxX-home.width,y:safe.maxY-home.height)]
        let candidates=picks.map{clamp($0,size:home.size,in:safe)}.filter{!area.intersects(CGRect(origin:$0,size:home.size).insetBy(dx:0.1,dy:0.1))}
        func cost(_ p:CGPoint)->CGFloat {hypot(p.x-home.minX,p.y-home.minY)}
        return candidates.min(by:{cost($0)<cost($1)}) ?? homePoint
    }
}

final class EntryPanel:NSPanel,NSTextFieldDelegate{
    let editor=NSTextField()
    var submit:((String)->Void)?
    var changed:((String)->Void)?
    var hidden:(()->Void)?
    override func orderOut(_ sender:Any?){
        hidden?()
        super.orderOut(sender)
    }
    var anchoredAbove=false
    override var canBecomeKey:Bool{true}
    override var canBecomeMain:Bool{false}
    init(){
        super.init(contentRect:CGRect(x:0,y:0,width:334,height:42),styleMask:[.borderless,.nonactivatingPanel],backing:.buffered,defer:false)
        isOpaque=false;backgroundColor = .clear;level = .statusBar;isReleasedWhenClosed=false
        collectionBehavior=[.canJoinAllSpaces,.fullScreenAuxiliary]
        contentView?.wantsLayer=true
        contentView?.layer?.backgroundColor=NSColor.pilotInk.cgColor
        contentView?.layer?.cornerRadius=16
        editor.frame=NSRect(x:14,y:10,width:306,height:22)
        editor.isBordered=false;editor.drawsBackground=false
        editor.textColor = .pilotText;editor.font = .systemFont(ofSize:14)
        editor.focusRingType = .none
        editor.lineBreakMode = .byWordWrapping
        editor.cell?.wraps=true;editor.cell?.isScrollable=false
        editor.maximumNumberOfLines=7
        editor.setAccessibilityLabel("Tell Pilot what to do")
        editor.placeholderAttributedString=NSAttributedString(string:"Tell Pilot what to do",attributes:[.foregroundColor:NSColor.pilotSecondary])
        editor.target=self;editor.action=#selector(send)
        editor.delegate=self
        contentView?.addSubview(editor)
    }
    func controlTextDidChange(_ notification:Notification){
        fit()
        changed?(editor.stringValue)
    }
    func fit(){
        let value=editor.stringValue
        let line=NSAttributedString(string:value.isEmpty ? " ":value,attributes:[.font:editor.font ?? NSFont.systemFont(ofSize:14)])
        let size=line.boundingRect(with:NSSize(width:298,height:240),options:[.usesLineFragmentOrigin,.usesFontLeading])
        let height=min(139,max(22,ceil(size.height)+4))
        let box=frame,dy=height+20-box.height
        if abs(dy)>0.25{
            var next=box
            next.size.height=height+20
            if !anchoredAbove{next.origin.y-=dy}
            if let area=screen?.visibleFrame{next.origin=Placement.clamp(next.origin,size:next.size,in:area)}
            setFrame(next,display:false)
            editor.frame=NSRect(x:14,y:10,width:306,height:height)
            if let view=editor.currentEditor() as? NSTextView{
                view.enclosingScrollView?.frame=editor.frame
                view.scrollRangeToVisible(view.selectedRange())
            }
            displayIfNeeded()
        }
    }
    @objc func send(){
        let s=editor.stringValue
        editor.stringValue="";orderOut(nil);fit()
        if !s.isEmpty{submit?(s)}
    }
    func control(_ control:NSControl,textView:NSTextView,doCommandBy cmd:Selector)->Bool{
        if cmd == #selector(cancelOperation(_:)){orderOut(nil);return true}
        if cmd == #selector(insertNewline(_:)),NSApp.currentEvent?.modifierFlags.contains(.shift) != true,!textView.hasMarkedText(){
            editor.stringValue=textView.string;send();return true
        }
        return false
    }
    override func performKeyEquivalent(with event:NSEvent)->Bool{
        if event.modifierFlags.intersection([.command,.control,.option,.shift]) == .command,
           let text=editor.currentEditor() as? NSTextView {
            switch event.charactersIgnoringModifiers?.lowercased(){
            case "a":text.selectAll(nil)
            case "c":text.copy(nil)
            case "v":text.pasteAsPlainText(nil)
            case "x":text.cut(nil)
            case "z":text.undoManager?.undo()
            default:return super.performKeyEquivalent(with:event)
            }
            return true
        }
        return super.performKeyEquivalent(with:event)
    }
    override func resignKey(){super.resignKey();orderOut(nil)}
}
