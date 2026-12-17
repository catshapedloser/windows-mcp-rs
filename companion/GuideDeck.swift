import AppKit
import QuartzCore

/// One reusable mouse-transparent surface per occupied monitor. Drawing the
/// marks in the same transaction keeps tag replacement and target motion atomic.
@MainActor final class GuideSurface:NSView{
    override var isFlipped:Bool{true}
    override var isOpaque:Bool{false}
    var items=[GuideMark]()
    var area=CGRect.zero
    var painted=Set<UUID>()
    var previewTime:Double?
    override func hitTest(_ point:NSPoint)->NSView?{nil}
    override var wantsUpdateLayer:Bool{true}
    override func updateLayer(){}
    private let plane=CALayer()
    private let inkPlane=CALayer()
    private var inked=[UUID:CALayer]()
    private var frosted=[UUID:Frost]()
    override init(frame:NSRect){
        super.init(frame:frame)
        wantsLayer=true
        layer?.isOpaque=false
        // Words and ink stay above the glass plates, which are subviews.
        plane.zPosition=1;inkPlane.zPosition=2
        layer?.addSublayer(plane)
        layer?.addSublayer(inkPlane)
    }
    /// One layer group per drawing, kept while the mark lives so its animation
    /// is never restarted by a redraw of the other marks.
    private func syncInk(){
        let drawings=items.filter{$0.shape == .draw}
        let live=Set(drawings.map(\.key))
        for (key,group) in inked where !live.contains(key){group.removeFromSuperlayer();inked[key]=nil}
        guard !drawings.isEmpty,let layer else{return}
        let downward=layer.contentsAreFlipped()
        CATransaction.begin();CATransaction.setDisableActions(true)
        defer{CATransaction.commit()}
        inkPlane.frame=bounds
        for mark in drawings{
            let group=inked[mark.key] ?? {
                let made=Ink.layer(mark.ink,born:inkPlane.convertTime(mark.born,from:nil),flip:!downward,
                    animated:!NSWorkspace.shared.accessibilityDisplayShouldReduceMotion && previewTime==nil,thick:mark.scale)
                inkPlane.addSublayer(made);inked[mark.key]=made
                return made
            }()
            // The path is in screen points; place it for this surface and for
            // however far its window has moved since.
            let dx=mark.target.minX-mark.inkOrigin.x-area.minX
            let dy=mark.target.minY-mark.inkOrigin.y-area.minY
            group.position=CGPoint(x:dx,y:downward ? dy:bounds.height-dy)
        }
    }
    required init?(coder:NSCoder){fatalError()}
    /// AppKit defers draw(_:) for partially occluded panels. Commit the
    /// complete pixel buffer and the geometry in the same layer transaction.
    func commit(){
        let scale=window?.backingScaleFactor ?? 2
        let width=Int(bounds.width*scale),height=Int(bounds.height*scale)
        guard width>0,height>0,width<=16384,height<=16384,width*height<=32_000_000,
              let ctx=CGContext(data:nil,width:width,height:height,bitsPerComponent:8,bytesPerRow:0,
                  space:CGColorSpaceCreateDeviceRGB(),bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue) else{return}
        NSGraphicsContext.saveGraphicsState()
        ctx.translateBy(x:0,y:CGFloat(height))
        ctx.scaleBy(x:scale,y:-scale)
        NSGraphicsContext.current=NSGraphicsContext(cgContext:ctx,flipped:true)
        paint(ctx)
        NSGraphicsContext.restoreGraphicsState()
        guard let image=ctx.makeImage(),plane.superlayer != nil else{painted.removeAll();return}
        CATransaction.begin();CATransaction.setDisableActions(true)
        plane.frame=bounds
        plane.contentsScale=scale
        plane.contents=image
        syncPlates()
        CATransaction.commit()
        syncInk()
    }
    var committedFrame:CGImage?{
        guard let image=plane.contents,CFGetTypeID(image as CFTypeRef)==CGImage.typeID else{return nil}
        return (image as! CGImage)
    }
    func releaseFrame(){
        items.removeAll();painted.removeAll()
        CATransaction.begin();CATransaction.setDisableActions(true)
        inked.values.forEach{$0.removeFromSuperlayer()};inked.removeAll()
        plane.contents=nil
        frosted.values.forEach{$0.removeFromSuperview()};frosted.removeAll()
        CATransaction.commit()
    }
    /// A sheet of Liquid Glass under each bubble, moving with it.
    private func syncPlates(){
        let now=previewTime ?? CACurrentMediaTime()
        let reduced=NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        var live=Set<UUID>()
        for item in items{
            guard let plate=item.plate(time:now,reduced:reduced) else{continue}
            live.insert(item.key)
            let frost=frosted[item.key] ?? {
                let made=Frost(radius:plate.radius,tint:NSColor.pilotInk.withAlphaComponent(0.5))
                addSubview(made);frosted[item.key]=made
                return made
            }()
            frost.frame=plate.rect.offsetBy(dx:-area.minX,dy:-area.minY)
            frost.alphaValue=plate.alpha
        }
        for (key,frost) in frosted where !live.contains(key){frost.removeFromSuperview();frosted[key]=nil}
    }
    private func paint(_ ctx:CGContext){
        let now=previewTime ?? CACurrentMediaTime()
        let reduced=NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        ctx.clear(bounds)
        ctx.saveGState()
        defer{ctx.restoreGState()}
        ctx.translateBy(x:-area.minX,y:-area.minY)
        if let item=items.last(where:{$0.spotlight}){
            let mask=NSBezierPath(rect:area)
            mask.appendRoundedRect(item.target.insetBy(dx:-8,dy:-8),xRadius:8,yRadius:8)
            mask.windingRule = .evenOdd
            NSColor.black.withAlphaComponent(0.25).setFill();mask.fill()
        }
        for item in items{
            item.draw(time:now,reduced:reduced)
            painted.insert(item.key)
        }
    }
}

