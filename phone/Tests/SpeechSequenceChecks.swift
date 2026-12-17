// Offline transcript sequencing. No mic, network, or desktop actions.
import Foundation
private final class Events:@unchecked Sendable {
    var all=[(UInt64,Bool,String,Double)]()
    func record(_ id:UInt64,_ final:Bool,_ text:String,_ end:Double){ all.append((id,final,text,end)) }
    var final:[String]{all.filter{$0.1}.map{$0.2}}
}
@main enum SpeechSequenceChecks {
    static func main()throws {
        var calm=RoomNoise(),loud=RoomNoise(),verdicts=(Bool?.none,Bool?.none)
        for i in 0..<120{
            // Talk every other half second, over silence in one room and music in the other.
            let talking=(i/10)%2==0
            verdicts.0=calm.hear(talking ? 0.08:0.001,seconds:0.05) ?? verdicts.0
            verdicts.1=loud.hear(talking ? 0.09:0.03,seconds:0.05) ?? verdicts.1
        }
        precondition(verdicts.0==false,"talk in a quiet room is not noise")
        precondition(verdicts.1==true,"music under talk is")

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
        // Thinking noises are never a request, and never lead one.
        for s in ["Um","Uh, um.","Hmm.","So","Oh."]{precondition(SpeechSequence.incomplete(s) && SpeechSequence.filler(s))}
        precondition(!SpeechSequence.filler("Um open Notes") && !SpeechSequence.filler("OK"))
        // A verb with nothing named waits for what it is aimed at.
        for s in ["Click.","Um, open up.","Highlight","Type"]{precondition(SpeechSequence.incomplete(s) && SpeechSequence.trailingOff(s))}
        for s in ["Stop.","Send","Go","Close","Scroll","Open Notes","Click send."]{precondition(!SpeechSequence.incomplete(s))}
        // Sentences that stopped partway are held for the rest of them.
        for s in ["Anything wrong with","Actually, get in my...","Any phones or.. Actually, just.","Can you go to my tab and see if there's...","Open the ticket from my"]{
            precondition(SpeechSequence.incomplete(s))
        }
        for s in ["Go to the lobby scanner ticket.","Delete all my drafts.","Can you see what Jordan needs?"]{
            precondition(!SpeechSequence.incomplete(s))
        }
        let quiet=Events()
        let thinking=SpeechSequence{quiet.record($0,$1,$2,$3)}
        try thinking.deliver(.init(id:200,words:"Um...",end:1),final:true)
        thinking.finishPause()
        precondition(quiet.all.isEmpty)
        try thinking.deliver(.init(id:201,words:"Um...",end:2),final:true)
        try thinking.deliver(.init(id:202,words:"Open the ticket board.",end:3),final:true)
        precondition(quiet.final==["Open the ticket board."])
        // The end of speech: the fast ear going quiet beats waiting on the sure words.
        func settles(_ heard:String,_ early:String)->Double{
            var settle=Settle(),t=0.0
            while t<12{if settle.over(heard,early:early,at:t){return t};t+=0.05}
            return 99
        }
        precondition(abs(settles("Open the ticket board.","Open the ticket board")-0.7)<0.11)
        precondition(abs(settles("Open the ticket board.","")-1.3)<0.11)
        precondition(abs(settles("Open the board and","Open the board and")-6)<0.11)
        // A particle at the end is a short wait, a dangling word a long one.
        precondition(SpeechSequence.trailingOff("Open the ticket from my") && SpeechSequence.trailingOff("if there's..."))
        precondition(!SpeechSequence.trailingOff("Turn dark mode on") && !SpeechSequence.trailingOff("Send it to her"))
        precondition(!SpeechSequence.incomplete("Send it to her"))
        precondition(abs(settles("","go to the scanner ticket")-0.7)<0.11)
        print("PASS. Confirmed continuations, stable id, volatile replacement, complete commands, Stop, flush once, length, new session.")
    }
}
