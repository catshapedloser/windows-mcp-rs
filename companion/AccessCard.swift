import AppKit

/// A real file drag. The receiving pane decides whether to accept the app.
/// No clipboard, UI scripting, or modification of system consent records.
@MainActor final class AppBadge:NSView,NSDraggingSource{
    override var isFlipped:Bool{true}
    override var mouseDownCanMoveWindow:Bool{false}
    private var origin:CGPoint?
    private var dragging=false
    var appURL=Bundle.main.bundleURL{didSet{needsDisplay=true;setAccessibilityLabel("Drag "+name)}}
    var name:String{helper ? "PilotCore":appURL.deletingPathExtension().lastPathComponent}
    var helper=false{didSet{needsDisplay=true;setAccessibilityLabel("Drag "+name)}}
    var callback:(()->Void)?
    var payload:URL{
        let url=appURL
        guard helper else{return url}
        return url.appendingPathComponent("Contents/MacOS/PilotCore")
    }
    private var icon:NSImage{NSWorkspace.shared.icon(forFile:appURL.path)}
    func item()->NSDraggingItem{
        let item=NSDraggingItem(pasteboardWriter:payload as NSURL)
        item.setDraggingFrame(NSRect(x:12,y:8,width:60,height:60),contents:icon)
        return item
    }
    override func resetCursorRects(){addCursorRect(bounds,cursor:.openHand)}
    override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
    override func mouseDown(with event:NSEvent){origin=convert(event.locationInWindow,from:nil)}
    override func mouseUp(with event:NSEvent){origin=nil}
    override func mouseDragged(with event:NSEvent){
        guard let start=origin,!dragging else{return}
        let p=convert(event.locationInWindow,from:nil)
        guard hypot(start.x-p.x,start.y-p.y)>3 else{return}
        origin=nil;dragging=true;needsDisplay=true
        let s=beginDraggingSession(with:[item()],event:event,source:self)
        s.animatesToStartingPositionsOnCancelOrFail=true
    }
    func draggingSession(_ session:NSDraggingSession,sourceOperationMaskFor context:NSDraggingContext)->NSDragOperation{
        context == .outsideApplication ? [.copy,.link,.generic]:[]
    }
    func draggingSession(_ session:NSDraggingSession,endedAt point:NSPoint,operation:NSDragOperation){
        dragging=false;needsDisplay=true;callback?()
    }
    override func draw(_ rect:NSRect){
        let pill=NSBezierPath(roundedRect:bounds.insetBy(dx:1,dy:1),xRadius:15,yRadius:15)
        NSColor.pilotBase.setFill();pill.fill()
        (dragging ? NSColor.pilotRose:NSColor.pilotSky).withAlphaComponent(0.55).setStroke()
        pill.lineWidth=1.3;pill.setLineDash([5,4],count:2,phase:0);pill.stroke()
        icon.draw(in:.init(x:12,y:8,width:60,height:60),from:.zero,operation:.sourceOver,fraction:dragging ? 0.4:1,respectFlipped:true,hints:nil)
        (name as NSString).draw(at:.init(x:86,y:15),withAttributes:[.font:NSFont.systemFont(ofSize:16,weight:.semibold),.foregroundColor:NSColor.pilotText])
        ("Drag me into the list" as NSString).draw(at:.init(x:86,y:41),withAttributes:[.font:NSFont.systemFont(ofSize:13,weight:.medium),.foregroundColor:NSColor.pilotSky])
    }
}

