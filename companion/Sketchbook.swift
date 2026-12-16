import AppKit
import ImageIO
import UniformTypeIdentifiers

/// A drawing surface shared by the assistant and the user's pencil. Brush
/// coordinates belong to the original document. Undo never rewrites it.
@MainActor final class SketchPage:NSView{
    enum Tool{case pencil,eraser}
    struct Stroke{
        let ink:NSColor
        let size:CGFloat
        let tool:Tool
        var points:[CGPoint]
    }
    override var isFlipped:Bool{true}
    override var mouseDownCanMoveWindow:Bool{false}
    override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
    private(set) var base:CGImage?
    private var marks=[Stroke](),redoStack=[Stroke]()
    private var active:Stroke?
    private var start=0.0
    private var redraw:Timer?
    var acceptsDrawing=true {didSet{window?.invalidateCursorRects(for:self)}}
    var tool=Tool.pencil
    var weight:CGFloat=5
    var ink=NSColor.pilotRose
    var changed:(()->Void)?
    var hasInk:Bool{!marks.isEmpty || active != nil}
    var redoable:Bool{!redoStack.isEmpty}
    var editing:Bool{active != nil}
    override func resetCursorRects(){if acceptsDrawing{addCursorRect(bounds,cursor:.crosshair)}}
    func show(_ image:CGImage,animate:Bool){
        base=image;marks.removeAll();redoStack.removeAll();active=nil
        redraw?.invalidate()
        if animate && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion{
            start=CACurrentMediaTime()
            let ticker=Timer(timeInterval:1/60,repeats:true){[weak self] timer in
                MainActor.assumeIsolated{
                    guard let self,self.window?.isVisible==true else{timer.invalidate();return}
                    self.needsDisplay=true
                    if CACurrentMediaTime()-self.start > 0.28{timer.invalidate();self.start=0}
                }
            }
            redraw=ticker;RunLoop.main.add(ticker,forMode:.common)
        }else{start=0}
        needsDisplay=true
    }
    override func viewDidMoveToWindow(){
        super.viewDidMoveToWindow()
        if window==nil{redraw?.invalidate()}
    }
    private func point(_ event:NSEvent)->CGPoint{
        let p=convert(event.locationInWindow,from:nil)
        return CGPoint(x:min(1,max(0,p.x/bounds.width)),y:min(1,max(0,p.y/bounds.height)))
    }
    override func mouseDown(with event:NSEvent){
        guard acceptsDrawing,base != nil else{return}
        active=Stroke(ink:ink,size:weight/bounds.width,tool:tool,points:[point(event)])
        start=0;needsDisplay=true
    }
    override func mouseDragged(with event:NSEvent){
        if let last=active?.points.last,(active?.points.count ?? 0)<16384{
            let v=point(event)
            if hypot(last.x-v.x,last.y-v.y)>0.0004{active?.points.append(v);needsDisplay=true}
        }
    }
    override func mouseUp(with event:NSEvent){
        guard let stroke=active else{return}
        active=nil;marks.append(stroke);redoStack=[];changed?();needsDisplay=true
    }
    func undoLine(){
        guard active==nil,let stroke=marks.popLast() else{return}
        redoStack.append(stroke);changed?();needsDisplay=true
    }
    func redoLine(){
        guard active==nil,let stroke=redoStack.popLast() else{return}
        marks.append(stroke);changed?();needsDisplay=true
    }
    private func draw(_ stroke:Stroke,context:CGContext,size:CGSize){
        guard let first=stroke.points.first else{return}
        func p(_ v:CGPoint)->CGPoint{.init(x:v.x*size.width,y:v.y*size.height)}
        let width=stroke.size*size.width
        context.saveGState()
        context.setLineCap(.round);context.setLineJoin(.round)
        context.setBlendMode(stroke.tool == .pencil ? .normal:.clear)
        context.setStrokeColor(stroke.ink.cgColor);context.setFillColor(stroke.ink.cgColor)
        context.setLineWidth(width)
        if stroke.points.count==1{
            let center=p(first)
            context.fillEllipse(in:CGRect(x:center.x-width/2,y:center.y-width/2,width:width,height:width))
        }else{
            context.move(to:p(first))
            for v in stroke.points.dropFirst(){context.addLine(to:p(v))}
            context.strokePath()
        }
        context.restoreGState()
    }
    private func paint(_ ctx:CGContext,into size:CGSize){
        guard let base else{return}
        ctx.saveGState()
        ctx.translateBy(x:0,y:size.height);ctx.scaleBy(x:1,y:-1)
        ctx.interpolationQuality = .none
        ctx.draw(base,in:.init(origin:.zero,size:size));ctx.restoreGState()
        if hasInk{
            // Erasing affects only user strokes, so the base art stays intact.
            ctx.beginTransparencyLayer(auxiliaryInfo:nil)
            for s in marks{draw(s,context:ctx,size:size)}
            if let active{draw(active,context:ctx,size:size)}
            ctx.endTransparencyLayer()
        }
    }
    override func draw(_ rect:NSRect){
        guard let ctx=NSGraphicsContext.current?.cgContext else{return}
        paint(ctx,into:bounds.size)
        if start>0{
            let t=min(1,max(0,(CACurrentMediaTime()-start)/0.28))
            let x=(1-pow(1-t,2))*bounds.width
            NSColor.pilotSky.withAlphaComponent(1-t).setFill()
            NSRect(x:x,y:0,width:2,height:bounds.height).fill()
        }
    }
    func png()->Data?{
        guard let base,let ctx=CGContext(data:nil,width:base.width,height:base.height,bitsPerComponent:8,bytesPerRow:0,
             space:CGColorSpace(name:CGColorSpace.sRGB)!,bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue) else{return nil}
        ctx.translateBy(x:0,y:CGFloat(base.height));ctx.scaleBy(x:1,y:-1)
        paint(ctx,into:CGSize(width:base.width,height:base.height))
        guard let rendered=ctx.makeImage() else{return nil}
        return NSBitmapImageRep(cgImage:rendered).representation(using:.png,properties:[:])
    }
}

