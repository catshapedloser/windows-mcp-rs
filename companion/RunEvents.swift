import Foundation

@MainActor extension RunMonitor {
    func packet(_ v:[String:Any]){
        guard let phase=v["phase"] as? String else{return}
        // No ambient pointer events. Only tagged events from the current
        // companion request can be attached to a run.
        let wire=((v["request_id"] ?? v["id"]) as? NSNumber)?.uint64Value ?? 0
        guard wire>0,let run=data(wire), !run.state.done else{return}
        func field(_ key:String)->String{RunPrivacy.identifier(v[key] as? String ?? "")}
        let detail=v["detail"] as? String ?? ""
        let body=v["body"] as? String ?? ""
        if let micros=(v["elapsed_us"] as? NSNumber)?.uint64Value {
            note(wire,.timing,"Local \(micros/1000) ms",once:true)
        }
        switch phase{
        case "run_step":
            let action=field("action")
            switch field("step"){
            case "provider":note(wire,.received,action)
            case "context":note(wire,.permission,action)
            case "unavailable":finish(wire,.blocked,action)
            case "inspected":note(wire,.inspection,action)
            case "attempt":note(wire,.attempt,action)
            case "done":note(wire,.attempt,"\(action) returned ok")
            case "verified":note(wire,.evidence,action)
            case "failed":note(wire,.noEffect,action)
            case "route":path(wire,action)
            case "summary":note(wire,.timing,action)
            default:break
            }
        case "model_used":
            let api=(v["payer"] as? [String:Any])?["api"] as? Bool
            model(wire,field("model"),effort:field("effort"),route:field("task"),source:field("source"),
                  paid:api.map{$0 ? "API key":"plan"} ?? "")
        case "action_receipt":
            note(wire,v["verified"] as? Bool==true ? .evidence:.noEffect,field("action"))
        case "steered":note(wire,.redirected)
        // A newer request took this job over, and its answer arrives there.
        case "superseded":finish(wire,.interrupted,"Folded into your next request.")
        case "codex":
            switch field("state"){
            case "failed","expired","offline":finish(wire,.blocked,detail)
            case "working":note(wire,.working,once:true)
            default:break
            }
        case "window_read":note(wire,.inspection,"Window shared")
        case "window_ended":note(wire,.warning,"Live view ended")
        case "reading","typing","click","drag","navigating":note(wire,.action,phase)
        case "queued":note(wire,.queued)
        case "pending_instruction":note(wire,.warning,"Instruction held until a provider connects.")
        case "review","codex_review","excel_access":note(wire,.permission,"Review needed")
        case "artifact_error","failed":finish(wire,.blocked,detail.isEmpty ? body:detail)
        case "interrupted":finish(wire,.interrupted)
        case "point_result","press_result","form_result":
            let ok=v["ok"] as? Bool==true
            let action=phase=="point_result" ? "Highlight":phase=="press_result" ? "Press":"Form"
            path(wire,"Local "+action)
            note(wire,ok ? .evidence:.noEffect,action)
            finish(wire,ok ? .changed:.blocked,ok ? action:body,response:ok ? body:"")
        case "complete" where field("route")=="local":
            path(wire,"Local "+field("operation"))
            let existing=v["already_open"] as? Bool==true
            note(wire,.evidence,existing ? "Already open":"Application receipt")
            finish(wire,existing ? .read:.changed,detail)
        case "calculation":
            path(wire,"Local calculation");finish(wire,.answer,response:body)
        case "codex_text":
            note(wire,.first,once:true)
            guard v["final"] as? Bool==true else{return}
            let applied=v["mark_shown"] as? Bool==true || v["control_result"] as? String != nil ||
                (v["saved_note"] as? [String:Any])?["stored"] as? String != nil
            if applied{note(wire,.evidence,"Control or document receipt")}
            let proof=field("evidence")
            let state:PilotRun.State=applied || proof=="changed" ? .changed:proof=="read" ? .read:.answer
            finish(wire,state,response:body)
        default:break
        }
    }
}