/// This panel stays next to System Settings without taking keyboard focus.
/// The file URL is carried by a drag session. No clipboard write is needed.
@MainActor final class AccessCard:NSPanel{
    final class Face:NSView {
        override var isFlipped:Bool{true}
        override var mouseDownCanMoveWindow:Bool{true}
        override func mouseDown(with event:NSEvent){
            (window as? AccessCard)?.userMoved=true
            window?.performDrag(with:event)
        }
    }
    let badge=AppBadge(frame:NSRect(x:12,y:43,width:278,height:76))
    let face=Face(frame:NSRect(x:0,y:0,width:302,height:173))
    private let heading=NSTextField(labelWithString:"")
    private let note=NSTextField(wrappingLabelWithString:"")
    var onDismiss:(()->Void)?
    private var preferredFrame:CGRect?
    private var userMoved=false
    override var canBecomeKey:Bool{false}
    override var canBecomeMain:Bool{false}
    private var revision=UUID()
    init(){
        super.init(contentRect:face.frame,styleMask:[.borderless,.nonactivatingPanel],backing:.buffered,defer:false)
        hasShadow=true;isOpaque=false;backgroundColor = .clear;isReleasedWhenClosed=false
        hidesOnDeactivate=false;becomesKeyOnlyIfNeeded=true;level = .floating
        isMovableByWindowBackground=true;worksWhenModal=true
        collectionBehavior=[.moveToActiveSpace,.fullScreenAuxiliary,.transient,.ignoresCycle]
        title="Pilot privacy setup"
        face.wantsLayer=true
        face.layer?.backgroundColor=NSColor.pilotInk.cgColor
        face.layer?.cornerRadius=19
        face.layer?.borderColor=NSColor.pilotViolet.withAlphaComponent(0.42).cgColor
        face.layer?.borderWidth=1
        contentView=face
        let grip=NSImageView(frame:NSRect(x:14,y:13,width:20,height:18))
        grip.image=NSImage(systemSymbolName:"hand.draw",accessibilityDescription:"Move this panel")
        grip.contentTintColor = .pilotViolet
        face.addSubview(grip)
        heading.font = .systemFont(ofSize:14,weight:.semibold);heading.textColor = .pilotText
        heading.frame=NSRect(x:42,y:12,width:215,height:22);face.addSubview(heading)
        let close=NSButton(image:NSImage(systemSymbolName:"xmark.circle.fill",accessibilityDescription:"Close")!,target:self,action:#selector(dismissCard))
        close.isBordered=false;close.contentTintColor = .pilotSecondary;close.frame=NSRect(x:258,y:5,width:34,height:34)
        close.setAccessibilityLabel("Close privacy setup")
        face.addSubview(close)
        badge.setAccessibilityElement(true)
        badge.setAccessibilityHelp("Drag this app onto the list in System Settings.")
        face.addSubview(badge)
        note.frame=NSRect(x:20,y:127,width:180,height:38);note.font = .systemFont(ofSize:12)
        note.textColor = .pilotSecondary;note.stringValue="After you drop it, turn on its switch."
        face.addSubview(note)
        let open=NSButton(title:"Finder",target:self,action:#selector(revealFile))
        open.bezelStyle = .rounded;open.frame=NSRect(x:196,y:126,width:94,height:30)
        open.setAccessibilityLabel("Reveal the selected app in Finder")
        open.toolTip="Show the app in Finder so you can drag it from there."
        face.addSubview(open)
    }
    func configure(_ app:URL,heading title:String){
        heading.stringValue=title
        badge.helper=false
        badge.appURL=app
        note.textColor = .pilotSecondary
        note.stringValue="Drop Pilot in the list, then turn it on."
    }
    func explainHelper(){note.stringValue="Pilot is on. Add PilotCore to finish setup."}
    func result(ready:Bool){
        note.stringValue=ready ? "Access confirmed.":"Turn on the switch for "+badge.name+"."
        note.textColor=ready ? .pilotSky:.pilotSecondary
    }
    @objc private func dismissCard(){revision=UUID();orderOut(nil);onDismiss?()}
    @objc private func revealFile(){NSWorkspace.shared.activateFileViewerSelecting([badge.payload])}
    static func origin(beside box:CGRect?,in visible:CGRect,size:CGSize)->CGPoint{
        let gap=CGFloat(12)
        let lo=visible.minX+gap,hi=max(lo,visible.maxX-gap-size.width)
        let low=visible.minY+gap,high=max(low,visible.maxY-gap-size.height)
        guard let box else{return CGPoint(x:hi,y:min(high,max(low,visible.midY-size.height/2)))}
        // Tall Settings windows have a wide unused footer. Keep the file
        // within that window's footprint so cropped remote views include it.
        if box.intersection(visible).height>=1100,box.width>=620{
            return CGPoint(x:min(hi,max(lo,box.maxX-(box.width*0.67+size.width)/2)),y:min(high,max(low,box.minY+42)))
        }
        let right=box.maxX+gap,left=box.minX-size.width-gap
        let x=right<=hi ? right:left>=lo ? left:(box.midX>visible.midX ? lo:hi)
        var y=min(high,max(low,box.maxY-size.height-72))
        if right>hi && left<lo{
            if box.minY-gap-size.height>=low{y=box.minY-gap-size.height}
            else if box.maxY+gap<=high{y=box.maxY+gap}
        }
        return CGPoint(x:min(hi,max(lo,x)),y:y)
    }
    private func settingsRect()->CGRect?{
        guard let first=NSScreen.screens.first,
              let pid=NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.systempreferences").first?.processIdentifier,
              let rows=CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]] else{return nil}
        for row in rows where row[kCGWindowOwnerPID as String] as? Int32==pid && row[kCGWindowLayer as String] as? Int==0 {
            if let values=row[kCGWindowBounds as String] as? NSDictionary,let box=CGRect(dictionaryRepresentation:values),box.width>365,box.height>280{
                return NSRect(x:box.minX,y:first.frame.maxY-box.maxY,width:box.width,height:box.height)
            }
        }
        return nil
    }
    func present(){
        let key=UUID()
        revision=key;userMoved=false;preferredFrame=nil
        followSettings(force:true);orderFrontRegardless()
        let initial=frame.origin
        DispatchQueue.main.asyncAfter(deadline:.now()+0.55){ [weak self] in
            guard let self,self.revision==key,self.isVisible,self.frame.origin==initial,NSEvent.pressedMouseButtons==0 else{return}
            self.followSettings(force:true)
        }
    }
    func followSettings(force:Bool=false){
        guard !userMoved,NSEvent.pressedMouseButtons==0 else{return}
        let box=settingsRect()
        guard force || preferredFrame != box,let s=NSScreen.screens.first(where:{s in box.map{s.frame.contains(CGPoint(x:$0.midX,y:$0.midY))} ?? false}) ?? NSScreen.main else{return}
        preferredFrame=box
        setFrameOrigin(Self.origin(beside:box,in:s.visibleFrame,size:frame.size))
    }
}
