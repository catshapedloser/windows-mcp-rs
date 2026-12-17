import Foundation
import CoreGraphics

/// swiftc Shared/RemoteTouch.swift Mac/PointerPlan.swift Tests/TouchChecks.swift
@main struct TouchChecks{
    static func main(){
        let a=CGPoint(x:100,y:100),near=CGPoint(x:103,y:101),b=CGPoint(x:160,y:100)

        var taps=TapPair()
        precondition(!taps.isSecond(a,at:1.0,reach:24))
        precondition(taps.isSecond(near,at:1.2,reach:24))
        // A third quick tap starts over instead of being another double.
        precondition(!taps.isSecond(a,at:1.3,reach:24))
        precondition(!taps.isSecond(b,at:1.4,reach:24),"too far")
        precondition(!taps.isSecond(b,at:2.4,reach:24),"too late")

        var held=HeldTouch()
        held.press(a)
        precondition(held.move(near,slop:9).isEmpty,"a resting finger wobbles")
        precondition(held.lift(near)==[.init(act:.menu,spot:a)])
        precondition(held.lift(a).isEmpty)
        held.press(a)
        precondition(held.move(b,slop:9)==[.init(act:.down,spot:a),.init(act:.drag,spot:b)])
        precondition(held.move(a,slop:9)==[.init(act:.drag,spot:a)],"back at the start is still a drag")
        precondition(held.lift(b)==[.init(act:.up,spot:b)])
        precondition(held.dragging==nil)
        held.press(a)
        precondition(held.cancel().isEmpty,"a cancelled hold opens no menu")
        held.press(a);_=held.move(b,slop:9)
        precondition(held.cancel()==[.init(act:.up,spot:b)])

        func events(_ act:RemotePoint.Act?,_ count:Int=1)->[PointerPlan.Event]{
            PointerPlan.events(.init(x:0.5,y:0.5,count:count,frame:1,act:act))
        }
        precondition(events(nil).map(\.type)==[.leftMouseDown,.leftMouseUp])
        precondition(events(nil,2).map(\.click)==[1,1,2,2],"an older phone's double click")
        precondition(events(.second).map(\.click)==[2,2])
        precondition(events(.menu).map(\.type)==[.rightMouseDown,.rightMouseUp])
        precondition(events(.down).map(\.type)==[.leftMouseDown])
        precondition(events(.drag).map(\.type)==[.leftMouseDragged])
        precondition(events(.up).map(\.type)==[.leftMouseUp])

        // A packet from an older phone still reads as a plain click.
        let old=try! JSONDecoder().decode(RemotePoint.self,from:Data(#"{"x":0.5,"y":0.5,"count":2,"frame":9}"#.utf8))
        precondition(old.act==nil && old.valid && old.count==2)
        // An act this build does not know is dropped whole, not read as a click.
        precondition((try? JSONDecoder().decode(RemotePoint.self,from:Data(#"{"x":0.5,"y":0.5,"count":1,"frame":9,"act":"pinch"}"#.utf8)))==nil)
        print("Touch checks passed")
    }
}
