// This file is linked only in the account integration test build.
// The fixture talks to the real installed app server, never an API key.
import AppKit
import QuartzCore

@MainActor final class PlanProbe{
    var started=0.0,first=0.0,end=0.0,selected=0.0
    var model="",effort="",reason="",phase=""
    var requests=0
    var prompt=false
    var views=[Int](),imageCalls=0,viewStarted=0.0,firstVisual=false
    var inspection:URL?
    func reset(){
        first=0;end=0;selected=0;model="";effort="";reason="";requests=0;prompt=false
        views=[];imageCalls=0;viewStarted=0;firstVisual=false
        phase="";started=CACurrentMediaTime()
    }
    func event(_ v:[String:Any]){
        guard started>0 else{return}
        let elapsed=(CACurrentMediaTime()-started)*1000
        switch v["phase"] as? String{
        case "window_view":
            viewStarted=elapsed
            if let inspection{try? "advance".write(to:inspection.appendingPathComponent("change"),atomically:true,encoding:.utf8)}
        case "window_read":
            if v["direct"] as? Bool==true{firstVisual=true}
            imageCalls+=1
            if let numbers=v["sequences"] as? [Int]{views.append(contentsOf:numbers)}
        case "model_used":
            model=v["model"] as? String ?? "";effort=v["effort"] as? String ?? ""
            reason=v["source"] as? String ?? "";requests+=1;selected=elapsed
        case "codex_text":
            if first==0{first=elapsed}
            if v["final"] as? Bool==true{end=elapsed}
        case "codex_review","review","pending_instruction":prompt=true
        case "codex": phase=v["state"] as? String ?? ""
        default:break
        }
    }
}

