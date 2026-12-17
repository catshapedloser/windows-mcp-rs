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
    /// The engine's `{"phase":"zoom","rect":[x,y,w,h]}`; a null rect is nil.
    static func rect(_ value:[String:Any])->CGRect?{
        guard let r=value["rect"] as? [NSNumber],r.count==4 else{return nil}
        return CGRect(x:r[0].doubleValue,y:r[1].doubleValue,width:r[2].doubleValue,height:r[3].doubleValue)
    }
}