@MainActor final class Sketchbook:NSPanel,NSWindowDelegate{
    private let host=NSView()
    let page=SketchPage()
    private let detail=NSTextField(labelWithString:"")
    private let label=NSTextField(labelWithString:"")
    private var undoButton:NSButton!,redoButton:NSButton!,eraser:NSButton!,saveButton:NSButton!
    private var swatches=[NSButton]()
    private let progress=NSTextField(labelWithString:"")
    private let count=NSTextField(labelWithString:"")
    private let busy=NSProgressIndicator()
    private enum Stage:Equatable{case saved,streaming(UInt64),dismissed(UInt64)}
    private var stage=Stage.saved
    private var path:URL?
    private var revealButton:NSButton!
    private var saved=true
    private var isWorkbook=false
    private var penSize=NSSlider(value:5,minValue:1,maxValue:24,target:nil,action:nil)
    private let inks:[NSColor]=[.pilotRose,.pilotSky,.pilotViolet,.white,.pilotInk,NSColor(srgbRed:0.32,green:0.95,blue:0.79,alpha:1)]
    override var canBecomeKey:Bool{false}
    override var canBecomeMain:Bool{false}
    var hasUnsavedStrokes:Bool{page.editing || !saved}
    private func icon(_ symbol:String,_ x:CGFloat,_ action:Selector,_ name:String)->NSButton{
        let b=NSButton(image:NSImage(systemSymbolName:symbol,accessibilityDescription:name)!,target:self,action:action)
        b.frame = .init(x:x,y:7,width:32,height:34);b.isBordered=false;b.toolTip=name
        b.contentTintColor = .pilotText;b.setAccessibilityLabel(name);host.addSubview(b);return b
    }
    init(){
        super.init(contentRect:NSRect(x:0,y:0,width:574,height:531),styleMask:[.titled,.closable,.nonactivatingPanel,.fullSizeContentView],backing:.buffered,defer:false)
        isReleasedWhenClosed=false;hidesOnDeactivate=false;becomesKeyOnlyIfNeeded=true
        styleMask.remove(.resizable);titleVisibility = .hidden;titlebarAppearsTransparent=true
        standardWindowButton(.miniaturizeButton)?.isHidden=true
        standardWindowButton(.zoomButton)?.isHidden=true
        title="Pilot Sketchbook";isMovableByWindowBackground=true;level = .normal
        appearance=NSAppearance(named:.darkAqua);backgroundColor = .pilotBase;delegate=self;contentView=host
        label.font = .systemFont(ofSize:14,weight:.semibold);label.textColor = .pilotText
        detail.font = .monospacedDigitSystemFont(ofSize:12,weight:.medium);detail.textColor = .pilotSecondary;detail.alignment = .right
        host.addSubview(label);host.addSubview(detail)
        page.setAccessibilityElement(true);page.setAccessibilityLabel("Drawing canvas")
        page.wantsLayer=true;page.layer?.cornerRadius=9;page.layer?.masksToBounds=true
        page.changed={ [weak self] in
            guard let self else{return}
            self.saved=false;self.refresh()
        }
        host.addSubview(page)
        let labels=["Rose","Sky","Violet","White","Ink","Mint"]
        for (index,color) in inks.enumerated(){
            let b=NSButton(frame:.init(x:17+index*30,y:12,width:23,height:23))
            b.title="";b.isBordered=false;b.wantsLayer=true;b.layer?.backgroundColor=color.cgColor;b.layer?.cornerRadius=11.5
            b.target=self;b.action=#selector(pick(_:));b.tag=index;b.toolTip=labels[index];b.setAccessibilityLabel(labels[index]+" pencil")
            host.addSubview(b);swatches.append(b)
        }
        eraser=icon("eraser",200,#selector(erase),"Erase pencil marks")
        penSize.target=self;penSize.action=#selector(sizeChanged);penSize.frame = .init(x:238,y:10,width:85,height:26)
        penSize.controlSize = .small;penSize.trackFillColor = .pilotSky;penSize.setAccessibilityLabel("Stroke width")
        host.addSubview(penSize)
        undoButton=icon("arrow.uturn.backward",332,#selector(undoStroke),"Undo stroke")
        redoButton=icon("arrow.uturn.forward",365,#selector(redoStroke),"Redo stroke")
        revealButton=icon("folder",401,#selector(reveal),"Show file in Finder")
        saveButton=NSButton(title:"Save copy",target:self,action:#selector(save))
        saveButton.bezelStyle = .rounded;saveButton.frame = .init(x:438,y:5,width:122,height:36)
        host.addSubview(saveButton)
        busy.style = .spinning;busy.isIndeterminate=true;busy.controlSize = .small
        busy.frame = .init(x:19,y:16,width:15,height:15);busy.isDisplayedWhenStopped=false
        host.addSubview(busy)
        progress.frame = .init(x:43,y:12,width:384,height:21);progress.textColor = .pilotSecondary
        progress.font = .systemFont(ofSize:12,weight:.medium);host.addSubview(progress)
        count.frame = .init(x:426,y:12,width:130,height:21);count.textColor = .pilotSky
        count.font = .monospacedDigitSystemFont(ofSize:12,weight:.medium);count.alignment = .right
        host.addSubview(count)
        refresh()
    }
    private func refresh(){
        let active:Bool
        if case .streaming=stage{active=true}else{active=false}
        for control in swatches+[undoButton,redoButton,eraser,saveButton,revealButton].compactMap({$0}){control.isHidden=active}
        penSize.isHidden=active
        progress.isHidden = !active;count.isHidden = !active
        if active{
            if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion{busy.stopAnimation(nil)}
            else{busy.startAnimation(nil)}
        }else{busy.stopAnimation(nil)}
        undoButton.isEnabled=page.hasInk;redoButton.isEnabled=page.redoable
        eraser.contentTintColor=page.tool == .eraser ? .pilotRose:.pilotText
        for (i,b) in swatches.enumerated(){
            let on=page.tool == .pencil && page.ink==inks[i]
            b.layer?.borderWidth=on ? 2:1;b.layer?.borderColor=(on ? NSColor.white:NSColor.pilotSecondary.withAlphaComponent(0.4)).cgColor
            b.setAccessibilityValue(on ? "Selected":"")
        }
        saveButton.isEnabled=path != nil
        revealButton.isEnabled=path != nil
        saveButton.title=isWorkbook ? "Save as PNG":"Save copy"
        if !saved{detail.stringValue="Unsaved pencil marks"}
    }
    @objc private func erase(){page.tool = .eraser;refresh()}
    @objc private func sizeChanged(){page.weight=CGFloat(penSize.doubleValue)}
    @objc private func pick(_ item:NSButton){page.ink=inks[item.tag];page.tool = .pencil;refresh()}
    @objc private func undoStroke(){page.undoLine()}
    @objc private func redoStroke(){page.redoLine()}
    @objc private func reveal(){if let path{NSWorkspace.shared.activateFileViewerSelecting([path])}}
    @objc private func save(){_=saveCopy()}
    @discardableResult func saveCopy()->Bool{
        guard !page.editing,let parent=path?.deletingLastPathComponent(),let png=page.png() else{return false}
        let url=parent.appendingPathComponent("Sketch "+UUID().uuidString.prefix(10)+".png")
        do{
            try png.write(to:url,options:.withoutOverwriting)
            guard try Data(contentsOf:url)==png else{throw CocoaError(.fileReadCorruptFile)}
            path=url;saved=true;detail.stringValue="Saved as "+url.lastPathComponent
            return true
        }catch{detail.stringValue="Couldn’t save a copy";return false}
    }
    func windowShouldClose(_ sender:NSWindow)->Bool{
        if case .streaming(let id)=stage{stage = .dismissed(id);busy.stopAnimation(nil)}
        return !hasUnsavedStrokes || saveCopy()
    }
    private func layoutCanvas(_ image:CGImage,name:String,caption:String){
        let ratio=CGFloat(image.width)/CGFloat(image.height)
        let w=min(550,470*ratio)
        let h=w/ratio
        let content=NSSize(width:574,height:max(160,h)+104)
        if contentView?.bounds.size != content{setContentSize(content)}
        if !isVisible{center()}
        label.lineBreakMode = .byTruncatingTail
        label.stringValue=name;label.toolTip=name;label.frame = .init(x:47,y:content.height-34,width:296,height:22)
        detail.stringValue=caption;detail.frame = .init(x:345,y:content.height-33,width:215,height:20)
        page.frame = .init(x:(content.width-w)*0.5,y:49+(max(160,h)-h)*0.5,width:w,height:h)
    }
    @discardableResult func begin(_ id:UInt64,width:Int,height:Int,previous:CGImage?)->Bool{
        if stage == .streaming(id){return isVisible}
        // Never replace an active pencil stroke. A manually closed preview
        // stays closed even if more tokens or the final document arrive.
        guard stage != .dismissed(id),!hasUnsavedStrokes,(8...256).contains(width),(8...192).contains(height),
              let image=CGContext(data:nil,width:width,height:height,bitsPerComponent:8,bytesPerRow:0,
                space:CGColorSpace(name:CGColorSpace.sRGB)!,bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue) else{return false}
        image.setFillColor(NSColor.white.cgColor)
        image.fill(.init(x:0,y:0,width:width,height:height))
        guard let blank=image.makeImage() else{return false}
        stage = .streaming(id);path=nil;isWorkbook=false;page.acceptsDrawing=false
        progress.stringValue="Drawing in Sketchbook";count.stringValue=""
        layoutCanvas(blank,name:"Drawing",caption:"\(width) × \(height)")
        let initial=previous.flatMap{$0.width==width && $0.height==height ? $0:nil} ?? blank
        page.show(initial,animate:false);refresh()
        orderFrontRegardless();displayIfNeeded()
        return isVisible
    }
    func preview(_ id:UInt64,_ image:CGImage,marks:Int,sheet:Bool=false)->Bool{
        guard stage == .streaming(id),isVisible,page.window===self,!hasUnsavedStrokes else{return false}
        if sheet{
            label.stringValue="Workbook preview";detail.stringValue="\(image.width) × \(image.height) cells"
            progress.stringValue="Drawing here first. The workbook opens when it’s ready."
        }
        count.stringValue=marks==1 ? "1 mark":"\(marks) marks"
        page.show(image,animate:false)
        displayIfNeeded()
        return page.base===image
    }
    func cancelStream(){
        if case .streaming=stage{busy.stopAnimation(nil);orderOut(nil);stage = .saved}
    }
    func present(_ image:CGImage,file:URL,name:String,caption:String,id:UInt64)->Bool{
        guard stage != .dismissed(id),!hasUnsavedStrokes else{return false}
        let shared=stage == .streaming(id)
        stage = .saved
        path=file;isWorkbook=file.pathExtension=="xlsx";saved=true;page.acceptsDrawing=true
        layoutCanvas(image,name:name,caption:caption)
        page.show(image,animate:!shared);refresh()
        if !shared{orderFrontRegardless()}
        displayIfNeeded()
        return isVisible && windowNumber>0 && page.window===self && page.base===image && !page.isHiddenOrHasHiddenAncestor
    }
}