@MainActor extension Diagnostics{
    /// Matched, alternating test pairs. Never pass the expected result in
    /// the prompt. One model call per case, no alternate billing or retries.
    private func comparePlan(_ app:Controller) async throws {
        let jobs:[(String,String,String,String)]=[
            ("Invoice A12 $26 due, B27 $44 paid, C08 $91 due. Which unpaid ID has the largest balance?","C08","Invoice A23 $29 due, B43 $33 paid, C91 $20 due. Which unpaid ID has the largest balance?","A23"),
            ("Table: T1 12 open; T2 17 paid; T3 9 open. What is the sum of the open values?","21","Table: T8 15 paid; T4 21 open; T5 6 open. What is the sum of the open values?","27"),
            ("Compare the stock table. P1 has 8 needs 11. P2 has 7 needs 12. P3 has 16 needs 1. Which part has the biggest shortage?","P2","Compare the stock table. K4 has 9 needs 17. K5 has 10 needs 9. K6 has 2 needs 5. Which part has the biggest shortage?","K4"),
            ("Analyze the order table. A01 at noon local, D22 at 10 a.m. local, Z53 at 3 p.m. local. Which ID is second?","A01","Analyze the order table. K02 at 2 p.m. local, D12 at 10 a.m. local, P04 at 1 p.m. local. Which ID is second?","P04"),
            ("Compare table entries. Printer cost 70. Shipping 7. Budget 100. What amount remains?","23","Compare table entries. Scanner cost 55. Shipping 9. Budget 90. What amount remains?","26")
        ]
        let choices=[("GPT 6.3 Astra","gpt-6.3-astra"),("GPT 6.2 Sol","gpt-6.2-sol")]
        guard choices.allSatisfy({choice in app.models.choices.contains{$0["id"] as? String==choice.1 && ($0["efforts"] as? [String])?.contains("low")==true}}) else{
            check("paired_catalog",false);return
        }
        let clip=NSPasteboard.general.changeCount
        var samples=[[String:Any]]()
        for (i,job) in jobs.enumerated(){
            let variants=[(job.0,job.1),(job.2,job.3)]
            for j in 0...1{
                guard app.agent == .ready,!app.presence.held else{check("ready",false);return}
                let choice=choices[(i+j)%2]
                let test=variants[j]
                let text="Use \(choice.0) on low to answer this independent question. \(test.0) Reply with the ID or number only, no currency symbol or punctuation."
                plan.reset()
                let editor=app.entry.editor
                editor.stringValue=text
                guard editor.sendAction(editor.action,to:editor.target) else{check("input",false);return}
                var quiet=true
                for _ in 0..<4000{
                    if app.shelf.hasContent || app.shelf.isVisible || app.entry.isVisible || app.models.isVisible || NSApp.keyWindow != nil {quiet=false}
                    if plan.end>0 || plan.prompt || ["offline","failed"].contains(plan.phase) || app.presence.held {break}
                    try await Task.sleep(for:.milliseconds(10))
                }
                let answer=app.cloudText.trimmingCharacters(in:.punctuationCharacters.union(.whitespacesAndNewlines)).uppercased()
                let observed=app.guides.marks.contains{$0.text.uppercased().contains(test.1)}
                let correct=answer==test.1 && observed
                let valid=plan.requests==1 && plan.end>0 && !plan.prompt && plan.model==choice.1 && plan.effort=="low" && quiet && app.guides.safe
                let row:[String:Any]=["task":"analysis","pair":i,"variant":j,"model":plan.model,"effort":plan.effort,"passed":correct,"valid":valid,"choice_ms":plan.selected,"first_ms":plan.first,"total_ms":plan.end]
                samples.append(row)
                info["calibration"]=samples
                let progress=try JSONSerialization.data(withJSONObject:samples,options:[.sortedKeys])
                try progress.write(to:PilotWire.directory.appendingPathComponent("measurements.json"),options:.atomic)
                plan.started=0
                if !valid{check("uninterrupted",false);return}
            }
        }
        check("both_models",samples.count==jobs.count*2)
        check("clipboard_unchanged",clip==NSPasteboard.general.changeCount)
        check("quiet",!phases.contains("codex_review"))
    }
    // Rotate the order for each task. Correctness is determined by
    // independent integer arithmetic, never by another model.
    private func catalogSweep(_ app:Controller)async throws{
        let offered=app.models.choices.compactMap{v->String? in
            guard (v["efforts"] as? [String])?.contains("low")==true else{return nil}
            return v["id"] as? String
        }
        let env=ProcessInfo.processInfo.environment
        guard !offered.isEmpty,offered.count<=12,env["PILOT_CHECKED_IDS"]==offered.joined(separator:",") else{check("same_catalog",false);return}
        var rows=[[String:Any]]()
        let group=Int(env["PILOT_SWEEP_GROUP"] ?? "0") ?? 0
        guard (0...4).contains(group) else{check("known_task",false);return}
        let order=offered.indices.map{j->Int in
            let i=group%2==0 ? j:offered.count-1-j
            return (i+2*group)%offered.count
        }
        for (number,ordinal) in order.enumerated(){
            let id=offered[ordinal]
            guard app.agent == .ready,!app.presence.held else{check("ready",false);return}
            let task:String,body:String,expected:Int
            let x=[4,9,1,6,8,3,7,2,5,10,12,11][number]
            switch group{
            case 1:
                task="overdue amounts"
                body="Invoice table. Row M is \(21+x) due, B is \(x+8) paid, K is \(32+x) due and Z is \(42-x) paid. What is the sum of the due amounts?"
                expected=53+2*x
            case 2:
                task="queue count"
                body="Ticket table. There were \(125+3*x) waiting at the start, \(16+x) came in, \(24+x*2) were resolved, and 3 resolved tickets reopened. What is the final number waiting?"
                expected=120+2*x
            case 3:
                task="longest delay"
                body="Wait time table. A waited \(7+x) minutes, B waited \(15+x) minutes and C waited \(6+x) minutes. The goal is 10 minutes. By how many minutes did the longest wait exceed the goal?"
                expected=5+x
            case 4:
                task="remaining budget"
                body="Budget table. Budget \(300+4*x), equipment \(85+x), labor \(74+2*x), return credit \(9+x). What amount remains in the budget after the credit?"
                expected=150+2*x
            default:
                task="overlapping outages"
                body="Incident table. One service was down 09:02 to 09:17, and another from 09:12 to 09:\(number+21). Count any overlapping minutes just once. How many distinct minutes was at least one service down?"
                expected=19+number
            }
            let query="Use \(id) on low to answer this independent question. \(body) Reply with one integer only."
            let editor=app.entry.editor
            editor.stringValue=query;plan.reset()
            guard editor.sendAction(editor.action,to:editor.target) else{check("input",false);return}
            var quiet=true
            for _ in 0..<4000{
                if app.shelf.hasContent || app.shelf.isVisible || app.models.isVisible || app.entry.isVisible || NSApp.keyWindow != nil {quiet=false}
                if plan.end>0 || plan.prompt || ["offline","failed"].contains(plan.phase) || app.presence.held {break}
                try await Task.sleep(for:.milliseconds(10))
            }
            let answer=app.cloudText.trimmingCharacters(in:.punctuationCharacters.union(.whitespacesAndNewlines))
            let visible=app.guides.marks.contains{ $0.text.trimmingCharacters(in:.whitespacesAndNewlines)==String(expected) }
            let valid=plan.requests==1 && plan.end>0 && !plan.prompt && plan.model==id && plan.effort=="low" && quiet && app.guides.safe
            rows.append(["model":id,"effort":plan.effort,"task":task,"pair":group,"variant":number,"expected":expected,"correct":answer==String(expected),"visible":visible,"valid":valid,"matched":plan.model==id,"choice_ms":plan.selected,"first_ms":plan.first,"total_ms":plan.end,"turns":plan.requests])
            info["sweep"]=rows
            try JSONSerialization.data(withJSONObject:rows,options:[.sortedKeys]).write(to:PilotWire.directory.appendingPathComponent("sweep.json"),options:.atomic)
            plan.started=0
            guard valid else{check("valid",false);return}
        }
        check("all_returned",rows.count==offered.count)
        check("all_correct",rows.allSatisfy{$0["correct"] as? Bool==true})
        check("all_visible",rows.allSatisfy{$0["visible"] as? Bool==true})
    }
    private func watchBoard(_ app:Controller)async throws{
        guard let path=ProcessInfo.processInfo.environment["PILOT_TEST_BOARD"],
              let id=Int32(ProcessInfo.processInfo.environment["PILOT_LIMIT_WINDOW_PID"] ?? ""),
              NSWorkspace.shared.frontmostApplication?.processIdentifier==id else{check("test_window_focus",false);return}
        let folder=URL(fileURLWithPath:path,isDirectory:true)
        let expected=try String(contentsOf:folder.appendingPathComponent("target"),encoding:.utf8)
        let values=expected.split(separator:" ")
        guard values.count==2,values.allSatisfy({$0.count==4 && $0.allSatisfy(\.isNumber)}) else{check("test_numbers",false);return}
        plan.inspection=folder
        let editor=app.entry.editor
        editor.stringValue="Watch this window as it changes. Read the large job number before and after the status changes. Return only the two job numbers, in order, separated by a space."
        plan.reset()
        guard editor.sendAction(editor.action,to:editor.target) else{check("entry",false);return}
        for _ in 0..<2200{
            if NSWorkspace.shared.frontmostApplication?.processIdentifier != id {
                app.stop();check("focus_stayed",false);return
            }
            if plan.end>0 || plan.prompt || app.presence.held || plan.phase=="failed" || plan.phase=="offline"{break}
            try await Task.sleep(for:.milliseconds(20))
        }
        let got=app.cloudText.split(whereSeparator:{!$0.isNumber}).joined(separator:" ")
        check("view_started",plan.viewStarted>0)
        check("two_frames",plan.views.count>=2 && Set(plan.views).count==plan.views.count && plan.views.sorted()==plan.views)
        check("window_changed",FileManager.default.fileExists(atPath:folder.appendingPathComponent("changed").path))
        check("exact_pair",got==expected && plan.end>0)
        check("quiet",!plan.prompt && !app.models.isVisible && !app.providers.hasOffer)
        info["vision"]=["requested":plan.requests,"selection_ms":Int(plan.selected),"started_ms":Int(plan.viewStarted),
            "first_ms":Int(plan.first),"complete_ms":Int(plan.end),"sequences":plan.views,"reads":plan.imageCalls,
            "model":plan.model,"effort":plan.effort,"phase":plan.phase,"attached":plan.firstVisual,"expected":expected,"number_match":got==expected,"observed_numbers":String(got.prefix(40)),
            "answer_characters":app.cloudText.count,"has_unavailable":app.cloudText.lowercased().contains("unable") || app.cloudText.lowercased().contains("couldn")] as [String:Any]
        if plan.end==0{app.stop()}
    }
    func exercisePlan(_ app:Controller)async throws{
        guard ProcessInfo.processInfo.environment["PILOT_INCLUDED_TEST"]=="synthetic-questions",
              await until({app.agent == .ready}),!app.models.choices.isEmpty else{
            check("plan_ready",false);return
        }
        if ProcessInfo.processInfo.environment["PILOT_PROOF_CASE"]=="board" {try await watchBoard(app);return}
        if ProcessInfo.processInfo.environment["PILOT_PROOF_CASE"]=="sweep" {try await catalogSweep(app);return}
        if ProcessInfo.processInfo.environment["PILOT_PROOF_CASE"]=="compare" {try await comparePlan(app);return}
        let clip=NSPasteboard.general.changeCount
        let cases=[
            ("answer","What is the capital of France? Reply with the city only.","PARIS","low"),
            ("excerpt","Please check ticket.txt for the unit code. Return just that code.","ZK817","low"),
            ("table","Which order is still due in the table? A15 paid, K36 paid, R18 due, G93 paid. Return just its ID.","R18","low"),
            ("reasoning","Use Astra on high to work out the order. C follows A. B precedes A. D is last. Return the four letters in order with no spaces or other words.","BACD","high")
        ]
        let folder=PilotWire.directory.appendingPathComponent("sample")
        try "The unit code is ZK817. Quantity two. Parts shelf 17.".write(to:folder.appendingPathComponent("ticket.txt"),atomically:true,encoding:.utf8)
        app.wire.send(["kind":"scope","path":folder.path])
        check("folder",await until({phases.contains("scope")}))
        let selected=ProcessInfo.processInfo.environment["PILOT_PROOF_CASE"]
        for (label,query,want,level) in cases{
            if let selected,selected != label{continue}
            guard !app.presence.held,app.agent == .ready else{check("ready_"+label,false);break}
            let editor=app.entry.editor
            editor.stringValue=query
            plan.reset()
            guard editor.sendAction(editor.action,to:editor.target) else{check("entry_"+label,false);break}
            var quiet=true
            for _ in 0..<4500{
                if app.shelf.hasContent || app.shelf.isVisible || app.models.isVisible || app.entry.isVisible || NSApp.keyWindow != nil {quiet=false}
                if plan.end>0 || plan.prompt || ["offline","failed"].contains(plan.phase) || app.presence.held {break}
                try await Task.sleep(for:.milliseconds(10))
            }
            let actual=app.cloudText.trimmingCharacters(in:.punctuationCharacters.union(.whitespacesAndNewlines)).uppercased()
            let correct=actual==want && plan.requests==1 && plan.end>0
            check(label,correct)
            check(label+"_effort",plan.effort==level)
            if label=="table"{
                check("measured_choice",plan.reason=="Short table checks" && plan.model=="gpt-6.2-sol")
            }
            check(label+"_quiet",quiet && !plan.prompt && app.guides.safe && !app.providers.hasOffer)
            check(label+"_bubble",app.guides.marks.contains{$0.text.uppercased().contains(want)} && !app.guides.surfaces.isEmpty)
            info[label+"_run"]=["model":plan.model,"effort":plan.effort,"selected_ms":plan.selected,"first_ms":plan.first,"total_ms":plan.end,"reason":plan.reason,"state":plan.phase] as [String:Any]
            // Never capture a user's desktop. Only capture this exact isolated
            // process's own, synthetic, already checked answer.
            if correct,let win=app.guides.surfaces.first?.window{
                try await Task.sleep(for:.milliseconds(400))
                try await captureGuide(win,label)
            }
            plan.started=0
            if !correct{break}
        }
        check("clipboard_unchanged",clip==NSPasteboard.general.changeCount)
        check("no_prompt",!phases.contains("codex_review"))
        check("ran_questions",info.keys.contains{$0.hasSuffix("_run")})
    }
}
