import AppKit

class Glass:NSPanel {
    /// Pilot's own windows stay out of screenshots, so they never cover the app the
    /// model is reading. It can ask for a peek. To keep them in recordings:
    /// `defaults write com.circuitpaw.pilot PilotShowInCaptures -bool true`.
    static var shownInCaptures:Bool{UserDefaults.standard.bool(forKey:"PilotShowInCaptures")}
    override var canBecomeKey: Bool {false}
    override var canBecomeMain: Bool {false}
    init(clickThrough:Bool) {
        super.init(contentRect:.zero,styleMask:[.borderless,.nonactivatingPanel],backing:.buffered,defer:false)
        level = clickThrough ? .floating : .statusBar
        isOpaque=false
        backgroundColor = .clear
        if clickThrough{ignoresMouseEvents=true}
        hidesOnDeactivate=false
        hasShadow=false
        sharingType = Self.shownInCaptures ? .readOnly:.none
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
    var disc:NSColor? {didSet{needsDisplay=true}}
    override func updateTrackingAreas(){
        super.updateTrackingAreas()
        if let track{removeTrackingArea(track)}
        let a=NSTrackingArea(rect:bounds,options:[.activeAlways,.mouseEnteredAndExited,.inVisibleRect],owner:self)
        addTrackingArea(a);track=a
    }
    override func mouseEntered(with event:NSEvent){inside=true;needsDisplay=true}
    override func mouseExited(with event:NSEvent){inside=false;needsDisplay=true}
    override func draw(_ dirtyRect:NSRect){
        if let disc{
            (isHighlighted ? disc.withAlphaComponent(0.7):disc).setFill()
            NSBezierPath(ovalIn:bounds.insetBy(dx:inside ? 0:0.5,dy:inside ? 0:0.5)).fill()
        }else if filled || inside || isHighlighted {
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
/// Dragging moves the whole HUD. A press that never travels is a click.
class Grabbable:NSView {
    var dragState:((Bool)->Void)?
    var click:((CGPoint)->Void)?
    private var down:NSEvent?
    override var isFlipped:Bool{true}
    override var mouseDownCanMoveWindow:Bool{false}
    override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
    override func mouseDown(with event:NSEvent){down=event}
    override func mouseDragged(with event:NSEvent){
        guard let start=down,hypot(event.locationInWindow.x-start.locationInWindow.x,
                                   event.locationInWindow.y-start.locationInWindow.y)>3 else{return}
        down=nil
        dragState?(true)
        window?.performDrag(with:start)
        dragState?(false)
    }
    override func mouseUp(with event:NSEvent){
        guard down != nil else{return}
        down=nil
        click?(convert(event.locationInWindow,from:nil))
    }
    override func accessibilityRole()->NSAccessibility.Role?{.button}
    override func isAccessibilityElement()->Bool{true}
    override func accessibilityPerformPress()->Bool{click?(.init(x:bounds.midX,y:bounds.midY));return true}
}

/// The mark. Pale until the microphone is live, then blue.
final class Orb:Grabbable {
    static let size=CGSize(width:44,height:44)
    var makeMenu:(()->NSMenu)?
    var dropFolder:((URL)->Void)?
    private(set) var pip=Pip()
    var previewTime:Double?
    var payer=Payer() {didSet{if payer != oldValue{flutter()};tell();redraw()}}
    private var flutteredAt = -10.0
    private var live=false
    private var held=false
    private var mouth:CGFloat=0
    private var link:CADisplayLink?
    private var blinkTimer:Timer?
    private var awakeUntil=0.0
    private var eyeTracking:NSTrackingArea?
    private let frost=Frost(radius:21)
    init(){
        super.init(frame:CGRect(origin:.zero,size:Self.size))
        wantsLayer=true
        frost.frame=bounds.insetBy(dx:1,dy:1)
        frost.appearance=NSAppearance(named:.aqua)
        frost.face.paint={ [weak self] _ in self?.paintFace() }
        addSubview(frost)
        tint()
        tell()
        registerForDraggedTypes([.fileURL])
        relabel()
    }
    /// Every press belongs to the orb, not to the glass inside it.
    override func hitTest(_ point:NSPoint)->NSView?{
        bounds.contains(convert(point,from:superview)) ? self:nil
    }
    private func tint(){
        frost.tintColor=(live ? NSColor.pilotSky:NSColor.pilotPale).withAlphaComponent(live ? 0.7:0.6)
    }
    private func redraw(){frost.face.needsDisplay=true}
    private func tell(){
        toolTip="Click to talk. Right click for more. Drop a folder to search it."+(payer.known ? "\n"+payer.sentence:"")
        setAccessibilityValue(payer.known ? payer.sentence:nil)
    }
    required init?(coder:NSCoder){fatalError()}
    func show(live:Bool,held:Bool){
        guard live != self.live || held != self.held else{return}
        self.live=live;self.held=held
        if !live{mouth=0}
        relabel()
        tint()
        redraw()
    }
    private func relabel(){
        setAccessibilityLabel(held ? "Resume Pilot":live ? "Stop listening":"Start listening")
    }
    func react(_ mode:Expression,toward:CGPoint = .zero,force:Bool=false) {
        guard force || mode != pip.mode || pip.gaze != toward else {return}
        pip.mode=mode
        pip.gaze=toward
        pip.began=CACurrentMediaTime()
        pip.motion = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        // The kerchief flutters as a job reaches the model.
        if mode == .thinking && pip.motion{flutteredAt=CACurrentMediaTime()}
        animate(for:mode.duration)
    }
    /// One swing of the kerchief's point: the model or who pays just changed.
    private func flutter(){
        guard !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else{return}
        flutteredAt=CACurrentMediaTime()
        animate(for:1.1)
    }
    func meter(_ value:Float){
        mouth=max(CGFloat(max(0,min(1,value))),mouth*0.68)
        redraw()
    }
    private func animate(for duration:TimeInterval) {
        redraw()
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
        redraw()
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
        pip.gaze = .init(x:(p.x-22)/22,y:(p.y-22)/22)
        redraw()
    }
    override func mouseExited(with event:NSEvent) {
        if pip.mode == .ready {pip.gaze = .zero;redraw()}
    }
    override func menu(for event:NSEvent)->NSMenu?{makeMenu?()}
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
    override func draggingExited(_ sender:NSDraggingInfo?){react(held ? .paused:.ready)}
    override func performDragOperation(_ sender:NSDraggingInfo)->Bool{
        guard let dir=folder(sender),!held,let dropFolder else{return false}
        dropFolder(dir);return true
    }
    private func paintFace(){
        // The glass is inset a point, so draw in the orb's own coordinates.
        NSGraphicsContext.current?.cgContext.translateBy(x:-1,y:-1)
        // A thin wash, inside the rim so the glass edge still catches light.
        let disc=NSBezierPath(ovalIn:bounds.insetBy(dx:3,dy:3))
        (live ? NSColor.pilotSky:NSColor.pilotPale).withAlphaComponent(live ? 0.62:0.72).setFill();disc.fill()
        // A stopped Pilot is the one thing that asks for attention.
        if held || (live && mouth>0.04) {
            let ring=NSBezierPath(ovalIn:bounds.insetBy(dx:2.5,dy:2.5))
            ring.lineWidth=held ? 2.5:0.8+2.4*sqrt(mouth)
            (held ? NSColor.pilotRose:NSColor.white).setStroke();ring.stroke()
        }
        let now=previewTime ?? CACurrentMediaTime()
        let worn=payer
        // A kerchief needs a little neck, so the cat sits higher when she wears one.
        let face=worn.known ? CGRect(x:6,y:3,width:32,height:32):bounds.insetBy(dx:5,dy:5).offsetBy(dx:0,dy:0.5)
        let since=now-flutteredAt
        let sway=since>=0 && since<1.1 ? CGFloat(sin(since*13)*exp(-3.2*since))*4.5:0
        pip.draw(in:face,time:now,volume:live ? mouth:0,saturation:live ? 1:0.45,edge:true,
                 wear:worn.known ? {worn.drawKerchief(sway:sway)}:nil)
    }
}

/// One line and the way to stop.
final class StatePill:Grabbable {
    static let height:CGFloat=28
    static let widest:CGFloat=330
    var stop:(()->Void)?
    var type:(()->Void)?
    private(set) var text=""
    var payer=Payer()
    var focusShieldTint:NSColor? = nil
    private static let font=NSFont.systemFont(ofSize:13,weight:.semibold)
    private let dot=PilotButton("stop.fill","Stop")
    private let frost=Frost(radius:14,tint:NSColor.pilotInk.withAlphaComponent(0.55))
    init(){
        super.init(frame:CGRect(x:0,y:0,width:96,height:Self.height))
        wantsLayer=true
        dot.symbol("stop.fill","Stop",.pilotInk)
        dot.image=dot.image?.withSymbolConfiguration(.init(pointSize:7,weight:.bold))
        dot.disc = .pilotRose
        dot.fire={ [weak self] in self?.stop?() }
        frost.face.paint={ [weak self] area in self?.paintFace(area) }
        addSubview(frost)
        frost.face.addSubview(dot)
        click={ [weak self] _ in self?.type?() }
        toolTip="Click to type an instruction"
    }
    required init?(coder:NSCoder){fatalError()}
    static func width(for text:String,chip:CGFloat=0)->CGFloat{
        min(widest,max(72,ceil((text as NSString).size(withAttributes:[.font:font]).width)+14+8+18+5)+(chip>0 ? chip:0))
    }
    func show(_ line:String){
        text=line
        setFrameSize(.init(width:Self.width(for:line,chip:payer.chipWidth),height:Self.height))
        frost.frame=bounds
        dot.frame=CGRect(x:bounds.maxX-23,y:5,width:18,height:18)
        setAccessibilityLabel(line)
        toolTip="Click to type an instruction"+(payer.known ? "\n"+payer.sentence:"")
        setAccessibilityValue(payer.known ? payer.sentence:nil)
        frost.face.needsDisplay=true
    }
    override func hitTest(_ point:NSPoint)->NSView?{
        let here=convert(point,from:superview)
        guard bounds.contains(here) else{return nil}
        return dot.frame.contains(here) ? dot:self
    }
    private func paintFace(_ area:CGRect){
        // Enough ink to read over a white page, thin enough to stay glass.
        let shape=NSBezierPath(roundedRect:area.insetBy(dx:1,dy:1),xRadius:13,yRadius:13)
        NSColor.pilotInk.withAlphaComponent(0.42).setFill();shape.fill()
        if let shieldTint=focusShieldTint{
            shieldTint.withAlphaComponent(0.45).setStroke()
            shape.lineWidth=1.0
            shape.stroke()
        }
        let paragraph=NSMutableParagraphStyle()
        paragraph.lineBreakMode = .byTruncatingTail
        paragraph.alignment = .center
        let chip=payer.chipWidth
        payer.drawChip(in:CGRect(x:4,y:4,width:chip,height:20))
        let start:CGFloat=chip>0 ? chip+12:12
        (text as NSString).draw(in:CGRect(x:start,y:5.5,width:max(0,bounds.width-start-28),height:18),
            withAttributes:[.font:Self.font,.foregroundColor:NSColor.pilotText,.paragraphStyle:paragraph])
    }
}

/// The orb and the pill in one panel. It draws what it is told and holds no
/// state of its own about what Pilot is doing.
final class PilotHUD:NSView {
    static let size=CGSize(width:StatePill.widest+4,height:Orb.size.height+4+StatePill.height)
    let orb=Orb()
    let pill=StatePill()
    private(set) var focusShieldCompact=false
    var dragState:((Bool)->Void)? {didSet{orb.dragState=dragState;pill.dragState=dragState}}
    var pip:Pip{orb.pip}
    override var isFlipped:Bool{true}
    init(){
        super.init(frame:CGRect(origin:.zero,size:Self.size))
        wantsLayer=true
        orb.frame=CGRect(x:(Self.size.width-Orb.size.width)/2,y:0,width:Orb.size.width,height:Orb.size.height)
        addSubview(orb);addSubview(pill)
        show(.idle,mic:.off,slow:false)
    }
    required init?(coder:NSCoder){fatalError()}
    func show(_ presence:Presence,mic:Presence.Mic,slow:Bool,away:String?=nil){
        orb.show(live:mic == .listening,held:presence.held)
        line(presence.line(mic:mic,slow:slow,away:away))
    }
    /// The badge on the cat and the tag in the pill change together.
    func paid(_ payer:Payer){
        orb.payer=payer;pill.payer=payer
        line(pill.text)
    }
    private func line(_ words:String){
        pill.show(words)
        pill.setFrameOrigin(.init(x:((Self.size.width-pill.frame.width)/2).rounded(),y:Orb.size.height+4))
    }
    func react(_ mode:Expression,toward:CGPoint = .zero,force:Bool=false){orb.react(mode,toward:toward,force:force)}
    func meter(_ value:Float){orb.meter(value)}
    /// Instant Liquid Glass `.pilotSky` listening pulse on mid-speech barge-in (`UF-16`).
    func pulseBargeIn(_ badge:String = "Listening..."){
        orb.show(live:true,held:false)
        orb.react(.listening,force:true)
        line(badge)
    }
    /// Applies UF-24 Quiet Focus / Screen-Share Shield to the HUD using Pip's
    /// strict trans palette (`pilotViolet` when shielded, `pilotSky` when normal),
    /// keeping the instant-Stop dot unconditionally accessible.
    func applyFocusShield(mode:String,palette:String){
        let shielded=(mode == "focus_shielded" || mode == "screen_share_shielded")
        focusShieldCompact=shielded
        pill.focusShieldTint=shielded ? (palette == "pilotSky" ? .pilotSky:.pilotViolet):nil
        if mode == "screen_share_shielded"{
            line("Share Shield")
        }else if mode == "focus_shielded"{
            line("Focus Quiet")
        }else{
            pill.needsDisplay=true
        }
    }
    /// The orb grows in, then the line slides down under it.
    func appear(){
        let reduced=NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        layoutSubtreeIfNeeded()
        func enter(_ view:NSView,from transform:CATransform3D,after delay:Double,for duration:Double){
            guard let layer=view.layer else{return}
            let fade=CABasicAnimation(keyPath:"opacity")
            fade.fromValue=0;fade.toValue=1
            var parts=[fade]
            if !reduced{
                let move=CABasicAnimation(keyPath:"transform")
                move.fromValue=NSValue(caTransform3D:transform);move.toValue=NSValue(caTransform3D:CATransform3DIdentity)
                parts.append(move)
            }
            let group=CAAnimationGroup()
            group.animations=parts
            group.duration=duration
            group.beginTime=layer.convertTime(CACurrentMediaTime(),from:nil)+delay
            group.fillMode = .backwards
            group.timingFunction=CAMediaTimingFunction(name:.easeOut)
            layer.add(group,forKey:"appear")
        }
        // AppKit layers scale from a corner, so move the pivot to the middle.
        let x=Orb.size.width/2,y=Orb.size.height/2
        var small=CATransform3DMakeTranslation(x,y,0)
        small=CATransform3DScale(small,0.82,0.82,1)
        small=CATransform3DTranslate(small,-x,-y,0)
        enter(orb,from:small,after:0,for:0.16)
        enter(pill,from:CATransform3DMakeTranslation(0,-6,0),after:0.09,for:0.12)
    }
}

extension NSWindow {
    /// Pilot lives in the menu bar, so a window it opens would sit behind the
    /// app in use. Bring it to the screen under the pointer, in front, with the
    /// keyboard.
    func bringForward(){
        let pointer=NSEvent.mouseLocation
        if let here=NSScreen.screens.first(where:{NSMouseInRect(pointer,$0.frame,false)}),screen != here{
            setFrameOrigin(Placement.carry(frame.origin,size:frame.size,from:screen?.visibleFrame ?? here.visibleFrame,to:here.visibleFrame))
        }
        NSApp.activate(ignoringOtherApps:true)
        if isMiniaturized{deminiaturize(nil)}
        makeKeyAndOrderFront(nil)
        orderFrontRegardless()
    }
}

struct Placement {
    /// The same spot on another screen, kept as a share of the free room.
    static func carry(_ p:CGPoint,size:CGSize,from:CGRect,to:CGRect)->CGPoint{
        func share(_ offset:CGFloat,_ room:CGFloat)->CGFloat{room>0 ? offset/room:0.5}
        let x=to.minX+share(p.x-from.minX,from.width-size.width)*(to.width-size.width)
        let y=to.minY+share(p.y-from.minY,from.height-size.height)*(to.height-size.height)
        return clamp(CGPoint(x:x.rounded(),y:y.rounded()),size:size,in:to)
    }
    /// What she would call another screen, from the one she is on (y up).
    static func name(of other:CGRect,from here:CGRect)->String{
        let dx=other.midX-here.midX,dy=other.midY-here.midY
        if abs(dx)>=abs(dy){return dx<0 ? "left screen":"right screen"}
        return dy<0 ? "lower screen":"upper screen"
    }
    /// Two monitors on the same side are told apart by how far away they are.
    static func name(of other:CGRect,from here:CGRect,among all:[CGRect])->String{
        func away(_ r:CGRect)->CGFloat{hypot(r.midX-here.midX,r.midY-here.midY)}
        let plain=name(of:other,from:here)
        let nearer=all.filter{$0 != here && away($0)<away(other) && name(of:$0,from:here)==plain}.count
        return nearer==0 ? plain:nearer==1 ? "far \(plain)":"\(plain) \(nearer+1)"
    }
    static func clamp(_ p:CGPoint,size:CGSize,in rect:CGRect)->CGPoint{
        .init(x:max(rect.minX,min(p.x,rect.maxX-size.width)),y:max(rect.minY,min(p.y,rect.maxY-size.height)))
    }
    static func dodge(home:CGRect,visible:CGRect,avoid:CGRect,dragging:Bool)->CGPoint {
        if dragging{return home.origin}
        let safe=visible.insetBy(dx:12,dy:12)
        let area=avoid.insetBy(dx:-18,dy:-18)
        // Home may sit closer to an edge than a dodge would. Only a real
        // collision moves the orb off it.
        let homePoint=clamp(home.origin,size:home.size,in:visible)
        if !area.intersects(.init(origin:homePoint,size:home.size)){return homePoint}
        let picks=[CGPoint(x:home.minX,y:area.minY-home.height),CGPoint(x:home.minX,y:area.maxY),
                   CGPoint(x:area.minX-home.width,y:home.minY),CGPoint(x:area.maxX,y:home.minY),
                   CGPoint(x:safe.minX,y:safe.minY),CGPoint(x:safe.maxX-home.width,y:safe.maxY-home.height)]
        let candidates=picks.map{clamp($0,size:home.size,in:safe)}.filter{!area.intersects(CGRect(origin:$0,size:home.size).insetBy(dx:0.1,dy:0.1))}
        func cost(_ p:CGPoint)->CGFloat {hypot(p.x-home.minX,p.y-home.minY)}
        return candidates.min(by:{cost($0)<cost($1)}) ?? homePoint
    }
}
