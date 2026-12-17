import AppKit
import QuartzCore

/// Display-independent, top-left coordinates shared with AX and MCP. The
/// companion owns these marks. They never become keyboard or pointer targets.
@MainActor struct GuideMark {
    enum Shape:String {case rect, circle, arrow, text, callout, bubble, draw}
    var shape:Shape
    var target:CGRect
    var start:CGPoint
    var tip:CGPoint
    var title:String
    var text:String
    var tag:String
    var born:Double
    var until:Double
    var tint:NSColor
    var origin:CGPoint?
    var owner:CGWindowID?
    var process:pid_t?
    var spotlight:Bool
    var localPreview=false
    /// Freehand strokes, and where their box was when they arrived.
    var ink=[InkStroke]()
    var inkOrigin=CGPoint.zero
    /// A spoken answer, set large on its own plate.
    var banner=false
    /// The banner sits next to its target rather than mid screen.
    var beside=false
    private var more=false
    var box:CGRect = .zero
    private var observedLines=[CGRect]()
    var moved=CGPoint.zero
    var key=UUID()
    /// How big the caller asked for, else bigger for a note that points at nothing.
    var emphasis:CGFloat=1
    /// Bigger screens are read from further off. Set when the mark is placed.
    var scale:CGFloat=1
    /// Bubbles are laid out in this unit. 1 is 13 point text.
    private var unit:CGFloat{scale*emphasis*14/13}
    /// Lines around things grow with the screen, less than the words do.
    private var stroke:CGFloat{scale*min(1.4,max(1,emphasis))*1.25}
    static func scale(for screen:CGRect)->CGFloat{min(2.2,max(1,screen.height/900))}
    var tracking:Bool {owner != nil}
    private var trackedControl:(role:String,name:String)?
    var control:ControlAnchor? {
        guard let (role,name)=trackedControl,let pid=process else{return nil}
        return ControlAnchor(id:key,pid:pid,frame:target,role:role,name:name)
    }

