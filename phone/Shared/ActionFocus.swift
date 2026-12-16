import Foundation
import CoreGraphics

/// Geometry in the shared surface only. No app names, labels, typed strings,
/// raw desktop coordinates, or other windows travel with the cue.
struct ActionFocus:Codable,Sendable,Equatable {
    enum Kind:String,Codable,Sendable {case click,typing,drag,reading,navigating}
    let id:UInt64
    let kind:Kind
    let x:Double,y:Double,width:Double,height:Double
    let pointX:Double,pointY:Double
    var valid:Bool{
        id>0 && [x,y,width,height,pointX,pointY].allSatisfy{$0.isFinite && (0...1).contains($0)}
            && width>0 && height>0 && x+width<=1.000001 && y+height<=1.000001
    }
    var area:CGRect{CGRect(x:x,y:y,width:width,height:height)}
    var point:CGPoint{CGPoint(x:pointX,y:pointY)}
    init?(id:UInt64,kind:Kind,point:CGPoint,rect:CGRect?,inside view:CGRect){
        guard id != 0,view.width>0,view.height>0,view.contains(point),
              [view.minX,view.minY,view.width,view.height,point.x,point.y].allSatisfy(\.isFinite) else{return nil}
        let target:CGRect
        if let rect,rect.width>=2,rect.height>=2,rect.insetBy(dx:-1,dy:-1).contains(point),
           [rect.minX,rect.minY,rect.width,rect.height].allSatisfy(\.isFinite),
           rect.width*rect.height<view.width*view.height*0.85{
            target=rect.intersection(view)
        }else{
            let d=min(54,min(view.width,view.height)*0.09)
            target=CGRect(x:point.x-d/2,y:point.y-d/2,width:d,height:d).intersection(view)
        }
        guard target.width>0,target.height>0 else{return nil}
        self.id=id;self.kind=kind
        x=(target.minX-view.minX)/view.width;y=(target.minY-view.minY)/view.height
        width=min(1-x,target.width/view.width);height=min(1-y,target.height/view.height)
        pointX=(point.x-view.minX)/view.width;pointY=(point.y-view.minY)/view.height
        guard valid else{return nil}
    }
}

/// The desktop keeps its own proportions. Portrait phones can use the space
/// above and below a fitted picture when following a detail or pinching.
struct ActionViewport:Equatable,Sendable{
    let size:CGSize
    let fitted:CGSize
    init(size:CGSize,aspect:Double){
        let valid=size.width.isFinite && size.height.isFinite && size.width>0 && size.height>0
        self.size=valid ? size:CGSize(width:1,height:1)
        let ratio=aspect.isFinite && (0.1...10).contains(aspect) ? aspect:1
        let width=min(self.size.width,self.size.height*ratio)
        fitted=CGSize(width:width,height:width/ratio)
    }
    static let unit=ActionViewport(size:.init(width:1,height:1),aspect:1)
    var width:Double{fitted.width/size.width}
    var height:Double{fitted.height/size.height}
    func bounded(_ pose:ActionPose)->ActionPose{
        let z=max(1,min(6,pose.scale))
        return .init(scale:z,dx:min(max(0,z*width-1),max(0,pose.dx)),dy:min(max(0,z*height-1),max(0,pose.dy)))
    }
    func center(at z:CGFloat)->CGPoint{
        CGPoint(x:max(size.width,z*fitted.width)*0.5,y:max(size.height,z*fitted.height)*0.5)
    }
}

