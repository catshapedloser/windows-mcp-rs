import Foundation
import CoreGraphics

@main struct StreamActionChecks {
    static func main() {
        // The monitor an action lands on, in global screen points.
        let main=CGDisplayBounds(CGMainDisplayID())
        let middle:[String:Any]=["point":[Double(main.midX),Double(main.midY)]]
        precondition(StreamAction.display("click",middle)==CGMainDisplayID())
        precondition(StreamAction.display("thinking",middle)==nil)
        precondition(StreamAction.display("click",["point":middle["point"]!,"private":true])==nil)
        precondition(StreamAction.display("click",["point":[-90_000.0,-90_000.0]])==nil)
        let screen=RemoteScreen.window(55,124)
        let press:[String:Any]=["window":55,"pid":124,"point":[24,38],"rect":[20,30,60,22]]
        var count=0
        for i in 0..<100 {
            let at=Double(i)
            var state=StreamActions.off
            precondition(!state.enabled && state.observe("click",press,now:at)==nil)
            state = .opening(screen,nil)
            precondition(state.enabled && state.observe("click",press,now:at)==nil)
            precondition(state.observe("typing",press,now:at+0.12)==nil)
            var unrelated=press
            unrelated["pid"]=93
            precondition(state.observe("reading",unrelated,now:at+0.16)==nil)
            precondition(state.begin(.window(55,93),now:at+0.2)==nil)
            precondition(state.begin(screen,now:at+0.25)?.kind == .typing)
            precondition(state.begin(screen,now:at+0.3)==nil)
            precondition(state.observe("click",unrelated,now:at)==nil)
            precondition(state.observe("drag",press,now:at)?.kind == .drag)
            unrelated=press;unrelated["private"]=true
            precondition(state.observe("typing",unrelated,now:at)==nil)
            unrelated=press;unrelated["window"]=42
            precondition(state.observe("click",unrelated,now:at)==nil)
            state = .opening(screen,nil)
            _=state.observe("click",press,now:at)
            precondition(state.begin(screen,now:at+0.8)==nil)
            state = .opening(screen,nil)
            _=state.observe("click",press,now:at)
            state = .off
            precondition(state.begin(screen,now:at+0.3)==nil)
            count+=13
        }
        print("Stream actions",count,"checks passed")
    }
}