    static func window(_ id:CGWindowID)->(CGRect,pid_t)?{
        guard let rows=CGWindowListCopyWindowInfo(.optionIncludingWindow,id) as? [[String:Any]],
              let item=rows.first,item[kCGWindowIsOnscreen as String] as? Bool == true,
              let bounds=item[kCGWindowBounds as String] as? [String:CGFloat],
              let x=bounds["X"],let y=bounds["Y"],let w=bounds["Width"],let h=bounds["Height"],
              let pid=item[kCGWindowOwnerPID as String] as? pid_t else{return nil}
        return (.init(x:x,y:y,width:w,height:h),pid)
    }
    mutating func follow()->Bool{
        guard let id=owner else{return true}
        guard let (frame,pid)=Self.window(id),process==nil || pid==process else{return false}
        let now=frame.origin
        process=pid
        if let origin{
            let x=now.x-origin.x,y=now.y-origin.y
            target=target.offsetBy(dx:x,dy:y)
            if x != 0 || y != 0{observedLines=observedLines.map{$0.offsetBy(dx:x,dy:y)}}
            start.x+=x; start.y+=y; tip.x+=x; tip.y+=y
        }
        origin=now
        if tag=="pilot.control"{
            observedLines=frame.width<620 && frame.height<760 ? [frame]:[]
        }
        return true
    }
    private static func clean(_ s:Any?,limit:Int)->String{
        String(((s as? String) ?? "").split(whereSeparator:\.isWhitespace).joined(separator:" ").prefix(limit))
    }
    init?(_ item:[String:Any],home:CGPoint,now:Double){
        guard let type=Shape(rawValue:item["shape"] as? String ?? "") else{return nil}
        func num(_ key:String,_ defaultValue:Double)->Double{
            min(100000,max(-100000,(item[key] as? NSNumber)?.doubleValue ?? defaultValue))
        }
        let a=item["anchor"] as? [CGFloat]
        let p=(a?.count==2 ? CGPoint(x:a![0],y:a![1]):home)
        let x=num("x",p.x),y=num("y",p.y)
        let w=max(4,num("w",8)),h=max(4,num("h",8))
        shape=type
        start=CGPoint(x:x,y:y)
        tip=CGPoint(x:num("x2",x+80),y:num("y2",y))
        title=Self.clean(item["title"],limit:64)
        text=Self.clean(item["text"],limit:300)
        tag=Self.clean(item["tag"],limit:80)
        if (tag=="pilot.control" || tag=="pilot.aim"),let role=item["control_role"] as? String,
           ["AXButton","AXCheckBox","AXTextField","AXTextArea","AXRadioButton"].contains(role){
            trackedControl=(role,Self.clean(item["title"],limit:120))
        }
        if tag=="pilot.aim" {
            localPreview=item["local_preview"] as? Bool==true
            title="";text=""
        }
        if tag=="pilot.report" || tag=="pilot.reply"{observedLines=item["text_bounds"] as? [CGRect] ?? []}
        banner=tag=="pilot.reply" && item["banner"] as? Bool==true
        beside=item["beside"] as? Bool==true
        more=item["more"] as? Bool==true
        born=now
        let ttl=num("ttl_ms",4500)
        until=ttl==0 ? .infinity : now+min(600,max(0.15,ttl/1000))
        tint = type == .arrow || type == .circle ? .pilotRose:.pilotSky
        if let code=item["color"] as? String, code.count==7,code.hasPrefix("#"),
           let rgb=UInt64(code.dropFirst(),radix:16){
            tint=NSColor(srgbRed:CGFloat(rgb>>16)/255,green:CGFloat((rgb>>8)&255)/255,blue:CGFloat(rgb&255)/255,alpha:1)
        }
        if type == .draw{
            ink=Ink.strokes(item["strokes"],pen:tint)
            guard !ink.isEmpty else{return nil}
            target=CGRect(x:x,y:y,width:w,height:h)
            inkOrigin=target.origin
        }else if type == .rect || type == .callout || (type == .circle && item["around_control"] as? Bool==true) {
            target=CGRect(x:x,y:y,width:w,height:h)
        }else if type == .circle{
            let r=min(240,max(4,num("radius",20)))
            target=CGRect(x:x-r,y:y-r,width:2*r,height:2*r)
        }else if type == .arrow {
            target=CGRect(x:tip.x-4,y:tip.y-4,width:8,height:8)
        }else{
            guard !text.isEmpty || !title.isEmpty else{return nil}
            target=CGRect(x:x-w/2,y:y-h/2,width:w,height:h)
        }
        spotlight=item["dim_background"] as? Bool==true
        let toOwner=(shape == .callout || shape == .text) && !tag.hasPrefix("pilot.") && target.width<=4 && target.height<=4
        switch item["size"] as? String{
        case "small":emphasis=0.85
        case "medium":emphasis=1
        case "large":emphasis=1.6
        case "huge":emphasis=2.3
        default:emphasis=toOwner ? 1.4:1
        }
        if item["anchor_track"] as? Bool==true {
            guard let number=item["anchor_window_id"] as? NSNumber,number.int64Value>0 else{return nil}
            owner=number.uint32Value
            if let at=item["anchor_origin"] as? [CGFloat],at.count==2{origin=CGPoint(x:at[0],y:at[1])}
            guard follow() else{return nil}
        }
    }
    static let textStyle:NSParagraphStyle={
        let p=NSMutableParagraphStyle();p.lineBreakMode = .byWordWrapping;p.lineSpacing=1.1;return p
    }()
    static let options:NSString.DrawingOptions=[.usesLineFragmentOrigin,.usesFontLeading,.truncatesLastVisibleLine]
    var bodyAttrs:[NSAttributedString.Key:Any] { [.font:NSFont.systemFont(ofSize:13*unit,weight:.medium),.foregroundColor:NSColor.pilotText,.paragraphStyle:Self.textStyle] }
    var titleAttrs:[NSAttributedString.Key:Any] { [.font:NSFont.systemFont(ofSize:12*unit,weight:.semibold),.foregroundColor:NSColor.pilotSky] }