/// Translation is measured in viewport units after an aspect-preserving fit.
struct ActionPose:Equatable,Sendable{
    var scale:Double=1
    var dx:Double=0
    var dy:Double=0
    static let fit=ActionPose()
    static func target(_ cue:ActionFocus,in viewport:ActionViewport = .unit)->ActionPose{
        guard cue.valid else{return .fit}
        let cap:Double
        switch cue.kind{
        case .typing:cap=3
        case .click:cap=2.45
        case .reading:cap=2.2
        case .drag,.navigating:cap=1.8
        }
        let w=viewport.width,h=viewport.height
        let range=min(4.5,cap*sqrt(1/min(w,h)))
        // A whole control may already be finger-sized in a single-window
        // share. In that case keep its surrounding work and result visible.
        let shortest=min(cue.width*viewport.fitted.width,cue.height*viewport.fitted.height)
        let readable:Double = switch cue.kind{
        case .typing:54
        case .reading:58
        case .click,.drag,.navigating:46
        }
        let legible=readable/max(0.001,shortest)
        let z=max(1,min(range,legible,0.84/(cue.width*w),0.68/(cue.height*h)))
        return viewport.bounded(.init(scale:z,dx:cue.area.midX*w*z-0.5,dy:cue.area.midY*h*z-0.5))
    }
    func towards(_ b:ActionPose,_ ratio:Double)->ActionPose{
        let v=max(0,min(1,ratio))
        let t=v*v*v*(v*(v*6-15)+10)
        return .init(scale:scale+(b.scale-scale)*t,dx:dx+(b.dx-dx)*t,dy:dy+(b.dy-dy)*t)
    }
}

/// The Mac can finish several AX updates between display refreshes. Remember
/// their positions briefly so the phone can show the whole edit, including
/// the fields that changed before the final button.
struct ActionSequence:Equatable,Sendable{
    let cue:ActionFocus
    let time:TimeInterval
    let started:TimeInterval
    let earlier:[ActionFocus]
    init(cue:ActionFocus,time:TimeInterval,previous:Self?=nil){
        self.cue=cue
        self.time=time
        guard cue.valid,let previous,previous.cue.valid,
              cue.id>previous.cue.id,time>=previous.time,
              time-previous.time<=0.21,time-previous.started<=0.54,
              Self.groups(cue.kind),Self.groups(previous.cue.kind) else{
            started=time;earlier=[];return
        }
        started=previous.started
        earlier=Array((previous.earlier+[previous.cue]).filter{other in
            let overlap=other.area.intersection(cue.area)
            return overlap.isNull || overlap.width*overlap.height <
                0.7*min(other.width*other.height,cue.width*cue.height)
        }.suffix(4))
    }
    private static func groups(_ kind:ActionFocus.Kind)->Bool{kind == .typing || kind == .click}
}

/// A persistent outline is a snapshot of a drawn Mac guide, independent of
/// the short lived click/typing cue and the automatic camera. Every message
/// is complete, so dropped intermediate updates can't leave a stale ring.
struct RemoteMark:Codable,Equatable,Sendable {
    enum Shape:String,Codable,Sendable {case ring,brackets}
    let id:UUID
    let shape:Shape
    let x:Double,y:Double,width:Double,height:Double
    var valid:Bool {
        [x,y,width,height].allSatisfy{$0.isFinite && (0...1).contains($0)}
          && width>0 && height>0 && x+width<=1.000001 && y+height<=1.000001
    }
    init?(id:UUID,shape:Shape,rect:CGRect,inside view:CGRect) {
        guard !view.isEmpty,!rect.isEmpty,rect.width>=2,rect.height>=2,
              view.contains(rect),[view.width,view.height,rect.width,rect.height].allSatisfy(\.isFinite) else{return nil}
        self.id=id;self.shape=shape
        x=(rect.minX-view.minX)/view.width;y=(rect.minY-view.minY)/view.height
        width=min(1-x,rect.width/view.width);height=min(1-y,rect.height/view.height)
        guard valid else{return nil}
    }
    func frame(in size:CGSize)->CGRect?{
        guard valid,size.width>0,size.height>0,size.width.isFinite,size.height.isFinite else{return nil}
        return .init(x:x*size.width,y:y*size.height,width:width*size.width,height:height*size.height)
    }
}
