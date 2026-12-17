import CoreGraphics
import Foundation

/// The part of one monitor to stream when the agent zooms the phone's view. All in global
/// screen points. The crop keeps the monitor's shape, so the phone's picture does not reflow.
enum ZoomCrop{
    /// Text stays readable and the encoder has something to work with.
    static let smallest:CGFloat=480
    /// nil means show the whole monitor.
    static func fit(_ wanted:CGRect,in display:CGRect)->CGRect?{
        guard [wanted.minX,wanted.minY,wanted.width,wanted.height].allSatisfy(\.isFinite),
              wanted.width>0,wanted.height>0,display.width>0,display.height>0,
              wanted.intersects(display) else{return nil}
        let seen=wanted.intersection(display)
        let aspect=display.width/display.height
        let width=max(max(seen.width,seen.height*aspect),min(smallest,display.width))
        guard width<display.width*0.9 else{return nil}
        let height=width/aspect
        let x=min(max(seen.midX-width/2,display.minX),display.maxX-width)
        let y=min(max(seen.midY-height/2,display.minY),display.maxY-height)
        return CGRect(x:x,y:y,width:width,height:height).integral.intersection(display)
    }
    /// The close-up of something Pilot marked: room around it, and at most twice
    /// as close as the whole monitor. nil when that is nearly the whole monitor.
    static func around(_ mark:CGRect,in display:CGRect)->CGRect?{
        guard mark.intersects(display) else{return nil}
        let width=min(max(mark.width*1.6,display.width/2),display.width)
        let height=min(max(mark.height*1.6,display.height/2),display.height)
        // Near an edge the close-up slides inward; it does not shrink.
        let x=min(max(mark.midX-width/2,display.minX),display.maxX-width)
        let y=min(max(mark.midY-height/2,display.minY),display.maxY-height)
        return fit(CGRect(x:x,y:y,width:width,height:height),in:display)
    }
    /// The engine's `{"phase":"zoom","rect":[x,y,w,h]}`; a null rect is nil.
    static func rect(_ value:[String:Any])->CGRect?{
        guard let r=value["rect"] as? [NSNumber],r.count==4 else{return nil}
        return CGRect(x:r[0].doubleValue,y:r[1].doubleValue,width:r[2].doubleValue,height:r[3].doubleValue)
    }
}

/// Where the window under a close-up has gone. A drag is waited out: the shift
/// is reported once, after the window holds still for one more look.
struct WindowFollow:Equatable{
    private var held:CGPoint,last:CGPoint
    init(at origin:CGPoint){held=origin;last=origin}
    mutating func see(_ origin:CGPoint)->CGVector?{
        if origin != last{last=origin;return nil}
        guard origin != held else{return nil}
        defer{held=origin}
        return CGVector(dx:origin.x-held.x,dy:origin.y-held.y)
    }
}

/// What part of one monitor the phone sees: all of it, what she asked to zoom on,
/// or a close-up of what Pilot just marked.
enum Framing:Equatable{
    case whole,asked(CGRect),marked(CGRect)
    var part:CGRect?{
        switch self{
        case .whole:return nil
        case .asked(let part),.marked(let part):return part
        }
    }
    /// Pilot marked something on this monitor. What already shows it stays.
    /// A drawing is watched whole; anything else gets a close-up.
    func afterMark(_ mark:CGRect,drawing:Bool,on display:CGRect)->Framing{
        if let part,part.contains(mark){return self}
        if drawing{return .whole}
        return ZoomCrop.around(mark,in:display).map(Framing.marked) ?? .whole
    }
    /// Work went on at a point on this monitor. A mark's close-up that would hide
    /// it gives way; a zoom she asked for does not.
    func afterWork(at point:CGPoint)->Framing{
        if case .marked(let part)=self,!part.contains(point){return .whole}
        return self
    }
}
