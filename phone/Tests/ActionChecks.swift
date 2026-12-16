import Foundation
import CoreGraphics

@main struct ActionChecks{
    private static var failures=[String]()
    private static var checked=0
    static func verify(_ name:String,_ result:Bool){
        checked+=1
        if !result && failures.count<12{failures.append(name)}
    }
    static func main() throws{
        let display=CGRect(x:-1820,y:300,width:1440,height:960)
        let unit=CGRect(x:0,y:0,width:1,height:1)
        let active=CGRect(x:-1710,y:437,width:191,height:36)
        let center=CGPoint(x:active.midX,y:active.midY)
        verify("outside window",ActionFocus(id:1,kind:.click,point:.zero,rect:active,inside:display)==nil)
        verify("invalid ID",ActionFocus(id:0,kind:.click,point:center,rect:active,inside:display)==nil)
        verify("missing frame",ActionFocus(id:2,kind:.click,point:center,rect:active,inside:.zero)==nil)
        verify("bad coordinates",ActionFocus(id:1,kind:.click,point:.init(x:CGFloat.nan,y:500),rect:nil,inside:display)==nil)
        let original=ActionFocus(id:1,kind:.typing,point:center,rect:active,inside:display)!
        let data=try JSONEncoder().encode(original)
        let record=try JSONSerialization.jsonObject(with:data) as! [String:Any]
        verify("geometry only",Set(record.keys)==Set(["id","kind","x","y","width","height","pointX","pointY"]))
        verify("point in control",original.area.contains(original.point))
        verify("same after wire",try JSONDecoder().decode(ActionFocus.self,from:data)==original)
        let mark=RemoteMark(id:UUID(),shape:.ring,rect:active,inside:display)!
        let encoded=try JSONEncoder().encode(mark)
        let keys=try JSONSerialization.jsonObject(with:encoded) as! [String:Any]
        verify("no window information",Set(keys.keys)==Set(["id","shape","x","y","width","height"]))
        verify("persistent after wire",try JSONDecoder().decode(RemoteMark.self,from:encoded)==mark)
        verify("clipped guide never shown",RemoteMark(id:UUID(),shape:.ring,rect:active.offsetBy(dx:-120,dy:0),inside:display)==nil)
        verify("outside surface rejected",RemoteMark(id:UUID(),shape:.brackets,rect:active,inside:unit)==nil)
        verify("empty surface rejected",mark.frame(in:.zero)==nil)
        let half=mark.frame(in:.init(width:720,height:480))!
        verify("resized to fitted preview",abs(half.minX-55)<0.001 && abs(half.minY-68.5)<0.001 && abs(half.width-95.5)<0.001)
        var sequence=ActionSequence(cue:original,time:1)
        let again=ActionFocus(id:2,kind:.typing,point:center,rect:active,inside:display)!
        sequence=ActionSequence(cue:again,time:1.04,previous:sequence)
        verify("same field stays put",sequence.earlier.isEmpty)
        for i in 3...12{
            let p=CGPoint(x:display.minX+CGFloat(i*93),y:display.minY+210)
            let next=ActionFocus(id:UInt64(i),kind:.click,point:p,rect:nil,inside:display)!
            sequence=ActionSequence(cue:next,time:1+Double(i)*0.03,previous:sequence)
            verify("bounded trail",sequence.earlier.count<=4)
        }
        verify("keeps last four",sequence.earlier.map(\.id)==[8,9,10,11])
        let reading=ActionFocus(id:13,kind:.reading,point:center,rect:active,inside:display)!
        verify("read starts clean",ActionSequence(cue:reading,time:1.4,previous:sequence).earlier.isEmpty)
        let later=ActionFocus(id:13,kind:.typing,point:center,rect:active,inside:display)!
        verify("elapsed",ActionSequence(cue:later,time:2.1,previous:sequence).earlier.isEmpty)
        verify("reset IDs",ActionSequence(cue:original,time:1.38,previous:sequence).earlier.isEmpty)
        var previous=ActionPose.fit
        for x in [0.0,1,3,74,360,735,1368,1439]{
            for y in [0.0,1,3,70,400,790,959]{
                let p=CGPoint(x:display.minX+x,y:display.minY+y)
                for kind in [ActionFocus.Kind.click,.typing,.reading,.drag,.navigating]{
                    guard let cue=ActionFocus(id:5,kind:kind,point:p,rect:active,inside:display) else{
                        verify("lost edge",false);continue
                    }
                    verify("clipped",unit.contains(cue.area))
                    let target=ActionPose.target(cue)
                    let point=CGPoint(x:cue.point.x*target.scale-target.dx,y:cue.point.y*target.scale-target.dy)
                    verify("tap visible",unit.contains(point))
                    verify("limited zoom",target.scale>=1 && target.scale<=3)
                    for i in 0...20{
                        let step=previous.towards(target,Double(i)/20)
                        verify("no black border",step.dx >= -0.00001 && step.dx<=step.scale-0.99999 &&
                               step.dy >= -0.00001 && step.dy<=step.scale-0.99999)
                    }
                    previous=target
                }
            }
        }
        let single=CGRect(x:0,y:0,width:230,height:408)
        let key=CGRect(x:165,y:174,width:46,height:46)
        let button=ActionFocus(id:21,kind:.click,point:CGPoint(x:key.midX,y:key.midY),rect:key,inside:single)!
        let phoneWindow=ActionViewport(size:.init(width:640,height:480),aspect:230.0/408)
        verify("keep surroundings of a legible control",ActionPose.target(button,in:phoneWindow) == .fit)
        let wide=ActionViewport(size:.init(width:387,height:608),aspect:16.0/9)
        let smallKey=ActionFocus(id:22,kind:.click,point:center,rect:active,inside:display)!
        verify("small desktop control still magnifies",ActionPose.target(smallKey,in:wide).scale>2)
        for phone in [CGSize(width:352,height:619),CGSize(width:653,height:293),CGSize(width:456,height:268),CGSize(width:744,height:794)]{
            for aspect in [16.0/9,1.0,9.0/16,2.8,0.21]{
                let v=ActionViewport(size:phone,aspect:aspect)
                verify("desktop proportions", abs(v.fitted.width/v.fitted.height-aspect)<0.00001)
                for x in [0.001,0.25,0.50,0.86,0.999]{
                    for y in [0.001,0.15,0.5,0.95,0.999]{
                        let spot=CGPoint(x:display.minX+x*display.width,y:display.minY+y*display.height)
                        let cue=ActionFocus(id:12,kind:.typing,point:spot,rect:nil,inside:display)!
                        let target=ActionPose.target(cue,in:v)
                        let center=v.center(at:target.scale)
                        let p=CGPoint(x:center.x+(x-0.5)*target.scale*v.fitted.width-target.dx*phone.width,
                                      y:center.y+(y-0.5)*target.scale*v.fitted.height-target.dy*phone.height)
                        verify("real target on phone",CGRect(origin:.zero,size:phone).contains(p))
                        for i in 0...10{
                            let pose=v.bounded(ActionPose.fit.towards(target,Double(i)/10))
                            verify("no overscroll",pose.dx>=0 && pose.dy>=0 &&
                                 pose.dx<=max(0,v.width*pose.scale-1)+1e-6 &&
                                 pose.dy<=max(0,v.height*pose.scale-1)+1e-6)
                        }
                    }
                }
            }
        }
        let sample:[String:Any]=["passed":failures.isEmpty,"checks":checked,"failures":failures]
        print(String(decoding:try JSONSerialization.data(withJSONObject:sample,options:.sortedKeys),as:UTF8.self))
        if !failures.isEmpty{exit(2)}
    }
}