    private var bannerAttrs:[NSAttributedString.Key:Any]{
        let p=NSMutableParagraphStyle();p.lineBreakMode = .byWordWrapping;p.alignment = .center
        return [.font:NSFont.systemFont(ofSize:19*min(scale,1.35),weight:.medium),.foregroundColor:NSColor.white,.paragraphStyle:p]
    }

    mutating func place(in available:CGRect,avoid:[CGRect]){
        scale=Self.scale(for:available)
        guard !title.isEmpty || !text.isEmpty else{box = .zero;return}
        if banner{
            let widest=max(120,min(460*scale,available.width-120))
            let raw=(text as NSString).boundingRect(with:.init(width:widest,height:400*scale),options:Self.options,attributes:bannerAttrs)
            let size=CGSize(width:max(ceil(raw.width),more ? 110:0)+44,height:min(ceil(raw.height),available.height*0.4)+28+(more ? 18:0))
            var spot=CGPoint(x:available.midX-size.width/2,y:available.midY-size.height/2)
            if beside{
                let gap:CGFloat=24
                let sides=[CGPoint(x:target.maxX+gap,y:target.midY-size.height/2),
                           CGPoint(x:target.minX-size.width-gap,y:target.midY-size.height/2),
                           CGPoint(x:target.midX-size.width/2,y:target.maxY+gap),
                           CGPoint(x:target.midX-size.width/2,y:target.minY-size.height-gap)]
                spot=sides.map{Placement.clamp($0,size:size,in:available)}
                    .first{!CGRect(origin:$0,size:size).intersects(target)} ?? spot
            }
            box=CGRect(x:spot.x.rounded(),y:spot.y.rounded(),width:size.width,height:size.height)
            return
        }
        let u=unit
        let widest:CGFloat=tag=="pilot.reply" ? 308:emphasis>1 ? 300:236
        let maxW=max(100,min(widest*u,available.width*0.5))
        let width=ceil(max(88*u,min(maxW,max((text as NSString).size(withAttributes:bodyAttrs).width,
                                            (title as NSString).size(withAttributes:titleAttrs).width))))+2
        // Tall enough for every word it was given: a note never ends in "...".
        let tallest=available.height*0.6
        let raw=(text as NSString).boundingRect(with:.init(width:width,height:tallest),options:Self.options,attributes:bodyAttrs)
        let size=CGSize(width:width+58*u,height:max(48*u,min(tallest,ceil(raw.height))+(title.isEmpty ? 22:40)*u))
        let gap:CGFloat=16*scale
        let mid=target.midX-size.width/2
        let near=target.midY-size.height/2
        var candidates=[
            CGPoint(x:mid,y:target.minY-size.height-gap),CGPoint(x:mid,y:target.maxY+gap),
            CGPoint(x:target.maxX+gap,y:near),CGPoint(x:target.minX-size.width-gap,y:near),
            CGPoint(x:target.maxX+gap,y:target.minY-gap-size.height),CGPoint(x:target.minX-gap-size.width,y:target.maxY+gap),
            CGPoint(x:available.minX,y:available.minY),CGPoint(x:available.maxX-size.width,y:available.maxY-size.height)
        ]
        if !observedLines.isEmpty{
            let right=observedLines.filter{$0.minY<target.maxY+size.height && $0.maxY>target.minY-size.height}.map(\.maxX).max() ?? target.maxX
            candidates.insert(.init(x:max(right,target.maxX)+gap,y:near),at:0)
            if (tag=="pilot.control" || tag=="pilot.reply"),let panel=observedLines.first{
                candidates.insert(.init(x:panel.minX-size.width-gap,y:near),at:1)
                if tag=="pilot.reply" {
                    candidates += [.init(x:mid,y:panel.minY-size.height-gap),.init(x:mid,y:panel.maxY+gap)]
                }
            }
        }
        var best=Double.infinity
        for (index,raw) in candidates.enumerated(){
            let rect=CGRect(origin:Placement.clamp(raw,size:size,in:available),size:size)
            func overlap(_ other:CGRect)->CGFloat{
                let r=rect.intersection(other.insetBy(dx:-5,dy:-5))
                return r.isNull ? 0 : r.width*r.height+1000
            }
            let cost=overlap(target)*1000+avoid.reduce(CGFloat(0)){$0+overlap($1)}*10
                     + Double(index*3)+hypot(rect.midX-target.midX,rect.midY-target.midY)*0.025
            let total=cost+observedLines.reduce(CGFloat(0)){$0+overlap($1)}*12
            if total<best {best=total;box=rect}
        }
    }

