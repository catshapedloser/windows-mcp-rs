import Foundation
import CoreGraphics

/// Keep only the latest geometry while starting a new view. Do not hold a
/// dictionary that could contain labels, private text or another task's data.
struct StreamAction {
    let kind:ActionFocus.Kind
    let point:CGPoint
    let rect:CGRect?
    let at:TimeInterval
    /// The monitor an action lands on; nil when it says nothing about one.
    static func display(_ phase:String,_ value:[String:Any])->CGDirectDisplayID?{
        guard let action=StreamAction(phase,value,target:.display(0),now:0) else{return nil}
        var id=CGDirectDisplayID(),count:UInt32=0
        return CGGetDisplaysWithPoint(action.point,1,&id,&count) == .success && count>0 ? id:nil
    }
    init?(_ phase:String,_ value:[String:Any],target:RemoteScreen,now:TimeInterval){
        guard let kind=ActionFocus.Kind(rawValue:phase),
              value["private"] as? Bool != true,
              let p=value["point"] as? [NSNumber],p.count==2,
              p.allSatisfy({$0.doubleValue.isFinite}) else{return nil}
        if case .window(let id,let pid)=target{
            guard (value["window"] as? NSNumber)?.uint64Value==UInt64(id),
                  (value["pid"] as? NSNumber)?.int64Value==Int64(pid) else{return nil}
        }
        self.kind=kind;at=now
        point=CGPoint(x:p[0].doubleValue,y:p[1].doubleValue)
        if let r=value["rect"] as? [NSNumber],r.count==4,r.allSatisfy({$0.doubleValue.isFinite}){
            rect=CGRect(x:r[0].doubleValue,y:r[1].doubleValue,width:r[2].doubleValue,height:r[3].doubleValue)
        }else{rect=nil}
    }
}

enum StreamActions {
    case off, opening(RemoteScreen,StreamAction?), live(RemoteScreen)
    var enabled:Bool{if case .off=self{return false};return true}
    mutating func observe(_ phase:String,_ value:[String:Any],now:TimeInterval)->StreamAction?{
        switch self{
        case .off:return nil
        case .opening(let target,_):
            if let action=StreamAction(phase,value,target:target,now:now){
                self = .opening(target,action)
            }
            return nil
        case .live(let target):return StreamAction(phase,value,target:target,now:now)
        }
    }
    mutating func begin(_ screen:RemoteScreen,now:TimeInterval)->StreamAction?{
        guard case .opening(let target,let pending)=self,screen==target else{return nil}
        self = .live(screen)
        guard let pending,(0...0.75).contains(now-pending.at) else{return nil}
        return pending
    }
}
