import AppKit

/// The microphone stays local. The signed-in CLI receives final instructions.
/// Only content requested by the current task is eligible for a tool result.
enum AgentMode:Equatable {
    case local,connecting,ready,working,review(String)
    var connected:Bool{self != .local}
    var active:Bool{
        switch self{case .working,.review:return true;default:return false}
    }
}
@MainActor extension Controller{
    func attachAccount(_ menu:NSMenu) {
        let sub=NSMenu()
        let route=NSMenuItem(title:"Agents",action:nil,keyEquivalent:"")
        route.submenu=sub;menu.addItem(route);sub.autoenablesItems=false
        func add(_ s:String,_ action:Selector?=nil)->NSMenuItem{
            let row=NSMenuItem(title:s,action:action,keyEquivalent:"")
            row.target=self
            sub.addItem(row);return row
        }
        codexItem=add("Use my ChatGPT plan",#selector(connectCodex))
        codexItem.toolTip="Use the signed in Codex CLI for requests Pilot cannot handle locally."
        lastAnswer=add("Show last answer",#selector(recallAgent))
        lastAnswer.isEnabled=false
        sub.addItem(.separator())
        _=add("Manage agents…",#selector(openAgents))
        connectAllItem=add("Connect installed agents",#selector(connectAll))
        for (name,label) in AgentDirectory.names{
            let item=add("Add Pilot to "+label,#selector(addClient(_:)))
            item.representedObject=name
            registrationItems[name]=item
        }
        sub.addItem(.separator())
        _=add("Save MCP settings…",#selector(exportSettings))
        _=add("Save fleet settings…",#selector(exportFleet))
        sub.addItem(.separator())
        let remove=NSMenuItem(title:"Remove Pilot",action:nil,keyEquivalent:"")
        let links=NSMenu();links.autoenablesItems=false
        for (name,label) in AgentDirectory.names{
            let row=NSMenuItem(title:"From "+label,action:#selector(removeClient(_:)),keyEquivalent:"")
            row.target=self;row.representedObject=name;links.addItem(row)
            removalItems[name]=row
        }
        remove.submenu=links;sub.addItem(remove)
        models.book.checkLinks={ [weak self] in self?.checkAgentLinks() }
        models.book.addAll={ [weak self] in self?.connectAll() }
        models.book.change={ [weak self] name,remove in self?.register(name,remove:remove) }
        models.directory.changed={ [weak self] in self?.syncAgentMenu() }
        syncAgentMenu()
    }
    func syncAgentMenu(){
        models.syncDirectory()
        let directory=models.directory
        connectAllItem?.isEnabled = !directory.busy && !directory.candidates.isEmpty
        for (name,label) in AgentDirectory.names{
            let state=models.directory.entry(name)
            let button=registrationItems[name]
            button?.title=state.canAdd ? "Add Pilot to "+label:label+"   ·   "+state.addTitle
            button?.isEnabled=state.canAdd && !directory.busy
            button?.isHidden=state.registration == .missing && state.live==0 && !state.connected
            removalItems[name]?.isHidden = !state.canRemove
            button?.toolTip=state.details
            removalItems[name]?.isEnabled=state.canRemove && !directory.busy
        }
    }
    func agentMode(_ next:AgentMode){
        agent=next
        models.agent(next)
        codexItem.title=next.connected ? "Disconnect ChatGPT":"Use my ChatGPT plan"
        codexItem.state=next.connected ? .on:.off
        awaitProvider()
        if next == .local {cloudText="";showingAgent=false;lastAnswer.isEnabled=false}
    }
    @objc func connectCodex(){
        guard connected,!presence.held else{update("Pilot paused","Resume first");return}
        if agent.connected {localOnly()} else {enableChat()}
    }
    func endAgentReview(allow:Bool){
        guard case let .review(token)=agent else{return}
        wire.send(["kind":"codex_review","token":token,"allow":allow])
        agentMode(.working)
        if showingAgent{shelf.clear();replies.clear(self);showingAgent=false}
        update(payer.product,allow ? "Sharing this excerpt":"Nothing shared")
    }
    @objc private func recallAgent(){
        if documentTask.last != nil{documentTask.show(self,mirror:false);return}
        guard !cloudText.isEmpty,!presence.held else{return}
        if !visible{toggle()}
        endAgentReview(allow:false)
        showingAgent=true
        writing.detach()
        showDraft(payer.product,payer.product,cloudText,final:agent == .ready,mirror:false)
    }
    func handleAgent(_ packet:[String:Any])->Bool{
        let phase=packet["phase"] as? String ?? ""
        switch phase{
        case "hold":
            let state=packet["state"] as? String ?? ""
            countdown.tell(packet)
            if state=="held"{update("Held","Nothing was done")}
        case "action_receipt":
            // The specific tool reports a step. Completion belongs to the turn.
            if packet["verified"] as? Bool==true{
                switch packet["action"] as? String{
                case "open":update("App opened","Checking the request")
                case "storage","clear_cache":update("Disk checked","Reading the result")
                case "search","preview","screen":update("Reading","Checking the result")
                default:break
                }
            }
        case "window_view":
            update(packet["live"] as? Bool==true ? "Watching":"Reading","Selected window only")
            hud.react(.reading)
        case "window_wait":
            update("Watching","Waiting for a change")
            hud.react(.reading)
        case "window_ended":
            update("View ended",packet["detail"] as? String ?? "Window closed")
        case "window_read":
            replies.viewChanged(packet)
            let count=packet["frames"] as? Int ?? 0
            update("Reading",count==1 ? "One frame shared":"\(count) frames shared")
            if count==1 || packet["direct"] as? Bool==false,
               let first=(packet["avoid"] as? [[NSNumber]])?.first,first.count==4 {
                let bounds=first.map{CGFloat($0.doubleValue)}
                if bounds.allSatisfy({$0.isFinite && abs($0)<100000}),bounds[2]>0,bounds[3]>0{
                    let center=[bounds[0]+bounds[2]*0.5,bounds[1]+bounds[3]*0.5]
                    showMotion("reading",["point":center,"rect":bounds])
                    finishMotion()
                }
            }
            hud.react(.reading)
        case "display_command":
            let action=packet["action"] as? String
            let ok:Bool,label:String
            switch action{
            case "expand":
                label="Opened on Mac"
                if !presence.held && workSession.phase.available && (documentTask.last != nil || !cloudText.isEmpty){
                    recallAgent()
                    ok=shelf.isVisible
                }else{ok=false}
            case "pin":
                label="Pinned";ok=guides.lastGroup(.keep)
            case "clear_last":
                label="Cleared";ok=guides.lastGroup(.dismiss)
            case "clear_all":
                label="Cleared"
                let visible=guides.marks.contains{$0.until>CACurrentMediaTime()}
                guides.clear();replies.clear(self)
                ok=visible && guides.surfaces.isEmpty
            default:return true
            }
            let empty=action=="expand" ? "No answer to open":"Nothing visible"
            let detail=ok && action=="pin" ? "Say “clear that”":"On this Mac"
            phone.finish(ok ? label:empty,ok ? label:empty,ok ? .applied:.blocked)
            update(ok ? label:empty,detail)
            hud.react(ok ? .done:.puzzled);idle()
        case "provider_status":
            providers.discovered(self,packet)
        case "choose_agent":
            if diagnostics.enabled && CommandLine.arguments.contains("--model-test") {
                return true
            }
            if packet["on"] as? Bool==true {
                let pref = packet["preference"] as? [String:Any]
                if let pref { models.load(["preference": pref]) }
                enableChat(preference: pref, sendInstruction: packet["instruction"] as? String)
            } else {
                localOnly()
            }
        case "pending_instruction":
            if packet["preference"] != nil{models.load(packet)}
            if let text=packet["instruction"] as? String {providers.present(self,text)}
        case "show_models":
            let target=(packet["client"] as? String).flatMap(ModelPanel.Provider.fromClient) ?? .codex
            if packet["preference"] != nil {models.load(packet)}
            if !diagnostics.enabled && workSession.phase.available {models.show(target,focus:false)}
            else if diagnostics.enabled {models.chooseProvider(target)}
            if target == .claude,let alias=packet["model"] as? String{
                models.stageClaude(model:alias,effort:packet["effort"] as? String ?? "")
                update("Claude","Confirm in Models")
            }
            if let why=packet["detail"] as? String {update("Models",why)}
        case "selection_error":
            models.selectionFailed(packet["detail"] as? String ?? "Couldn’t apply that model.")
            phone.finish("Check model",packet["detail"] as? String ?? "Choose a listed model.",.blocked)
            update("Check model",packet["detail"] as? String ?? "Choose a listed model")
            hud.react(.puzzled)
        case "model_catalog","model_stats":
            models.load(packet)
            if phase=="model_catalog"{providers.currentName=models.selectedName}
        case "model_feedback":
            models.load(packet)
            update("Model history",packet["detail"] as? String ?? "");idle()
        case "preference":
            models.load(packet)
            let values=packet["preference"] as? [String:Any]
            let name=values?["model"] as? String ?? ""
            let effort=values?["effort"] as? String ?? ""
            let billing=values?["billing"] as? String ?? "auto"
            let provider=values?["provider"] as? String ?? ""
            if packet["confirmed"] as? Bool==true || values != nil {
                providers.currentName=models.selectedName
                if let values,!providers.save(model:values){
                    models.selectionFailed("Available for this session. Couldn't save your choice.")
                }
            }
            if agent.active{return true}
            let title:String
            if !name.isEmpty { title = Payer.spoken(name) }
            else if !provider.isEmpty && provider != "auto" { title = provider.capitalized }
            else { title = "Automatic" }
            var tags=[String]()
            if billing == "api" { tags.append("API key") }
            else if billing == "plan" { tags.append("Plan") }
            if !effort.isEmpty { tags.append(effort) }
            let detail = agent.connected
                ? (tags.isEmpty ? "Next task" : "Next task - " + tags.joined(separator:" - "))
                : (tags.isEmpty ? "Connecting..." : tags.joined(separator:" - "))
            update(title, detail)
            hud.react(.done);idle()
        case "model_used":
            replies.viewChanged(nil)
            documentTask.cancel()
            models.load(packet)
            usingModel=[payer.name,packet["effort"] as? String ?? "",payer.source].filter{!$0.isEmpty}.joined(separator:" · ")
            phone.usingProvider(usingModel)
            picked(packet)
        case "codex":
            let mode=packet["state"] as? String ?? ""
            let detail=packet["detail"] as? String ?? ""
            switch mode{
            case "connecting":agentMode(.connecting);update("Connecting",detail)
            case "offline":
                if case .review=agent{shelf.clear()}
                if showingAgent{replies.clear(self)}
                agentMode(.local)
                providers.offline(detail)
                phone.finish("Local only",detail,.blocked)
                if detail != "Disconnected"{models.detected(false)}
                update("Local only",detail)
                hud.react(detail=="Disconnected" ? .ready:.puzzled)
            case "ready":
                agentMode(.ready)
                models.detected(true)
                let isLocalEngine = detail.lowercased().contains("holo")
                    || detail.lowercased().contains("local")
                    || detail.lowercased().contains("this mac")
                    || providers.choice.provider == "local"
                let targetStartup:Providers.Startup = isLocalEngine ? .local : .automatic
                let remembered = isLocalEngine && providers.choice.startup == .local
                    ? true
                    : providers.save(targetStartup)
                update(payer.product+" ready",remembered ? providers.currentName:"For this session")
                hud.react(.done);idle()
            case "quiet":
                // A filler sound or a thank you: nothing to show and nothing failed.
                agentMode(.ready)
                if let wire=(packet["request_id"] as? NSNumber)?.uint64Value{RunMonitor.shared.finish(wire,.answer,"Nothing to do")}
                phone.finish("Ready","",.applied)
                update("Ready","");idle()
            case "working":
                if case .review=agent{shelf.clear();showingAgent=true}
                agentMode(.working)
                update(payer.product,detail);hud.react(.thinking)
                if detail.hasPrefix("Asking ") || ["Preparing form","Opening TextEdit","Writing in TextEdit"].contains(detail) {
                    showingAgent = !phone.ownsTask(packet)
                    cloudText="";lastAnswer.isEnabled=false;writing.detach()
                    if showingAgent{replies.begin(self)}else{replies.clear(self)}
                }
            case "expired","failed":
                if case .review=agent{shelf.clear()}
                if showingAgent{replies.clear(self);showingAgent=false}
                agentMode(mode=="expired" ? .working:.ready)
                // The model's own words say why better than a fixed verdict.
                let said=packet["say"] as? String ?? ""
                let shown=said.isEmpty ? detail:said
                if mode=="failed"{
                    phone.finish("Check result",shown,.blocked)
                    if !phone.presentingOnPhone,!shown.isEmpty,visible,workSession.phase.available,!diagnostics.enabled{
                        replies.present(self,title:"Check result",text:shown,final:true)
                    }
                }
                update(mode=="failed" ? "Check result":payer.product,shown);hud.react(.puzzled)
            default:break
            }
        case "note_progress":
            if agent.active && phone.ownsTask(packet){phone.writing()}
        case "codex_text":
            guard agent.active,let body=packet["body"] as? String else{return true}
            if case .review=agent{return true}
            let final=packet["final"] as? Bool==true
            cloudText=body;lastAnswer.isEnabled = !body.isEmpty
            if final,let note=packet["saved_note"] as? [String:Any],
               let store=note["stored"] as? String,["editor","copy"].contains(store) {
                let editor=store=="editor"
                let title=editor ? "Saved in TextEdit":"Copy saved by Pilot"
                let excerpt=note["excerpt"] as? String ?? ""
                let file=note["name"] as? String ?? ""
                let name=file.isEmpty || body.contains(file) ? "":file
                let brief=[body,name,excerpt].filter{!$0.isEmpty}.joined(separator:"\n\n")
                cloudText=brief
                let remote=phone.ownsTask(packet)
                phone.finish(title,brief,.applied)
                agentMode(.ready)
                showingAgent=false
                if !remote{replies.present(self,title:title,text:body,final:true)}
                update(editor ? "Draft saved":"Copy saved",editor ? "TextEdit":"In Pilot")
                hud.react(.done,force:true)
                finishMotion()
                idle()
                return true
            }
            if final,packet["mark_shown"] as? Bool==true{
                // The anchored callout is already the answer. A second
                // bubble would take the next pin or dismiss command.
                phone.finish("Marked",body,.applied)
                agentMode(.ready);showingAgent=false
                update("Marked","Say “Clear that”")
                hud.react(.done,force:true);finishMotion();idle()
                return true
            }
            let remote=phone.ownsTask(packet)
            if final{
                if let result=packet["control_result"] as? String {
                    phone.finish(result=="calculated" ? "Checked in Calculator":"Control changed",body,.applied)
                }else{phone.answer(body)}
                agentMode(.ready)
            }
            if remote {
                if final{
                    showingAgent=false
                    update(packet["control_result"]==nil ? "Answer ready":"Done","On your iPhone")
                    hud.react(.done);finishMotion();idle()
                }
                return true
            }
            if showingAgent{
                // Words for a question are the result. After an action the
                // result is on screen already, so the note stays small.
                replies.present(self,title:usingModel.isEmpty ? "ChatGPT":usingModel,text:body,final:final)
                if final{update("Answer ready","From Codex");hud.react(.done);idle()}
            }
        case "codex_review":
            guard agent.active,let token=packet["token"] as? String,let body=packet["body"] as? String else{return true}
            agentMode(.review(token))
            guard visible,workSession.phase.available else{endAgentReview(allow:false);return true}
            showingAgent=true
            writing.detach()
            shelf.showText(packet["title"] as? String ?? "Share with Codex?","Only this text goes to ChatGPT",body,action:false)
            shelf.left.isHidden=false
            shelf.left.label(" Don’t share",icon:"xmark")
            shelf.left.run={ [weak self] in self?.endAgentReview(allow:false) }
            shelf.right.isHidden=false
            shelf.right.label(" Share once",icon:"arrow.up.circle",tint:.pilotSky)
            shelf.right.run={ [weak self] in self?.endAgentReview(allow:true) }
            update("Your call","Check the excerpt")
            hud.react(.puzzled)
            presentShelf()
        default:return false
        }
        return true
    }
}
