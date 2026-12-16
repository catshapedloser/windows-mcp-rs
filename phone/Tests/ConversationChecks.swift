import Foundation

@main struct ConversationChecks {
    static func main(){
        var host=PhoneQuestions(), phone=PhoneHistory()
        host.begin(wire:811,question:"Summarize the report.")
        host.begin(wire:950,question:"What is five times six?")
        phone.receive(turn:host.current,answer:host.answer("30"))
        precondition(host.isOlder(811) && !host.isOlder(950))
        let earlier=host.answer("Two requests need parts.",wire:811)!
        phone.receive(turn:host.current,answer:earlier)
        phone.receive(turn:host.current,answer:earlier)
        precondition(phone.entries.map(\.id)==[1,2] && phone.earlier==[earlier])
        precondition(phone.earlier.first?.question=="Summarize the report.")
        phone.receive(turn:1,answer:host.answer("Out of date",wire:811))
        precondition(phone.entries.last?.text=="30" && phone.earlier.first?.text==earlier.text)
        phone.receive(turn:3,answer:nil)
        precondition(phone.earlier.count==2)
        for n in 3...1200 {
            host.begin(wire:UInt64(n+2000),question:"Request \(n)")
            phone.receive(turn:n,answer:host.answer("Answer \(n)"))
        }
        precondition(phone.entries.count==24 && phone.earlier.count==23 && phone.entries.first?.id==1177)
        precondition(host.answer("Too late",wire:811)==nil)
        phone.receive(turn:1200,answer:earlier)
        precondition(phone.entries.first?.id==1177)
        phone.receive(turn:nil,answer:nil)
        precondition(phone.current==1200)
        phone=PhoneHistory()
        precondition(phone.earlier.isEmpty && phone.entries.isEmpty)
        var receipts=PhoneQuestions(),timing=TurnClock()
        let when=ContinuousClock.now
        var measured=PhoneQuestions()
        measured.begin(wire:801,question:"Test",now:when)
        let work=measured.settle("Updated",result:.applied,controlMicros:64_200,now:when.advanced(by:.milliseconds(105)))!
        precondition(work.macMillis==105 && work.controlMillis==64)
        precondition(work.timingDescription=="Mac took 105 ms, including 64 ms for controls")
        var invalid=work
        invalid.controlMillis=1000
        precondition(invalid.timingDescription=="Mac took 105 ms")
        invalid.macMillis=Int.max
        precondition(invalid.timingDescription==nil)
        let encoded=try! JSONEncoder().encode(work)
        precondition((try? JSONDecoder().decode(RemoteAnswer.self,from:encoded))==work)
        measured.begin(wire:802,question:"Test",now:when.advanced(by:.seconds(4)))
        let stopped=measured.settle("Blocked",result:.blocked,controlMicros:3_000_000,now:when.advanced(by:.seconds(5)))!
        precondition(stopped.macMillis==1000 && stopped.controlMillis==nil)
        let a=timing.start("Again",after:0,numbered:true,now:when)!
        receipts.begin(wire:200,question:"Again",ticket:a)
        precondition(receipts.owns(200) && !receipts.owns(201))
        let blocked=receipts.settle("No window",result:.blocked)!
        precondition(!receipts.active && !receipts.owns(200) && receipts.latest==blocked)
        precondition(receipts.settle("Unrelated click",result:.applied)==nil && receipts.latest==blocked)
        receipts.begin(wire:201,question:"Again",ticket:a)
        precondition(receipts.current==1 && !receipts.active)
        let b=timing.start("Again",after:1,numbered:true,now:when.advanced(by:.milliseconds(200)))!
        receipts.begin(wire:202,question:"Again",ticket:b)
        let done=receipts.settle("New answer",result:.applied)!
        timing.receive(turn:2,question:"Again",ticket:b,answer:done,now:when.advanced(by:.milliseconds(290)))
        timing.receive(turn:2,question:"Again",ticket:b,answer:blocked,now:when.advanced(by:.milliseconds(370)))
        precondition(timing.elapsed==[1:370,2:90] && !timing.pending)
        phone.receive(turn:2,answer:done)
        phone.receive(turn:2,answer:blocked)
        phone.receive(turn:2,answer:RemoteAnswer(id:1,question:"Again",text:"Click"))
        precondition(phone.entries==[blocked,done] && phone.earlier==[blocked])
        precondition((try? JSONDecoder().decode(RemoteAnswer.self,from:Data(#"{"id":5,"question":"Legacy","text":"Yes"}"#.utf8)))?.result==nil)
        var live=PhoneHistory()
        live.receive(turn:1,answer:nil,pending:"Draw a train")
        live.receive(turn:1,answer:nil,pending:"Drawing")
        live.receive(turn:2,answer:nil,pending:"Give it a red roof")
        precondition(live.earlier.count==1 && live.earlier[0].question=="Draw a train")
        precondition(live.earlier[0].result == .interrupted && live.entries.isEmpty)
        let actual=RemoteAnswer(id:1,question:"Draw a train",text:"Previous drawing saved.",result:.applied)
        live.receive(turn:2,answer:actual)
        precondition(live.earlier==[actual])
        for i in 3...500 {live.receive(turn:i,answer:nil,pending:"Revise it")}
        precondition(live.earlier.count==23 && live.earlier.first?.id==477 && live.earlier.last?.id==499)
        print("Numbered replies, duplicate messages, late failures and backward compatibility passed.")
        print("1200 turns, delayed answer, duplicate, stale packet, cap, old protocol and disconnect passed")
    }
}
