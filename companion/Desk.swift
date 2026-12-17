import AppKit

@MainActor extension Controller {
    func attachDesk(){
        writing.changed={ [weak self] item,attached in self?.showWritten(item,attached) }
        writing.reopened={ [weak self] item in
            self?.showDraft(item.title,item.note,item.body,final:true,mirror:false)
        }
        shelf.expand.fire={ [weak self] in self?.dismissDesk() }
        shelf.selected={ [weak self] n in self?.instruct("Preview number \(n+1)") }
        hud.orb.dropFolder={ [weak self] folder in self?.useFolder(folder) }
    }
    @objc func pickFolder(){
        guard connected else {reconnect();return}
        let picker=NSOpenPanel()
        picker.prompt="Use this folder"
        picker.message="Pilot searches file names here until you release the folder or quit. You choose what to read."
        picker.canChooseDirectories=true
        picker.canChooseFiles=false
        picker.allowsMultipleSelection=false
        picker.canCreateDirectories=false
        picker.begin{[weak self] result in
            if result == .OK,let folder=picker.url{self?.useFolder(folder)}
        }
    }
    func useFolder(_ folder:URL){
        guard connected,folder.isFileURL else{return}
        cancelWriter()
        dismissDesk()
        documentTask.cancel();documentTask.folder=folder
        wire.send(["kind":"scope","path":folder.path])
        update("Reading file names",folder.lastPathComponent)
        hud.react(.reading)
    }
    @objc func releaseFolder(){
        cancelWriter()
        dismissDesk()
        documentTask.cancel();documentTask.folder=nil
        wire.send(["kind":"scope"])
        releaseItem.isEnabled=false
    }
    func instruct(_ text:String,id:UInt64=DispatchTime.now().uptimeNanoseconds,fromPhone:Bool=false,onPhone:Bool=false){
        guard !text.isEmpty else{return}
        if KillSwitch.heard(text){killSwitch();return}
        if !fromPhone {
            switch text.trimmingCharacters(in:.whitespacesAndNewlines).lowercased(){
            case "pilot settings","open pilot settings","show pilot settings":openSettings();return
            case "pilot privacy","open pilot privacy":settings(.privacy);return
            case "show pilot devices","pilot devices":settings(.devices);return
            default:break
            }
        }
        if !fromPhone,Replies.asksAgain(text),replies.again(self){return}
        if routePhone(text,fromPhone:fromPhone,onPhone:onPhone){return}
        let log=RunMonitor.shared
        log.submit(id,text:text,origin:fromPhone ? .phoneText:.macText)
        guard connected else{
            log.finish(id,.lost,"Mac helper disconnected before submission.")
            if fromPhone{phone.finish("Connection lost","The Mac helper disconnected before submission.",.blocked)}
            else{update("Not sent","Reconnecting to Pilot");reconnect()}
            return
        }
        controlPreview.clear(in:self)
        if !fromPhone{phone.redirected()}
        artStudio.directed(id)
        providers.prepareForRequest(self)
        activity.receive(["kind":"final","text":text])
        apply(.started(text))
        wire.send(["kind":"final","id":id,"text":text,"origin":fromPhone ? "phone":"desktop"])
    }
    func cancelWriter(){
        LocalWriter.release()
        writing.clear()
        refreshDrafts()
    }
    @objc func latestDraft(){if let item=writing.recent.first{writing.show(item.id)}}
    @objc private func reopen(_ sender:NSMenuItem){
        guard let id=sender.representedObject as? UInt64,!presence.held else{return}
        if !visible{toggle()}
        writing.show(id)
    }
    func refreshDrafts(){
        guard let draftsItem else{return}
        let n=writing.count
        draftsItem.title=n>0 ? "Recent drafts   \(n) in progress":"Recent drafts"
        let sub=NSMenu()
        for item in writing.recent{
            let row=NSMenuItem(title:item.title+"   "+String(item.note.prefix(36)),action:#selector(reopen(_:)),keyEquivalent:"")
            row.representedObject=item.id
            row.target=self
            sub.addItem(row)
        }
        draftsItem.submenu=sub.items.isEmpty ? nil : sub
        draftsItem.isEnabled = !sub.items.isEmpty
    }
    func dismissDesk(){
        providers.clear()
        replies.clear(self)
        savedItems.cancel()
        endAgentReview(allow:false)
        showingAgent=false
        writing.cancelVisible()
        refreshDrafts()
        shelf.clear()
        wire.send(["kind":"dismiss"])
        if !presence.held{idle()}
    }
    func presentShelf(){
        if phone.presentingOnPhone{shelf.orderOut(nil);return}
        guard visible,workSession.phase.available,!presence.held else{return}
        shelf.place(by:hub,entry:entry)
        if !shelf.isVisible{
            #if PILOT_SESSION_PROOF
            SessionProof.shared.show(shelf)
            #else
            shelf.orderFrontRegardless()
            #endif
        }
    }
    func showDraft(_ title:String,_ subtitle:String,_ text:String,final:Bool,revise:Bool=true,mirror:Bool=true) {
        if mirror{
            if final || title != "Note"{phone.answer(text)}else{phone.writing()}
        }
        providers.clear()
        shelf.showText(title,subtitle,text,action:final,revise:revise && final && LocalWriter.available)
        shelf.left.run=final ? { [weak self] in self?.saveDraft() }:nil
        shelf.right.run=final ? { [weak self] in self?.shorten() }:nil
        presentShelf()
    }
    func saveDraft(){
        guard !presence.held,shelf.canSave,!shelf.text.isEmpty,!writing.showingWork else{
            if !presence.held {update("Nothing ready to save","Choose a finished draft")}
            return
        }
        do {
            let file=try LocalWriter.saveNew(shelf.text,in:PilotWire.directory.appendingPathComponent("exports"))
            update("Draft saved",file.lastPathComponent)
            hud.react(.done)
            shelf.markSaved()
            idle()
        }catch{
            update("Couldn’t save draft","Check folder access")
            hud.react(.puzzled)
        }
    }
    func shorten(id:UInt64=DispatchTime.now().uptimeNanoseconds){
        guard !shelf.text.isEmpty,shelf.page == .text else{return}
        if writing.shorten(id:id,body:shelf.text,detail:"On this Mac"){
            update("Shortening","Keeping the original")
            hud.react(.thinking)
            refreshDrafts()
        }else{update("Writer busy","Try again in a moment")}
    }
    func write(source:String,mode:String,note:String,id:UInt64=DispatchTime.now().uptimeNanoseconds){
        guard LocalWriter.available || (mode=="ticket" && QueueFinding.read(source) != nil), let task=WritingDesk.Mode(rawValue:mode) else{
            update("Writer unavailable","Showing original")
            showDraft("Original",note,source,final:false)
            return
        }
        guard writing.ask(.init(id:id,mode:task,source:source,note:note))else{
            update("Writer busy","Try again in a moment");return
        }
        update(mode=="summary" ? "Summarizing":"Writing",note)
        // The pill owns progress. A draft appears only when ready.
        hud.react(.thinking)
        refreshDrafts()
    }
    func showWritten(_ item:WritingDesk.Item,_ attached:Bool){
        guard !presence.held else{return}
        if item.state != .writing {
            refreshDrafts()
            if item.state != .failed {activity.receive(["writer":item.mode.rawValue,"body":item.body])}
        }
        let older=phone.finish(item)
        guard attached else{return}
        if older {return}
        switch item.state{
        case .writing:
            phone.writing()
            return
        case .failed:
            update("Writer stopped","Showing original")
            showDraft("Original",item.note,item.body,final:item.mode == .shorter,revise:false)
            hud.react(.puzzled);return
        case .unchanged:
            showDraft("Original draft","Already concise",item.body,final:true,revise:false)
            update("Kept your draft","No shorter version")
        case .ready:
            showDraft(item.title,item.note,item.body,final:true)
            update(item.mode == .summary ? "Summary ready":"Draft ready",String(format:"%.1f seconds",Double(item.elapsed)/1e6))
        }
        hud.react(.done)
        idle()
    }
    func deskEvent(_ packet:[String:Any])->Bool{
        let phase=packet["phase"] as? String ?? ""
        let id=(packet["id"] as? NSNumber)?.uint64Value ?? DispatchTime.now().uptimeNanoseconds
        let final=packet["final"] as? Bool ?? false
        if ["results","document","note_ready","draft","report"].contains(phase) {
            endAgentReview(allow:false)
            showingAgent=false
        }
        switch phase {
        case "scope":
            let count=packet["count"] as? Int ?? 0
            let limited=packet["limited"] as? Bool ?? false
            let released=packet["detail"] as? String == "Folder released"
            releaseItem.isEnabled = !released
            update(released ? "Folder released":"Folder ready",released ? "Search off":"\(count) files"+(limited ? " shown":""))
            hud.react(.done)
            idle()
        case "results":
            writing.detach()
            let count=packet["count"] as? Int ?? 0
            let name=packet["query"] as? String ?? ""
            if !final && count==0 && shelf.isVisible {return true}
            if final && count>0 && !writing.busy{LocalWriter.prepare()}
            shelf.showFiles(packet)
            if final,let names=packet["items"] as? [String],!names.isEmpty{phone.answer(names.prefix(8).joined(separator:"\n"))}
            shelf.left.run={ [weak self] in self?.instruct("Summarize the first one") }
            shelf.right.run={ [weak self] in self?.instruct("Draft a reply to the first one") }
            presentShelf()
            let label=final ? (count==1 ? "Found one":"\(count) matches"):"Looking for"
            update(label,name)
            hud.react(final ? (count>0 ? .done:.puzzled):.reading)
            if final{idle()}
        case "report":
            guard let source=packet["body"] as? String,let amount=packet["total"] as? String,
                  let count=packet["count"] as? Int,let status=packet["status"] as? String else{return true}
            writing.detach()
            let title="\(count) \(status)   \(amount)"
            showDraft(title,packet["name"] as? String ?? "Table",source,final:true,revise:false)
            update(title,packet["draft"] is String ? "Reply ready for review":"Totals checked")
            hud.react(.done)
            idle()
        case "save_draft":
            guard shelf.isVisible else{update("No visible draft","Open a finished draft first");return true}
            saveDraft()
        case "document":
            guard let source=packet["body"] as? String,let mode=packet["mode"] as? String else{return true}
            writing.detach()
            let name=(packet["name"] as? String ?? "File")+(packet["clipped"] as? Bool == true ? "   First 6000 characters":"")
            if mode=="preview"{
                if !writing.busy{LocalWriter.prepare()}
                shelf.showText("Preview",name,source,action:false)
                phone.answer(source)
                shelf.left.isHidden=false
                shelf.left.label(" Summarize",icon:"text.alignleft")
                shelf.left.run={ [weak self] in self?.write(source:source,mode:"summary",note:name) }
                shelf.right.isHidden=false
                shelf.right.label(" Draft a reply",icon:"pencil")
                shelf.right.run={ [weak self] in self?.write(source:source,mode:"reply",note:name) }
                update("Reading",name)
                hud.react(.reading)
                presentShelf()
                idle()
            }else{
                write(source:source,mode:mode,note:name,id:id)
            }
        case "note_ready":
            writing.detach()
            update("Taking a note","Say the next line")
            hud.react(.listening)
        case "draft":
            writing.detach()
            if let text=packet["body"] as? String {
                showDraft("Note",final ? "Unsaved":"Listening",text,final:final)
                update(final ? "Note ready":"Taking a note",final ? "Unsaved":"On this Mac")
                hud.react(final ? .done:.listening)
                if final{idle()}
            }
        case "shorten":shorten(id:id)
        case "dismissed":dismissDesk()
        default:return false
        }
        return true
    }
}