    /// How far into its entrance and exit a mark is.
    private func motion(time:Double,reduced:Bool)->(t:Double,lift:CGFloat,alpha:CGFloat){
        let t=reduced ? 1 : max(0,min(1,(time-born)/0.25))
        let spring=1-exp(-6*t)*cos(t*8.5)
        let fade=reduced ? 1:max(0,min(1,(until-time)/0.18))
        return (t,reduced ? 0 : CGFloat(1-spring)*7,CGFloat(fade*(0.55+0.45*min(t*3,1))))
    }
    /// Where this mark's bubble sits now, for the glass behind it.
    func plate(time:Double,reduced:Bool)->(rect:CGRect,radius:CGFloat,alpha:CGFloat)?{
        guard !box.isEmpty else{return nil}
        let m=motion(time:time,reduced:reduced)
        return (box.offsetBy(dx:0,dy:m.lift),banner ? 22:15*unit,m.alpha)
    }
    func draw(time:Double,reduced:Bool){
        guard let ctx=NSGraphicsContext.current?.cgContext else{return}
        ctx.saveGState();defer{ctx.restoreGState()}
        let (t,u,alpha)=motion(time:time,reduced:reduced)
        ctx.setAlpha(alpha)
        if banner{
            guard !box.isEmpty else{return}
            let b=box.offsetBy(dx:0,dy:u)
            let plate=NSBezierPath(roundedRect:b,xRadius:22,yRadius:22)
            NSColor.pilotInk.withAlphaComponent(0.55).setFill();plate.fill()
            var words=b.insetBy(dx:20,dy:14)
            if more{
                words.size.height-=18
                let p=NSMutableParagraphStyle();p.alignment = .center
                ("Click for more" as NSString).draw(in:.init(x:b.minX,y:b.maxY-24,width:b.width,height:16),
                    withAttributes:[.font:NSFont.systemFont(ofSize:11,weight:.semibold),.foregroundColor:NSColor.pilotSky,.paragraphStyle:p])
            }
            (text as NSString).draw(with:words,options:Self.options,attributes:bannerAttrs)
            return
        }
        let r=target.insetBy(dx:-3-u,dy:-3-u)
        let path=NSBezierPath()
        switch shape{
        case .rect,.callout:
            // Pointing at a spot, not a thing: the words and their leader say enough.
            if shape == .callout,target.width<=4,target.height<=4 {break}
            let len=min(11*stroke,r.width/2,r.height/2)
            for x in [r.minX,r.maxX] {for y in [r.minY,r.maxY] {
                let dx:CGFloat=x==r.minX ? 1:-1,dy:CGFloat=y==r.minY ? 1:-1
                path.move(to:.init(x:x+len*dx,y:y))
                path.line(to:.init(x:x+3*dx,y:y))
                path.curve(to:.init(x:x,y:y+3*dy),controlPoint1:.init(x:x+dx,y:y),controlPoint2:.init(x:x,y:y+dy))
                path.line(to:.init(x:x,y:y+len*dy))
            }}
        case .circle:
            let oval=r.insetBy(dx:-min(7,r.width*0.06),dy:-min(4,r.height*0.16))
            // A quick pencil arc settles into an ellipse around the real
            // control. No continuous animation after the initial sweep.
            let fraction=1-pow(1-t,3)
            if fraction>=0.999 || reduced {path.appendOval(in:oval)}
            else {
                path.appendArc(withCenter:.zero,radius:1,startAngle:-70,endAngle:-70+max(9,360*fraction),clockwise:false)
                var transform=AffineTransform()
                transform.translate(x:oval.midX,y:oval.midY)
                transform.scale(x:oval.width/2,y:oval.height/2)
                path.transform(using:transform)
            }
        case .arrow:
            let angle=atan2(tip.y-start.y,tip.x-start.x)
            path.move(to:start);path.line(to:tip)
            for a in [angle+0.49,angle-0.49]{
                path.move(to:tip);path.line(to:.init(x:tip.x-10*stroke*cos(a),y:tip.y-10*stroke*sin(a)))
            }
        case .bubble,.text,.draw:break
        }
        if tag=="pilot.aim" {
            path.setLineDash([3,4],count:2,phase:reduced ? 0:CGFloat(t*7))
        }
        path.lineCapStyle = .round;path.lineJoinStyle = .round
        NSColor.black.withAlphaComponent(0.6).setStroke();path.lineWidth=3.6*stroke;path.stroke()
        tint.setStroke();path.lineWidth=1.9*stroke;path.stroke()
        guard !box.isEmpty else{return}
        let b=box.offsetBy(dx:0,dy:u)
        if shape != .bubble || tracking{
            let k=unit
            let p=CGPoint(x:min(b.maxX-15*k,max(b.minX+15*k,r.midX)),y:min(b.maxY-9*k,max(b.minY+9*k,r.midY)))
            let q=CGPoint(x:min(r.maxX,max(r.minX,p.x)),y:min(r.maxY,max(r.minY,p.y)))
            let line=NSBezierPath()
            line.move(to:p);line.curve(to:q,controlPoint1:.init(x:p.x,y:(p.y+q.y)/2),controlPoint2:.init(x:q.x,y:(p.y+q.y)/2))
            line.lineWidth=1.5*stroke;tint.setStroke();line.stroke()
            let dot=2.7*stroke
            tint.setFill();NSBezierPath(ovalIn:.init(x:q.x-dot,y:q.y-dot,width:2*dot,height:2*dot)).fill()
        }
        let k=unit
        let plate=NSBezierPath(roundedRect:b,xRadius:15*k,yRadius:15*k)
        // The glass under this casts its own shadow and edge.
        NSColor.pilotInk.withAlphaComponent(0.5).setFill();plate.fill()
        plate.lineWidth=0.8;NSColor.white.withAlphaComponent(0.22).setStroke();plate.stroke()
        var cat=Pip();cat.began=born;cat.mode = title.lowercased().contains("saved") ? .done:.following;cat.motion = !reduced
        cat.gaze=CGPoint(x:(r.midX-b.midX)/78,y:(r.midY-b.midY)/62)
        cat.draw(in:.init(x:b.minX+9*k,y:b.midY-15*k,width:30*k,height:30*k),time:time)
        if !title.isEmpty{
            let style=NSMutableParagraphStyle();style.lineBreakMode = .byTruncatingTail
            var attrs=titleAttrs;attrs[.paragraphStyle]=style
            (title as NSString).draw(in:.init(x:b.minX+44*k,y:b.minY+(text.isEmpty ? 16:9)*k,width:b.width-56*k,height:16*k),withAttributes:attrs)
        }
        if !text.isEmpty{
            let y=title.isEmpty ? b.minY+max(10*k,(b.height-17*k)/2>16*k ? 11*k:(b.height-17*k)/2):b.minY+27*k
            (text as NSString).draw(with:.init(x:b.minX+44*k,y:y,width:b.width-56*k,height:b.maxY-y-7*k),options:Self.options,attributes:bodyAttrs)
        }
    }
}
