// Offline transcript sequencing. No mic, network, or desktop actions.
import Foundation
private final class Events:@unchecked Sendable {
    var all=[(UInt64,Bool,String,Double)]()
    func record(_ id:UInt64,_ final:Bool,_ text:String,_ end:Double){ all.append((id,final,text,end)) }
    var final:[String]{all.filter{$0.1}.map{$0.2}}
}
@main enum SpeechSequenceChecks {
    static func main()throws {
        for s in ["What do I use that for?", "Move that.", "Read that", "How many are there?", "Zoom in?", "Should I type A?"] {
            precondition(!SpeechSequence.incomplete(s))
        }
        for s in ["Make sure that","Remember that","Open Calendar and", "Change this to","Send me a list of","Can you find a?","Could you show me the?"]{
            precondition(SpeechSequence.incomplete(s))
        }
        let events=Events()
        let voice=SpeechSequence{events.record($0,$1,$2,$3)}
        func send(_ words:String, _ n:UInt64, _ final:Bool=true)throws{
            try voice.deliver(.init(id:n,words:words,end:Double(n)),final:final)
        }
        try send("Draft a notice that says.",1)
        precondition(events.final.isEmpty)
        try send("Families",2,false)
        voice.finishPause() // Cannot finalize a new partial.
        precondition(events.final.isEmpty)
        try send("Families should arrive at",2)
        try send("Three.",3,false)
        try send("Three thirty.",3)
        precondition(events.final==["Draft a notice that says Families should arrive at Three thirty."])
        precondition(events.all.allSatisfy{$0.0==1})
        try send("Open Calendar.",4)
        precondition(events.final.last=="Open Calendar.")
        try send("Open Photos and",5)
        try send("Stop.",6,false)
        precondition(events.all.last?.2=="Stop." && events.all.last?.1==false)
        try send("Stop.",6)
        try send("Now say hello to.",7)
        voice.finishPause()
        voice.finishPause()
        precondition(events.final.suffix(2)==["Stop.","Now say hello to."])
        try send("Change the name to",8)
        do {
            try send(String(repeating:"a",count:3898),9)
            fatalError("Oversize continuation was accepted")
        } catch SpeechIssue.tooLong {}
        let fresh=SpeechSequence{events.record($0,$1,$2,$3)}
        try fresh.deliver(.init(id:100,words:"Read the title",end:105),final:true)
        precondition(events.all.last?.0==100 && events.final.last=="Read the title")
        try fresh.deliver(.init(id:101,words:"Can you find a?",end:106),final:true)
        precondition(events.all.last?.0==100)
        try fresh.deliver(.init(id:102,words:"Red square at the bottom.",end:111),final:true)
        precondition(events.all.last?.0==101 && events.final.last=="Can you find a Red square at the bottom.")
        print("PASS. Confirmed continuations, stable id, volatile replacement, complete commands, Stop, flush once, length, new session.")
    }
}
