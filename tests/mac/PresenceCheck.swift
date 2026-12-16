import Foundation

// The line under the orb, without a window or a microphone.
// swiftc companion/Presence.swift tests/mac/PresenceCheck.swift -o /tmp/presence && /tmp/presence
@main struct PresenceCheck {
    static var failed=0
    static func run(_ start:Presence,_ events:[Presence.Event],_ end:Presence,_ name:String){
        let got=events.reduce(start){$0.after($1)}
        if got != end{failed+=1;print("FAIL \(name): \(got), wanted \(end)")}
    }
    static func main(){
        run(.idle,[.heard("open"),.heard("open notes"),.started("open notes"),.settled("Notes opened"),.expired],.idle,"a spoken request")
        run(.working("open notes"),[.report("App opened")],.working("open notes"),"progress never covers her words")
        run(.hearing("and then"),[.report("Ready"),.settled("Notes opened")],.hearing("and then"),"a late receipt never cuts her off")
        run(.idle,[.settled("Notes opened")],.idle,"a stale result stays gone")
        run(.working("sum these"),[.settled("")],.idle,"a quiet ending")
        run(.hearing("um"),[.dropped],.idle,"speech with no request")
        run(.working("x"),[.dropped],.working("x"),"the mic closing keeps the run")
        for held in [Presence.paused,.stopped]{
            run(held,[.heard("go"),.started("go"),.report("Ready"),.settled("Done"),.expired,.dropped],held,"held stays held")
            run(held,[.resume],.idle,"resume releases")
        }
        run(.working("x"),[.stop],.stopped,"stop from a run")
        run(.hearing("x"),[.pause],.paused,"pause while talking")
        run(.said("x"),[.resume],.said("x"),"resume only releases a hold")

        func line(_ state:Presence,_ wanted:String,mic:Presence.Mic = .off,slow:Bool=false){
            let got=state.line(mic:mic,slow:slow)
            if got != wanted{failed+=1;print("FAIL line: \(got), wanted \(wanted)")}
        }
        line(.idle,"Ready")
        line(.idle,"Listening",mic:.listening)
        line(.idle,"Connecting",mic:.starting,slow:true)
        line(.paused,"Paused",mic:.listening)
        line(.hearing("open the budget sheet and add up the second column"),"Listening",mic:.listening)
        line(.working("open notes"),"Got it")
        line(.working("open notes",step:"Typing"),"Typing")
        line(.said("Notes\n  opened"),"Notes opened")
        if Presence.resultSeconds("Done")<6 || Presence.resultSeconds(String(repeating:"a",count:600))>14{failed+=1;print("FAIL reading time")}
        print(failed==0 ? "presence checks passed":"\(failed) failed")
        exit(failed==0 ? 0:1)
    }
}
