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
        // UF-14: bare transitive verbs, dangling quantifiers, and breath-split continuations.
        for s in ["Pick.","Summarize.","Compare","Find me the top","Pick the first"]{
            precondition(SpeechSequence.incomplete(s))
        }
        let stitchEvents=Events()
        let stitcher=SpeechSequence{stitchEvents.record($0,$1,$2,$3)}
        try stitcher.deliver(.init(id:300,words:"Find me the top picks.",end:10.0),final:true)
        try stitcher.deliver(.init(id:301,words:"for this week and put them in Notes.",end:10.55),final:true)
        precondition(stitchEvents.final.last=="Find me the top picks for this week and put them in Notes.")
        precondition(stitchEvents.all.last?.0==300)
        // Long silence expires the continuation window.
        try stitcher.deliver(.init(id:302,words:"and highlight row 12.",end:15.0),final:true)
        precondition(stitchEvents.final.last=="and highlight row 12." && stitchEvents.all.last?.0==302)
        // Instant stop clears buffered continuation state immediately.
        try stitcher.deliver(.init(id:303,words:"Pick.",end:16.0),final:true)
        try stitcher.deliver(.init(id:304,words:"Undo",end:16.2),final:true)
        precondition(stitchEvents.final.last=="Undo" && stitchEvents.all.last?.0==304)
        // UF-16: full-duplex acoustic echo guard + instant 0 ms barge-in pierce.
        let bargeEvents = Events()
        let guarded = SpeechSequence { bargeEvents.record($0, $1, $2, $3) }
        var ttsCutCount = 0
        guarded.echoGuard.onTtsStarted("I found three unread messages in Mail. Say stop anytime.")
        let dEcho = try guarded.deliverGuarded(
            .init(id: 400, words: "found three unread messages in Mail", end: 1.0),
            final: true,
            micAboveTtsRatio: Float.nan,
            onCutTts: { ttsCutCount += 1 }
        )
        if case .suppressSelfEcho(let pct) = dEcho {
            precondition(pct >= 90)
        } else {
            fatalError("Expected suppressSelfEcho, got \(dEcho)")
        }
        precondition(bargeEvents.all.isEmpty && ttsCutCount == 0)
        let dStop = try guarded.deliverGuarded(
            .init(id: 401, words: "stop", end: 1.1),
            final: true,
            micAboveTtsRatio: 1.0,
            onCutTts: { ttsCutCount += 1 }
        )
        precondition(dStop == .cutTtsAndExecuteImmediate(command: "stop"))
        precondition(ttsCutCount == 1 && bargeEvents.final.last == "stop")
        guarded.echoGuard.onTtsStarted("Opening the quarterly spreadsheet in Microsoft Excel now.")
        let dSteer = try guarded.deliverGuarded(
            .init(id: 402, words: "actually open Numbers instead", end: 2.0),
            final: true,
            micAboveTtsRatio: 1.4,
            onCutTts: { ttsCutCount += 1 }
        )
        precondition(dSteer == .cutTtsAndSteer(hudBadge: "Listening..."))
        precondition(ttsCutCount == 2 && bargeEvents.final.last == "actually open Numbers instead")
        guarded.echoGuard.onTtsStarted("Saved draft to Notes.")
        guarded.echoGuard.onTtsEnded(at: 3.0)
        let dTail = try guarded.deliverGuarded(
            .init(id: 403, words: "saved draft to notes", end: 3.25),
            final: true,
            micAboveTtsRatio: 0.9
        )
        if case .suppressSelfEcho = dTail {} else { fatalError("Expected reverb-tail echo suppression") }
        let dAfter = try guarded.deliverGuarded(
            .init(id: 404, words: "saved draft to notes", end: 3.45),
            final: true,
            micAboveTtsRatio: 0.9
        )
        precondition(dAfter == .passThrough && bargeEvents.final.last == "saved draft to notes")
        // Aligned stream clock + leading control-word pierce vs mid-sentence echo + HUD badge callback.
        var bargeBadges: [String] = []
        guarded.advanceClock(to: 5.0)
        guarded.notifyTtsStarted("I won't stop reading your inbox until finished.")
        let dMidEcho = try guarded.deliverGuarded(
            .init(id: 405, words: "I won't stop", end: 5.1),
            final: true,
            micAboveTtsRatio: 1.0,
            onCutTts: { ttsCutCount += 1 },
            onBargeIn: { bargeBadges.append($0) }
        )
        if case .suppressSelfEcho = dMidEcho {} else { fatalError("Expected mid-sentence echo suppression") }
        let dLeadPierce = try guarded.deliverGuarded(
            .init(id: 406, words: "stop open Safari", end: 5.2),
            final: true,
            micAboveTtsRatio: 1.0,
            onCutTts: { ttsCutCount += 1 },
            onBargeIn: { bargeBadges.append($0) }
        )
        precondition(dLeadPierce == .cutTtsAndExecuteImmediate(command: "stop open safari"))
        precondition(ttsCutCount == 3 && bargeBadges == ["Listening..."])
        guarded.advanceClock(to: 6.0)
        guarded.notifyTtsStarted("Finished checking inbox.")
        guarded.advanceClock(to: 6.5)
        guarded.notifyTtsEnded()
        let dAlignedTail = try guarded.deliverGuarded(
            .init(id: 407, words: "finished checking inbox", end: 6.7),
            final: true,
            micAboveTtsRatio: 1.0
        )
        if case .suppressSelfEcho = dAlignedTail {} else { fatalError("Expected aligned-clock tail suppression") }
        let dAlignedAfter = try guarded.deliverGuarded(
            .init(id: 408, words: "finished checking inbox", end: 6.95),
            final: true,
            micAboveTtsRatio: 1.0
        )
        precondition(dAlignedAfter == .passThrough)
        // UF-21: adaptive voice pacing arbiter (chime on rapid/media/focus, terse clamp, never-silenced urgent alerts).
        let p = guarded.voicePacing
        let dCalm = p.decide(.init(
            nowMs: 10_000,
            safety: .undoable,
            draftMessage: "Saved the quarterly draft in Notes cleanly for later review today."
        ))
        precondition(dCalm == .terseSpoken(text: "Saved the quarterly draft in Notes cleanly"))
        let dAntiNag = p.decide(.init(nowMs: 11_000, safety: .undoable, draftMessage: "Done."))
        precondition(dAntiNag == .silentChimeOnly(reason: "anti_nag_cooldown"))
        let dRapid = p.decide(.init(nowMs: 20_000, safety: .undoable, gapSinceLastCmdMs: 1_200, draftMessage: "Done."))
        precondition(dRapid == .silentChimeOnly(reason: "rapid_tempo_chime"))
        let dMedia = p.decide(.init(nowMs: 30_000, safety: .free, mediaPlaying: true, draftMessage: "Done."))
        precondition(dMedia == .silentChimeOnly(reason: "media_playing_non_urgent"))
        let dCommit = p.decide(.init(
            nowMs: 31_000,
            safety: .committing,
            mediaPlaying: true,
            focusQuietMode: true,
            countdownSeconds: 5,
            draftMessage: "Sending email to Sam in 5 seconds. Say stop to cancel."
        ))
        precondition(dCommit == .urgentSpokenAlert(countdownSeconds: 5, text: "Sending email to Sam in 5 seconds. Say stop to cancel."))
        let dFail = p.decide(.init(
            nowMs: 32_000,
            safety: .undoable,
            outcomeFailed: true,
            focusQuietMode: true,
            draftMessage: "Could not find Export button."
        ))
        precondition(dFail == .urgentSpokenAlert(countdownSeconds: nil, text: "Could not find Export button."))
        print("PASS. Confirmed continuations, stable id, volatile replacement, complete commands, Stop, flush once, length, new session, UF-14 stitch, UF-16 echo guard, UF-21 voice pacing.")
    }
}