@MainActor final class GuideDeck:NSObject {
    private var panels=[Int:(Glass,GuideSurface)]()
    private(set) var marks=[GuideMark]()
    struct Outline:Equatable {
        let id:UUID,window:CGWindowID,pid:pid_t,frame:CGRect,ring:Bool
    }
    private(set) var outlines=[Outline]()
    var changed:(()->Void)?
    private func syncOutlines(_ painted:Set<UUID>){
        let next=marks.compactMap{mark -> Outline? in
            guard !mark.localPreview,painted.contains(mark.key),let control=mark.control,let window=mark.owner else{return nil}
            return .init(id:mark.key,window:window,pid:control.pid,frame:control.frame,ring:mark.shape == .circle)
        }
        if next != outlines {outlines=next;changed?()}
    }
    private var timer:Timer?
    private var validation:Task<Void,Never>?
    private var nextCheck:Double=0
    private func checkControls(_ now:Double) {
        guard validation==nil,now>=nextCheck else{return}
        let controls=marks.compactMap(\.control)
        guard !controls.isEmpty else{return}
        nextCheck=now+0.1
        validation=Task { [weak self] in
            let invalid=await Task.detached(priority:.utility){
                controls.filter{!$0.stillVisible()}
            }.value
            guard let self else{return}
            validation=nil
            let before=marks.count
            marks.removeAll{mark in
                invalid.contains{$0.id==mark.key && $0.frame==mark.target}
            }
            if marks.count != before {
                _=render(CACurrentMediaTime(),force:true)
                arm()
            }
        }
    }
    var avoid:()->[CGRect]={[]}
    var behind=false
    var includeInRecording=false{didSet{share()}}
    /// A phone is watching this screen.
    var watched=false{didSet{share()}}
    private var revealedUntil=0.0
    private var sharing:NSWindow.SharingType{
        includeInRecording || behind || watched || CACurrentMediaTime()<revealedUntil ? .readOnly:.none
    }
    private func share(){for (panel,_) in panels.values{panel.sharingType=sharing}}
    /// Lets a capture see the marks for a moment, so the model can check them.
    func reveal(for seconds:Double){
        revealedUntil=CACurrentMediaTime()+seconds
        share()
        DispatchQueue.main.asyncAfter(deadline:.now()+seconds+0.05){[weak self] in self?.share()}
    }
    /// Where the last batch landed, from the top left, and how long it takes to finish.
    private(set) var fresh:(box:CGRect,settle:Double)?
    var surfaces:[GuideSurface]{panels.values.compactMap{$0.0.isVisible ? $0.1:nil}}
    var safe:Bool{panels.values.allSatisfy{$0.0.ignoresMouseEvents && !$0.0.canBecomeKey && !$0.0.canBecomeMain && !$0.0.isKeyWindow}}
    private var lastAppTime:Double=0
    private var lastPosition:CGPoint?
    private var lastObstacles=[CGRect]()
    static func flip(_ rect:CGRect,_ height:CGFloat)->CGRect{
        CGRect(x:rect.minX,y:height-rect.maxY,width:rect.width,height:rect.height)
    }
    func setTarget(_ p:CGPoint?,now:Double=CACurrentMediaTime()){
        if let p{lastPosition=p;lastAppTime=now}
    }
    func clear(){
        timer?.invalidate();timer=nil
        marks.removeAll();lastPosition=nil;lastObstacles.removeAll()
        syncOutlines([])
        for (panel,surface) in panels.values{
            surface.releaseFrame()
            panel.orderOut(nil)
        }
    }
    /// Where a tagged bubble sits, top left origin, while it is still up.
    func box(of tag:String)->CGRect?{
        marks.first{$0.tag==tag && $0.until>CACurrentMediaTime() && !$0.box.isEmpty}?.box
    }
    /// Drops drawn marks but leaves what was just said.
    func clear(keeping tag:String){
        let count=marks.count
        marks.removeAll{$0.tag != tag}
        if marks.count != count{_=render(CACurrentMediaTime(),force:true);arm()}
    }
    enum Retention {case keep, dismiss}
    /// An annotation batch is a unit. Pin all its parts together. Give the
    /// pinned copy its own tag so later streamed answers cannot replace it.
    func removePreview(){
        let count=marks.count
        marks.removeAll{$0.tag=="pilot.aim"}
        if marks.count != count{_=render(CACurrentMediaTime(),force:true);arm()}
    }
    func lastGroup(_ action:Retention)->Bool {
        let now=CACurrentMediaTime()
        guard let stamp=marks.last(where:{$0.until>now && $0.tag != "pilot.aim"})?.born else{return false}
        let old=marks
        switch action{
        case .keep:
            for i in marks.indices where marks[i].born==stamp{
                marks[i].until = .infinity
                marks[i].tag="kept."+marks[i].key.uuidString
            }
        case .dismiss:
            marks.removeAll{$0.born==stamp}
        }
        let expected=Set(marks.filter{$0.born==stamp}.map(\.key))
        let drawn=render(now,force:true)
        guard safe,expected.isSubset(of:drawn) else{
            marks=old;_=render(now,force:true);arm();return false
        }
        arm()
        return true
    }
    func changeDisplays(){
        clear()
        for (panel,_) in panels.values{panel.close()}
        panels.removeAll()
    }
    func apply(_ incoming:[[String:Any]],home:CGPoint)->Int?{
        guard !incoming.isEmpty,incoming.count<=64 else{return nil}
        let now=CACurrentMediaTime()
        let source=(now-lastAppTime)<3.5 ? lastPosition ?? home:home
        var next=marks.filter{$0.until>now}
        var ids=Set<UUID>()
        for spec in incoming{
            if spec["shape"] as? String=="clear" {
                if let tag=spec["clear_tag"] as? String,!tag.isEmpty{next.removeAll{$0.tag==tag}}
                else {next.removeAll()}
                continue
            }
            guard var mark=GuideMark(spec,home:source,now:now)else{return nil}
            if mark.tag=="pilot.reply",let prior=next.first(where:{$0.tag==mark.tag}){
                mark.born=prior.born
            }
            if !mark.tag.isEmpty,spec["replace_tag"] as? Bool==true{next.removeAll{$0.tag==mark.tag}}
            next.append(mark)
            ids.insert(mark.key)
        }
        guard next.count<=32,ids.isSubset(of:Set(next.map(\.key))) else{return nil}
        let old=marks
        marks=next
        let drawn=render(now,force:true)
        guard ids.isSubset(of:drawn),safe else{
            marks=old
            _=render(now,force:true)
            return nil
        }
        var box=CGRect.null,settle=0.35
        for mark in marks where ids.contains(mark.key){
            box=box.union(mark.target)
            if !mark.box.isEmpty{box=box.union(mark.box)}
            if mark.shape == .arrow{box=box.union(.init(origin:mark.start,size:.init(width:1,height:1)))}
            if !mark.ink.isEmpty{settle=max(settle,Ink.seconds(mark.ink)+0.35)}
        }
        fresh=box.isNull ? nil:(box,settle)
        arm()
        return ids.count
    }
    private func arm(){
        guard !marks.isEmpty else{clear();return}
        timer?.invalidate()
        let now=CACurrentMediaTime()
        let animation=marks.contains{now-$0.born<0.28 || $0.until-now<0.22}
        // A permanent, stationary mark has no work to do between updates.
        if !animation && marks.allSatisfy({!$0.tracking && $0.until.isInfinite}){timer=nil;return}
        let refresh=animation ? max(60,min(120,panels.values.compactMap{$0.0.screen?.maximumFramesPerSecond}.max() ?? 60)):60
        let delay=animation ? 1.0/Double(refresh):marks.contains(where:\.tracking) ? 1.0/30:0.10
        let tick=Timer(timeInterval:delay,target:self,selector:#selector(update),userInfo:nil,repeats:false)
        timer=tick
        RunLoop.main.add(tick,forMode:.common)
    }
    @objc private func update(){
        let now=CACurrentMediaTime()
        let count=marks.count
        var dirty=false
        for i in marks.indices.reversed(){
            let r=marks[i].target
            if marks[i].until<=now || !marks[i].follow(){
                marks.remove(at:i)
                continue
            }
            if marks[i].target != r {dirty=true}
        }
        checkControls(now)
        _=render(now,force:dirty || count != marks.count)
        arm()
    }
    private func render(_ now:Double,force:Bool)->Set<UUID>{
        var painted=Set<UUID>()
        guard !marks.isEmpty,let primary=NSScreen.screens.first else{clear();return painted}
        let h=primary.frame.maxY
        var protected=avoid().map{Self.flip($0,h)}
        let mouse=NSEvent.mouseLocation
        // Quantize motion so a user typing or moving the mouse nearby doesn't
        // continuously reflow the scene.
        let cursor=CGRect(x:mouse.x-16,y:h-mouse.y-16,width:32,height:32)
        if marks.contains(where:{$0.box.intersects(cursor)}){protected.append(cursor)}
        else if lastObstacles.count>protected.count,let previous=lastObstacles.last,previous.insetBy(dx:-30,dy:-30).intersects(cursor){protected.append(previous)}
        let animating=marks.contains{now-$0.born<0.30 || $0.until-now<0.22}
        if !force && protected==lastObstacles && !animating{return painted}
        lastObstacles=protected
        var occupied=protected+marks.map(\.target)
        var byDisplay=[Int:[GuideMark]]()
        let list=NSScreen.screens
        for i in marks.indices {
            let t=marks[i].target
            let center=CGPoint(x:t.midX,y:t.midY)
            guard let index=list.firstIndex(where:{Self.flip($0.frame,h).contains(center)}) else{continue}
            let safe=Self.flip(list[index].visibleFrame,h).insetBy(dx:10,dy:10)
            marks[i].place(in:safe,avoid:occupied)
            if !marks[i].box.isEmpty{occupied.append(marks[i].box)}
            byDisplay[index,default:[]].append(marks[i])
        }
        for (i,pair) in panels where byDisplay[i]==nil{
            pair.1.releaseFrame()
            pair.0.orderOut(nil)
        }
        for (i,group) in byDisplay{
            let bounds=Self.flip(list[i].frame,h)
            let full=group.contains{$0.spotlight}
            let dirty=group.reduce(CGRect.null){ result, mark in
                var r=result.union(mark.target)
                if !mark.box.isEmpty{r=r.union(mark.box)}
                if mark.shape == .arrow {r=r.union(.init(origin:mark.start,size:.init(width:1,height:1)))}
                return r
            }
            // Thicker lines on big screens reach further out of their boxes.
            let margin=22*(group.map(\.scale).max() ?? 1)
            let area=full ? bounds:dirty.insetBy(dx:-margin,dy:-margin).integral.intersection(bounds)
            guard !area.isNull,!area.isEmpty else{continue}
            if panels[i]==nil{
                let panel=Glass(clickThrough:true)
                // Above open menus, so a mark can sit on a menu item. The panel
                // ignores the mouse, so nothing underneath is blocked.
                if !behind{panel.level = .init(rawValue:Int(CGWindowLevelForKey(.popUpMenuWindow))+1)}
                panel.sharingType=sharing
                let surface=GuideSurface(frame:.zero)
                panel.contentView=surface;panels[i]=(panel,surface)
            }
            guard let (panel,surface)=panels[i] else{continue}
            surface.area=area;surface.items=group;surface.painted.removeAll(keepingCapacity:true)
            let frame=Self.flip(area,h)
            if panel.frame != frame{panel.setFrame(frame,display:false)}
            surface.frame=CGRect(origin:.zero,size:frame.size)
            if !panel.isVisible {
                #if PILOT_SESSION_PROOF
                SessionProof.shared.show(panel)
                #else
                if behind{panel.orderBack(nil)}else{panel.orderFrontRegardless()}
                #endif
            }
            surface.commit()
            panel.displayIfNeeded()
            CATransaction.flush()
            if behind && (!panel.isVisible || surface.painted.isEmpty) {
                fputs("test guide visible=\(panel.isVisible) paint=\(surface.painted.count) size=\(surface.frame.size)\n",stderr)
            }
            if panel.isVisible{painted.formUnion(surface.painted)}
        }
        syncOutlines(painted)
        return painted
    }
}
