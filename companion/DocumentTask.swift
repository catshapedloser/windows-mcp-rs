import AppKit

/// The selected file, viewer receipt and critique have one lifetime. A later
/// local request replaces the task. No file contents leave this process for a model.
@MainActor final class DocumentTask {
    enum Phase:String{case idle,finding,reading,reviewing,finished,waiting,failed}
    struct Result{
        let file:LocalDocument
        let content:LocalDocument.Excerpt
        let viewer:DocumentViewer.Receipt
        let opened:URL?
        let opinion:String
        var body:String{
            let quotes=content.highlights.prefix(3).joined(separator:"\n\n")
            return opinion.isEmpty ? quotes:opinion+"\n\nFrom the report\n"+quotes
        }
    }
    private(set) var phase:Phase = .idle
    private(set) var last:Result?
    private(set) var firstAction=0.0,firstEvidence=0.0,reviewTime=0.0
    private(set) var error:String?
    private var current:Task<Void,Never>?
    private var pointer:Task<Void,Never>?
    private(set) var highlighted:Int = -1
    private(set) var marksPlaced=0
    private var revision=UUID()
    private var request:DocumentRequest?
    private var selection:[LocalDocument]=[]
    private var cursor=0
    var folder:URL?
    func cancel(){
        revision=UUID()
        current?.cancel();current=nil
        pointer?.cancel();pointer=nil;highlighted = -1;marksPlaced=0
        phase = .idle;selection=[];last=nil;request=nil
    }
    func receive(_ packet:[String:Any],_ app:Controller)->Bool{
        switch packet["phase"] as? String{
        case "document_heard":
            if app.workSession.phase.available{app.hud.react(.reading);app.update("Listening","Local files")}
        case "document_task":
            guard let object=packet["request"] as? [String:Any],let bytes=try? JSONSerialization.data(withJSONObject:object),
                  let query=try? JSONDecoder().decode(DocumentRequest.self,from:bytes) else{return true}
            begin(query,app)
        case "document_next":next(app)
        case "document_highlight":highlight(app,next:false)
        case "document_highlight_next":highlight(app,next:true)
        case "document_reply":
            guard let last else{app.update("Open a report first","No report selected");app.idle();return true}
            app.write(source:last.content.text,mode:"ticket",note:last.file.title)
        case "document_recall":show(app)
        case "document_open":
            guard let query=request,last != nil else{app.update("No report yet","Ask for a file first");app.idle();return true}
            begin(query,app,position:cursor)
        default:return false
        }
        return true
    }
    func next(_ app:Controller){
        guard let query=request,cursor+1<selection.count else{app.update("No more matches","Say part of a file name");app.idle();return}
        begin(query,app,position:cursor+1)
    }
    private func begin(_ query:DocumentRequest,_ app:Controller,position:Int?=nil){
        let now=CACurrentMediaTime()
        let known=position==nil ? []:selection
        cancel();request=query;cursor=position ?? 0
        let key=revision,scope=folder
        firstAction=now;firstEvidence=0;reviewTime=0;error=nil
        phase = .finding
        if app.workSession.phase.available{
            app.writing.detach();app.shelf.clear();app.replies.begin(app)
            app.update("Finding the report",query.folder.rawValue.capitalized)
            app.hud.react(.reading,force:true)
        }
        current=Task{ [weak self,weak app] in
            guard let self,let app else{return}
            do{
                let files=try await Task.detached(priority:.userInitiated){
                    if !known.isEmpty{return known}
                    let base=try query.root(selected:scope)
                    return try LocalDocument.matches(in:base,request:query)
                }.value
                guard key==revision,!Task.isCancelled,!app.presence.held,files.indices.contains(cursor) else{return}
                selection=files
                let file=files[cursor]
                phase = .reading
                if app.workSession.phase.available{
                    let choice=files.count==1 ? "Reading":cursor==0 ? "Newest of \(files.count)":"Report \(cursor+1) of \(files.count)"
                    app.update(choice,file.title)
                }
                let content=try await Task.detached(priority:.userInitiated){try file.extract()}.value
                guard key==revision,!Task.isCancelled,!app.presence.held else{return}
                firstEvidence=CACurrentMediaTime()
                if query.review,app.workSession.phase.available{
                    app.replies.present(app,title:"From "+String(file.title.prefix(32)),text:content.first,final:false)
                    app.update("Reviewing",file.title)
                }
                phase = .reviewing
                async let result=Self.assess(content,requested:query.review)
                var receipt=DocumentViewer.Receipt.notRequested
                var displayed:URL?
                if query.viewer != .none{
                    if !app.workSession.phase.available{
                        receipt = .deferred
                    }else{
                        let original=file.ext=="pdf" || (query.viewer.needsBrowser && ["txt","md"].contains(file.ext))
                        let openURL=original ? file.url:try await Task.detached(priority:.userInitiated){try DocumentViewer.preview(file,content)}.value
                        guard key==revision,!Task.isCancelled,!app.presence.held else{return}
                        guard file.unchanged() else{throw DocumentIssue.changed}
                        displayed=openURL
                        receipt=await DocumentViewer.show(openURL,in:query.viewer,app:app)
                        if key==revision && app.workSession.phase.available && !app.presence.held {
                            app.update(receipt.summary,file.title)
                        }
                    }
                }
                let take=await result
                guard key==revision,!Task.isCancelled,!app.presence.held else{return}
                guard file.unchanged() else{throw DocumentIssue.changed}
                last=Result(file:file,content:content,viewer:receipt,opened:displayed,opinion:take)
                reviewTime=CACurrentMediaTime()
                phase=receipt == .deferred ? .waiting:.finished
                guard app.workSession.phase.available else{return}
                let headline=receipt == .unverified ? "Reviewed · open unverified":receipt.summary
                app.update(headline,file.title)
                app.replies.present(app,title:headline,text:take.isEmpty ? file.title:take,final:true)
                app.hud.react(receipt == .unverified ? .puzzled:.done,force:true)
                app.lastAnswer.isEnabled=true
                app.idle()
            }catch{
                guard key==revision,!Task.isCancelled,!app.presence.held else{return}
                phase = .failed
                let reason=(error as? DocumentIssue)?.localizedDescription ?? "Couldn’t open the report."
                self.error=reason
                if app.workSession.phase.available{
                    app.update("File not ready",reason)
                    app.replies.present(app,title:"Check "+query.folder.rawValue.capitalized,text:reason,final:true)
                    app.hud.react(.puzzled)
                }
            }
        }
    }
    private nonisolated static func assess(_ content:LocalDocument.Excerpt,requested:Bool)async->String{
        guard requested else{return ""}
        let evidence=content.highlights.joined(separator:"\n")
        let source=String((evidence+"\n"+content.text).prefix(5200))
        if let finding=QueueFinding.read(content.text){return finding.opinion}
        let fallback=localAssessment(content)
        if !LocalWriter.available || Task.isCancelled{return fallback}
        do{
            let answer=try await LocalWriter.stream(mode:"assessment",source:source,publish:{_ in })
            if groundedNumbers(answer,source),!answer.isEmpty{return answer}
        } catch {}
        return fallback
    }
    nonisolated static func groundedNumbers(_ answer:String,_ source:String)->Bool{
        let nums=answer.split(whereSeparator:{!$0.isNumber && $0 != "."}).map{$0.trimmingCharacters(in:.punctuationCharacters)}.filter{!$0.isEmpty}
        let evidence=Set(source.split(whereSeparator:{!$0.isNumber && $0 != "."}).map{$0.trimmingCharacters(in:.punctuationCharacters)})
        return nums.allSatisfy{evidence.contains($0)}
    }
    private nonisolated static func localAssessment(_ content:LocalDocument.Excerpt)->String{
        let fact=String(content.first.prefix(170))
        let low=fact.lowercased()
        let question:String
        if ["overdue","pending","blocked","unresolved","open ticket"].contains(where:{low.contains($0)}){
            question="I’d check who owns the next step and when it’s due."
        }else if ["outage","down","delay","impact"].contains(where:{low.contains($0)}){
            question="I’d check whether this affected the same people more than once."
        }else if ["cost","spend","budget","expense","$"].contains(where:{low.contains($0)}){
            question="I’d compare this figure with the approved budget before acting."
        }else{
            question="I’d compare this with the previous period before calling it a trend."
        }
        return fact+"\n"+question
    }
    func highlight(_ app:Controller,next:Bool){
        guard let last,case .verified(_,let pid)=last.viewer,let url=last.opened,pid>0,
              app.workSession.phase.available,!app.presence.held else{app.update("No visible match","Open a report first");app.idle();return}
        guard CGPreflightScreenCaptureAccess() else{
            app.update("Screen access needed","Open Privacy in Settings");app.idle()
            if !app.diagnostics.enabled{app.settings(.privacy);app.models.shell.privacy.select(.vision)}
            return
        }
        pointer?.cancel()
        let key=revision
        let index=next ? highlighted : -1
        app.hud.react(.reading)
        app.update("Finding the line",last.file.title)
        pointer=Task{[weak self,weak app] in
            DocumentLens.trace("requested")
            let location=try? await DocumentLens.find(url,viewer:pid,highlights:last.content.highlights,after:index)
            guard let self,let app,key==revision,!Task.isCancelled,!app.presence.held,app.workSession.phase.available else{return}
            DocumentLens.trace("finished search")
            guard let location else{app.update("Line not visible","Scroll to the finding and try again");app.idle();app.hud.react(.puzzled);return}
            let box=location.box
            let spec:[String:Any]=["shape":"callout","x":box.minX,"y":box.minY,"w":box.width,"h":box.height,
                      "title":next ? "Also worth checking":"Key finding","text":String(location.quote.prefix(112)),
                      "tag":"pilot.report","ttl_ms":12000,"replace_tag":true,"anchor_track":true,
                      "anchor_window_id":location.window,"anchor_origin":[location.origin.x,location.origin.y],
                      "color":next ? "#ffaccf":"#74d7ff",
                      "text_bounds":location.occupied]
            let top=NSScreen.screens.first?.frame.maxY ?? 0
            let point=CGPoint(x:app.hub.frame.midX,y:top-app.hub.frame.minY)
            guard app.guides.apply([spec],home:point)==1 else{app.update("No highlight","Window moved");app.idle();return}
            DocumentLens.trace("placed")
            highlighted=location.index;marksPlaced+=1
            app.update("Found the line","Say “next finding”");app.idle()
            app.hud.react(.done)
        }
    }
    func show(_ app:Controller,mirror:Bool=true){
        guard let last,app.workSession.phase.available,!app.presence.held else{return}
        if !app.visible{app.toggle()}
        let detail=[last.viewer.summary,last.content.portion].filter{!$0.isEmpty}.joined(separator:" · ")
        app.showDraft(last.file.title,detail,last.body,final:true,revise:false,mirror:mirror)
        if cursor+1<selection.count {
            app.shelf.right.isHidden=false
            app.shelf.right.label(" Next report",icon:"chevron.right")
            app.shelf.right.run={ [weak self,weak app] in if let app{self?.next(app)} }
        }
    }
}
