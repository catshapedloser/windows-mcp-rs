import Foundation
// swiftc phone/Shared/PhoneControlState.swift phone/Tests/PhoneControlChecks.swift -o /tmp/checks && /tmp/checks
@main struct PhoneControlChecks{
    static var failures=0
    static func check(_ ok:Bool,_ what:String){
        if !ok{failures+=1;print("FAILED: "+what)}
    }
    static func main(){
        func run(_ events:[PhoneControlState.Event],from start:PhoneControlState = .off)->PhoneControlState{
            events.reduce(start){$0.after($1)}
        }
        check(run([.turnedOn]) == .starting,"on starts")
        check(run([.turnedOn,.waitingForUnlock]) == .locked,"locked is asked for")
        check(run([.turnedOn,.waitingForUnlock,.serving("Duo")]) == .on("Duo"),"unlocking finishes")
        check(run([.turnedOn,.serving("Duo"),.ended]) == .stopped("The connection to the iPhone ended."),"a lost runner is said")
        check(run([.turnedOn,.failed("why"),.turnedOn]) == .starting,"stopped can start again")
        check(run([.turnedOn,.turnedOff,.serving("Duo")]) == .off,"late words are ignored")
        check(run([.turnedOn,.serving("Duo"),.turnedOn]) == .on("Duo"),"on twice changes nothing")
        check(!PhoneControlState.stopped("x").switchedOn && PhoneControlState.locked.switchedOn,"the switch follows")

        check(PhoneControlState.event(said:"waiting: unlock Pat’s iPhone") == .waitingForUnlock,"unlock line")
        check(PhoneControlState.event(said:"Hands is up on Pat’s iPhone") == .serving("Pat’s iPhone"),"up line")
        check(PhoneControlState.event(said:"starting the runner") == nil,"progress is not an event")
        check(PhoneControlState.event(said:"hands: no iPhone can be reached. Unlock it") == .failed("This Mac cannot reach your iPhone. Plug it in, or unlock it on the same Wi-Fi."),"unreachable")

        check(PhoneRoute.task(in:"On my phone, open Maps") == "open Maps","comma form")
        check(PhoneRoute.task(in:"please on the iPhone set a timer") == "set a timer","polite form")
        check(PhoneRoute.task(in:"what is the best app on my phone") == "what is the best app","any request naming the phone goes there")
        check(PhoneRoute.task(in:"can you open Discord on my phone for me") == "open Discord","trailing filler")
        check(PhoneRoute.task(in:"Hey Pilot, on my phone open Discord") == "open Discord","the report, spoken")
        check(PhoneRoute.task(in:"open Discord on my iPhone and go to the first channel") == "open Discord and go to the first channel","named in the middle")
        check(PhoneRoute.task(in:"open Discord on the phone") == "open Discord","the phone")
        check(PhoneRoute.task(in:"take a note while I am on the phone with Sam") == nil,"a call is not a target")
        check(PhoneRoute.task(in:"on my phonebill add a row") == nil,"not a longer word")
        check(PhoneRoute.read("open Maps",state:.on("Duo"),busy:false) == .mac,"plain words stay")
        check(PhoneRoute.read("on my phone open Maps",state:.on("Duo"),busy:false) == .phone("open Maps"),"goes to the phone")
        check(PhoneRoute.read("on my phone open Maps",state:.off,busy:false) == .start("open Maps"),"off starts it, then does it")
        check(PhoneRoute.read("open Notes on my iPhone Duo.",state:.off,busy:false) == .start("open Notes"),"the phone can come last")
        check(PhoneRoute.task(in:"On my iPhone Duo, open Maps") == "open Maps","the Duo by name")
        check(PhoneRoute.task(in:"control my phone and open Notes") == "open Notes","turn on and do")
        check(PhoneRoute.task(in:"use my phone to check the weather") == "check the weather","use it to")
        check(PhoneRoute.task(in:"write a note saying call me on my phone") == nil,"a quoted message stays on the Mac")
        check(PhoneRoute.task(in:"use my phone number for the form") == nil,"a phone number is not the phone")
        check(PhoneRoute.read("on my phone open Maps",state:.on("Duo"),busy:true) == .phone("open Maps"),"busy still goes to the phone")
        check(PhoneRoute.read("open Maps",state:.off,busy:false,picked:true) == .start("open Maps"),"My iPhone picked")
        check(PhoneRoute.read("what is the time",state:.on("Duo"),busy:false,picked:true) == .phone("what is the time"),"nothing picked for the phone reaches the Mac")
        check(PhoneRoute.read("never mind",state:.on("Duo"),busy:true) == .cancel,"drop it")
        check(PhoneRoute.read("never mind",state:.on("Duo"),busy:false) == .mac,"nothing to drop")
        check(PhoneRoute.turn(in:"hey pilot, turn on phone control please") == true,"spoken setup")

        var line=PhoneLine<String>()
        let now=Date()
        check(line.ask("a",at:now)==nil,"first ask")
        if case .run("a")=line.take(at:now){}else{check(false,"runs")}
        check(line.ask("b",at:now)==nil && line.ask("c",at:now)=="b","only the newest waits")
        if case .none=line.take(at:now){}else{check(false,"one at a time")}
        line.finished()
        if case .run("c")=line.take(at:now){}else{check(false,"then the next")}
        _=line.ask("d",at:now);line.finished()
        if case .stale("d")=line.take(at:now.addingTimeInterval(91)){}else{check(false,"stale is dropped")}
        _=line.ask("e",at:now)
        check(line.clear()=="e" && line.next==nil,"cancel")

        check(PhoneRoute.read("Control my iPhone Duo.",state:.off,busy:false) == .turn(true),"spoken turn on")
        check(PhoneRoute.read(PhoneControlState.turnOnWords,state:.stopped("x"),busy:false) == .turn(true),"the button's words")
        check(PhoneRoute.read("stop controlling my phone",state:.on("Duo"),busy:true) == .turn(false),"spoken turn off")
        check(PhoneRoute.read("control my phone bill in the spreadsheet",state:.off,busy:false) == .mac,"a longer sentence is a Mac task")
        check(PhoneControlState.stopped(PhoneControlState.unreachable).code == "cable","unreachable asks for the cable")
        check(PhoneControlState.offers("cable") && !PhoneControlState.offers("on") && !PhoneControlState.offers(nil),"when the button shows")
        print(failures==0 ? "phone control checks passed":"\(failures) failed")
        if failures>0{fatalError()}
    }
}
