import Foundation

@main struct TaskStageChecks{
    static func main(){
        var assertions = 0
        func check(_ valid:Bool, _ message:String) {
            assertions += 1
            precondition(valid,message)
        }
        for _ in 0..<100 {
            var policy=TaskViewPolicy()
            for status:RemoteViewState? in [nil,.permission,.setup,.locked,.starting,.live]{
                check(!policy.request(status,paired:true),"no automatic access")
            }
            check(!policy.request(.control,paired:false),"no temporary promotion")
            check(policy.received(.live,active:true) == .maskAndClose,"old status cannot start video")
            check(policy.request(.control,paired:true),"automatic with typed task")
            check(!policy.request(.control,paired:true),"do not repeat a request")
            check(policy.received(.control,active:true) == .present && policy.waitingForFrame,"race with app state")
            check(policy.received(.starting,active:true) == .present && policy.waitingForFrame,"wait for frame")
            check(policy.received(.live,active:true) == .present && policy.waitingForFrame,"live status is not a frame")
            policy.firstFrame()
            check(policy.state == .showing,"first frame")
            check(policy.close(manual:true),"end view")
            check(policy.received(.live,active:true) == .maskAndClose,"stale live")
            check(!policy.request(.preview,paired:true),"respect End view")
            policy.reset(keeping:true)
            check(!policy.request(.preview,paired:true),"respect End view after reconnect")
            check(policy.request(.preview,paired:true,explicit:true),"explicit resume")
            check(policy.received(.starting,active:true) == .present,"starting")
            check(policy.received(.preview,active:true) == .failed,"one failed view")
            check(!policy.request(.preview,paired:true),"no automatic capture retry loop")
            check(policy.request(.preview,paired:true,explicit:true),"manual retry")
            policy.timedOut()
            check(!policy.request(.preview,paired:true),"no retry after first frame timeout")
            policy.reset(keeping:false)
            check(policy.request(.preview,paired:true),"different device")
            check(policy.close(manual:false),"close in flight when app goes inactive")
            check(policy.received(.starting,active:false) == .maskAndClose,"ignore late status")
            check(policy.received(.live,active:true) == .maskAndClose,"no view on foreground")
            check(policy.request(.control,paired:true),"next actual direction")
            check(policy.received(.locked,active:true) == .present && !policy.inView,"lock ends view")
        }
        let content=String(repeating:"Unrequested draft text. ",count:120)
        var state=RemoteStatus(device:"Lab",state:"Pilot tasks",activity:"Codex",note:content,prompt:"Make a draft",
                               reply:content,canSave:false,canShorten:false,tasksOnly:false,model:"",canDirect:true,canControl:false,
                               aspect:1.6,quality:"",media:true,agents:[],models:[],turn:4,processing:true)
        var item=RemoteAnswer(id:4,question:state.prompt,text:content,result:.applied)
        func read(_ pending:Bool=false)->TaskStage{TaskStage.read(state,pending:pending,latest:item)}
        check(read(true).phase == .delivering,"pending starts immediately")
        check(read().title=="On it" && read().detail==nil,"no model output in progress")
        state.note="Writing in TextEdit"
        check(read().title=="Writing in TextEdit","actual task")
        state.activity="A short piece of a draft";state.note="Second fragment"
        check(read().title=="On it","never turn fragments into progress")
        state.processing=false;state.activity="Saved in TextEdit"
        check(read().phase == .applied && read().detail==nil,"no output when complete")
        check(read().standby=="Ready for the next step","do not reset a finished step to the first prompt")
        state.activity="Button pressed"
        check(read().title=="Button pressed" && read().detail==nil,"receipt from a verified button press only")
        item.result = .answer
        check(read().phase == .answer && read().detail==nil,"answer is not a completed action")
        item=RemoteAnswer(id:4,question:state.prompt,text:"Which document should I open?",result:.answer)
        check(read().phase == .question && read().detail==item.text,"surface a short clarification")
        item=RemoteAnswer(id:4,question:state.prompt,text:"The window closed.\n"+content,result:.blocked)
        check(read().phase == .blocked && read().detail=="The window closed.","failure reason")
        item=RemoteAnswer(id:4,question:state.prompt,text:"I couldn’t find one button with that name. Nothing was pressed. "+content,result:.blocked)
        check(read().detail=="I couldn’t match a single button. Nothing was pressed.","unmatched button leaves the app alone")
        item=RemoteAnswer(id:4,question:state.prompt,text:"I need one visible window matching the app you named.",result:.blocked)
        check(read().detail=="I need one visible window for that app.","ambiguous target needs a concise reason")
        item=RemoteAnswer(id:4,question:state.prompt,text:content,result:.blocked)
        check(read().detail?.contains(content) == false,"no model fragment on failure")
        item=RemoteAnswer(id:4,question:state.prompt,text:"Here is the draft. Are you available?",result:.answer)
        check(read().phase == .answer && read().detail==nil,"a draft ending in a question stays in details")
        item.result = .applied
        state.activity="An unsolicited title"
        check(read().title=="Done" && read().detail==nil,"unknown completed labels stay private")
        item.result = .interrupted
        check(read().phase == .interrupted,"interrupted work")
        state.turn=5
        check(read().phase == .ready,"ignore old task")
        print("TaskStage checks", assertions)
    }
}
