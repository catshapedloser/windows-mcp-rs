import AppKit

/// One reusable shelf below Pip. It never becomes key. Generated text is
/// isolated from the instruction field and can only be saved as a new draft.
final class DeskPanel: Glass {
    final class Surface:NSView {override var isFlipped:Bool{true}}
    final class ShelfButton:NSButton {
        var run:(()->Void)?
        override var acceptsFirstResponder:Bool{false}
        override func acceptsFirstMouse(for event:NSEvent?)->Bool{true}
        init(_ rect:CGRect){
            super.init(frame:rect)
            isBordered=false
            alignment = .left
            setButtonType(.momentaryChange)
            imagePosition = .noImage
            target=self
            action=#selector(clicked)
            title=""
            cell?.lineBreakMode = .byTruncatingMiddle
        }
        func label(_ title:String,icon:String?=nil,tint:NSColor = .pilotText,weight:NSFont.Weight = .medium){
            attributedTitle=NSAttributedString(string:title,attributes:[.font:NSFont.systemFont(ofSize:12.5,weight:weight),.foregroundColor:tint])
            if let name=icon {
                imagePosition = .imageLeading
                image=NSImage(systemSymbolName:name,accessibilityDescription:nil)?.withSymbolConfiguration(.init(pointSize:12,weight:.medium))
                contentTintColor=tint
                imageHugsTitle=true
            }else{image=nil;imagePosition = .noImage}
            setAccessibilityLabel(title)
        }
        @objc func clicked(){run?()}
        required init?(coder:NSCoder){fatalError()}
    }

