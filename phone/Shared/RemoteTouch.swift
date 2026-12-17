import Foundation
import CoreGraphics

/// One touch on the picture, as the Mac should act on it.
struct RemotePoint:Codable,Sendable{
    /// Nil is a plain click, which is all an older build knows.
    enum Act:String,Codable,Sendable{case second,menu,down,drag,up}
    let x:Double,y:Double
    let count:Int
    let frame:UInt64
    var act:Act?=nil
    var valid:Bool{x.isFinite && y.isFinite && (0...1).contains(x) && (0...1).contains(y) && (1...2).contains(count)}
}

/// Two quick taps on one spot. The first goes out at once, so a single click
/// never waits to see whether another follows.
struct TapPair{
    private var last:(spot:CGPoint,time:Double)?
    mutating func isSecond(_ spot:CGPoint,at time:Double,reach:CGFloat)->Bool{
        if let last,time-last.time<0.32,hypot(spot.x-last.spot.x,spot.y-last.spot.y)<=reach{
            self.last=nil;return true
        }
        last=(spot,time);return false
    }
    mutating func clear(){last=nil}
}

/// A finger held on the picture. Lifted in place it asks for the menu; moved
/// first, it drags.
struct HeldTouch{
    struct Step:Equatable{let act:RemotePoint.Act;let spot:CGPoint}
    private enum State{case idle,held(CGPoint),dragging(CGPoint)}
    private var state=State.idle
    var dragging:CGPoint?{if case .dragging(let spot)=state{return spot};return nil}
    mutating func press(_ spot:CGPoint){state = .held(spot)}
    mutating func move(_ spot:CGPoint,slop:CGFloat)->[Step]{
        switch state{
        case .idle:return []
        case .held(let start):
            guard hypot(spot.x-start.x,spot.y-start.y)>slop else{return []}
            state = .dragging(spot)
            return [.init(act:.down,spot:start),.init(act:.drag,spot:spot)]
        case .dragging:
            state = .dragging(spot)
            return [.init(act:.drag,spot:spot)]
        }
    }
    mutating func lift(_ spot:CGPoint)->[Step]{
        defer{state = .idle}
        switch state{
        case .idle:return []
        case .held(let start):return [.init(act:.menu,spot:start)]
        case .dragging:return [.init(act:.up,spot:spot)]
        }
    }
    /// The system took the touch away: let go where the finger last was, and
    /// open no menu.
    mutating func cancel()->[Step]{
        defer{state = .idle}
        if case .dragging(let spot)=state{return [.init(act:.up,spot:spot)]}
        return []
    }
}