    enum Page{case files, text}
    private let surface=Surface()
    private let header=NSTextField(labelWithString:"")
    private let sep=NSView()
    private let info=NSTextField(labelWithString:"")
    let expand=PilotButton("xmark","Dismiss")
    private let clip=NSScrollView()
    private let body=NSTextView()
    private var rows=[ShelfButton]()
    let left=ShelfButton(.init(x:15,y:171,width:146,height:26))
    let right=ShelfButton(.init(x:167,y:171,width:153,height:26))
    var selected:((Int)->Void)?
    var text:String{ body.string }
    var hasContent:Bool{!header.stringValue.isEmpty}
    var page:Page = .files
    private(set) var canSave=false
    func markSaved(){canSave=false;left.isHidden=true}
    static let size=CGSize(width:336,height:205)
    init(){
        super.init(clickThrough:false)
        surface.frame = .init(origin:.zero,size:Self.size)
        setContentSize(Self.size)
        contentView=surface
        surface.wantsLayer=true
        surface.layer?.backgroundColor=NSColor.pilotInk.cgColor
        surface.layer?.cornerRadius=20
        surface.layer?.cornerCurve = .continuous
        surface.layer?.borderWidth=0.75
        surface.layer?.borderColor=NSColor.pilotViolet.withAlphaComponent(0.30).cgColor
        header.frame=NSRect(x:16,y:12,width:275,height:19)
        header.font = .systemFont(ofSize:13,weight:.semibold)
        header.textColor = .pilotSky
        header.lineBreakMode = .byTruncatingMiddle
        info.frame=NSRect(x:16,y:31,width:296,height:17)
        info.font = .systemFont(ofSize:11.5)
        info.textColor = .pilotSecondary
        info.lineBreakMode = .byTruncatingMiddle
        expand.frame=NSRect(x:291,y:6,width:36,height:33)
        expand.symbol("xmark","Dismiss",.pilotSecondary)
        sep.frame = .init(x:16,y:166,width:304,height:0.5)
        sep.wantsLayer=true
        sep.layer?.backgroundColor=NSColor(white:1,alpha:0.22).cgColor
        clip.frame=NSRect(x:14,y:54,width:310,height:105)
        clip.drawsBackground=false
        clip.hasVerticalScroller=true
        clip.autohidesScrollers=true
        clip.scrollerStyle = .overlay
        clip.scrollerKnobStyle = .light
        body.drawsBackground=false
        body.isEditable=false
        body.isSelectable=false
        body.isRichText=false
        body.isVerticallyResizable=true
        body.isHorizontallyResizable=false
        body.textColor = .pilotText
        body.font = .systemFont(ofSize:13)
        body.frame=NSRect(x:0,y:0,width:304,height:106)
        body.textContainerInset=NSSize(width:0,height:1)
        body.textContainer?.widthTracksTextView=true
        body.textContainer?.lineFragmentPadding=2
        clip.documentView=body
        for view in [header,info,expand,sep,left,right,clip] as [NSView] { surface.addSubview(view) }
        for i in 0..<4 {
            let row=ShelfButton(.init(x:17,y:51+28*i,width:303,height:27))
            row.run = {[weak self] in self?.selected?(i)}
            rows.append(row)
            surface.addSubview(row)
        }
    }
    private func fit(_ height:CGFloat,actions:Bool=true){
        if frame.height != height {setContentSize(.init(width:Self.size.width,height:height))}
        sep.frame.origin.y=height-39
        sep.isHidden = !actions
        left.frame.origin.y=height-34
        right.frame.origin.y=height-34
    }
    func showFiles(_ v:[String:Any]){
        page = .files
        canSave=false
        let items=v["items"] as? [String] ?? []
        let count=v["count"] as? Int ?? 0
        let query=v["query"] as? String ?? ""
        let suffix=v["limited"] as? Bool == true ? "   Partial index":""
        fit(items.isEmpty ? 63 : 93+28*CGFloat(min(4,items.count)),actions:!items.isEmpty)
        body.string=""
        header.stringValue="\(count) \(count==1 ? "match":"matches") for “\(query)”"
        info.stringValue=(count==0 ? "Try a different file name":count>4 ? "Best four matches":"Choose a file to preview")+suffix
        clip.isHidden=true
        for (i,row) in rows.enumerated(){
            row.isHidden=i>=items.count
            if i>=items.count {row.toolTip=nil;row.title="";continue}
            row.label("  "+items[i],icon:"\(i+1).circle",tint:i==0 ? .pilotSky:.pilotText)
            row.toolTip=items[i]
        }
        left.label(" Summarize first",icon:"text.alignleft")
        right.label(" Draft a reply",icon:"pencil")
        left.isHidden=count==0
        right.isHidden=count==0
    }
    func showText(_ title:String, _ detail:String, _ content:String, action:Bool, revise:Bool=false){
        // Size completed drafts to whole lines so the last sentence is
        // readable without scrolling. Keep streaming text steady.
        let words=(content as NSString).boundingRect(with:CGSize(width:294,height:900),options:[.usesLineFragmentOrigin,.usesFontLeading],attributes:[.font:body.font ?? NSFont.systemFont(ofSize:13)])
        let area = max(96,min(221,ceil(words.height)+10))
        fit(area+100)
        clip.frame.size.height=area
        page = .text
        canSave=action
        header.stringValue=title
        info.stringValue=detail
        rows.forEach{$0.isHidden=true}
        clip.isHidden=false
        body.string=content
        body.scrollToBeginningOfDocument(nil)
        left.label(" Save a copy",icon:"square.and.arrow.down",tint:.pilotSky)
        left.isHidden = !action
        right.isHidden = !revise
        if revise {right.label(" Make shorter",icon:"text.justify.left")}
    }
    func place(by hub:NSWindow,entry:NSWindow){
        guard let screen=hub.screen ?? NSScreen.main else{return}
        let visible=screen.visibleFrame.insetBy(dx:8,dy:8)
        let edge=entry.isVisible ? hub.frame.union(entry.frame):hub.frame
        let y=edge.minY-frame.height-6
        let origin=CGPoint(x:(hub.frame.midX-frame.width/2).rounded(),y:y>visible.minY ? y:edge.maxY+6)
        setFrameOrigin(Placement.clamp(origin,size:frame.size,in:visible))
    }
    func clear(){
        canSave=false
        orderOut(nil)
        header.stringValue=""
        info.stringValue=""
        body.string=""
        rows.forEach{$0.toolTip=nil;$0.title=""}
        left.run=nil;right.run=nil
    }
}
