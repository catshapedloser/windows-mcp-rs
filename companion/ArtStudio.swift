import AppKit
import ImageIO

@MainActor final class ArtStudio{
    struct File{
        let id:UInt64
        let kind:String
        let label:String
        let width:Int
        let height:Int
        let colors:Int
        let png:Data
        let thumb:CGImage
        var cells:String{(width*height).formatted()+" cells"}
        var geometry:String{"\(width) × \(height)"}
        init?(_ v:[String:Any]){
            guard let id=(v["id"] as? NSNumber)?.uint64Value,id>0,
                  let kind=v["kind"] as? String,["canvas","excel","numbers"].contains(kind),
                  let text=v["image"] as? String,text.utf8.count<=32000,
                  let label=v["name"] as? String,!label.isEmpty,label.count<=72,
                  let w=v["width"] as? Int,let h=v["height"] as? Int,
                  let n=v["colors"] as? Int,(1...256).contains(n),
                  let png=Data(base64Encoded:text),
                  RemotePicture(turn:1,label:label,png:png,draft:true,width:w,height:h).valid,
                  let image=ArtStudio.decode(png,width:w,height:h) else{return nil}
            self.id=id;self.kind=kind;self.label=label;self.width=w;self.height=h;self.colors=n;self.png=png;thumb=image
        }
        func saved(_ v:[String:Any])->(URL,CGImage)?{
            let canvas=kind=="canvas"
            guard v["verified"] as? Bool==true,
                  v["count"] as? Int==width*height*(canvas ? 64:1),
                  let name=v["filename"] as? String,URL(fileURLWithPath:name).lastPathComponent==name,
                  name.hasPrefix(label+" ") || (kind=="excel" && v["live_excel"] != nil && name.range(of:"^Pilot-Cells-[A-Za-z0-9_-]{16}\\.xlsx$",options:.regularExpression) != nil),
                  name.hasSuffix(canvas ? ".png":".xlsx"),
                  !name.contains("/") else{return nil}
            let dir=PilotWire.directory.appendingPathComponent("exports",isDirectory:true)
            let url=dir.appendingPathComponent(name)
            guard let attrs=try? url.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey,.fileSizeKey]),
                  attrs.isRegularFile==true,attrs.isSymbolicLink==false,
                  let bytes=attrs.fileSize,(33...8000000).contains(bytes) else{return nil}
            if !canvas{return (url,thumb)}
            guard let content=try? Data(contentsOf:url),let full=ArtStudio.decode(content,width:width*8,height:height*8) else{return nil}
            return (url,full)
        }
    }
    nonisolated static func decode(_ data:Data,width:Int,height:Int)->CGImage?{
        guard let src=CGImageSourceCreateWithData(data as CFData,nil),CGImageSourceGetCount(src)==1,
              let info=CGImageSourceCopyPropertiesAtIndex(src,0,nil) as? [CFString:Any],
              info[kCGImagePropertyPixelWidth] as? Int==width,info[kCGImagePropertyPixelHeight] as? Int==height,
              let image=CGImageSourceCreateImageAtIndex(src,0,[kCGImageSourceShouldCacheImmediately:true] as CFDictionary) else{return nil}
        return image
    }
    private var job:Task<Void,Never>?
    private(set) var sketch:Sketchbook?
    private(set) var newest:UInt64=0
    private var editor:SheetApplication?
    private var previewingSheet:UInt64?
    private var resultSent=false
    private var displayed=false
    private var previous:(id:UInt64,thumb:CGImage)?
    private var opened:SheetApplication.Match?
    private func acknowledge(_ app:Controller,_ id:UInt64,_ result:String){
        guard id==newest,!resultSent else{return}
        if result=="displayed"{
            guard !displayed else{return}
            displayed=true
        }else{resultSent=true}
        app.wire.send(["kind":"studio_receipt","id":id,"result":result])
    }
    func cancel(){
        job?.cancel();job=nil;editor=nil;sketch?.cancelStream()
    }
    func closeForPrivacy(){
        cancel()
        sketch?.orderOut(nil);previous=nil
    }
    func directed(_ id:UInt64){
        if newest<id{cancel();newest=id;resultSent=false;displayed=false}
    }
    @discardableResult func receive(_ v:[String:Any],_ app:Controller)->Bool{
        guard let phase=v["phase"] as? String,
              ["studio_prepare","studio_preview","studio_draft","studio_saving","sheet_progress","sheet_preview","studio","studio_done","studio_cancel","artifact_error"].contains(phase) else{return false}
        guard !app.pill.stopped,let id=(v["id"] as? NSNumber)?.uint64Value,id>=newest else{return true}
        directed(id)
        if phase=="studio_cancel" || phase=="studio_done" || phase=="artifact_error"{
            cancel()
            if phase=="studio_done" && app.agent.active{app.agentMode(.ready);app.showingAgent=false}
            if phase=="artifact_error"{
                let reason=v["detail"] as? String ?? "I couldn’t verify the file."
                app.phone.finish("Check result",reason,.blocked)
                app.update("Check result",reason);app.pill.react(.puzzled)
            }
            return true
        }
        let kind=v["kind"] as? String
        if phase=="studio_prepare"{
            if kind=="canvas",app.workSession.phase.available,!app.diagnostics.enabled,
               let width=v["width"] as? Int,let height=v["height"] as? Int{
                let panel=sketch ?? Sketchbook();sketch=panel
                let source=(v["previous"] as? NSNumber)?.uint64Value
                let last=source != nil && source==previous?.id ? previous?.thumb:nil
                panel.begin(id,width:width,height:height,previous:last)
            }else if kind != "canvas"{
                sketch?.cancelStream()
                editor=SheetApplication.installed(preferring:kind=="numbers" ? .numbers:.excel)
            }
            app.pill.react(.thinking)
            return true
        }
        if phase=="sheet_preview"{
            app.access.apply(v)
            previewingSheet=id
            app.update("Designing cells","Workbook preview")
            return true
        }
        if phase=="sheet_progress",let updates=v["frames"] as? Int,updates>0 {
            app.update("Filling cells","Excel · \(updates) updates")
            app.pill.react(.carrying)
            return true
        }
        if phase=="studio_saving"{
            app.update(kind=="canvas" ? "Drawing":"Filling cells","Checking the saved file")
            app.pill.react(.carrying)
            return true
        }
        guard let f=File(v) else{
            if phase=="studio"{acknowledge(app,id,"failed");app.update("Check result","I couldn’t read the preview.")}
            return true
        }
        if phase=="studio_draft"{
            guard app.workSession.phase.available,!app.diagnostics.enabled,
                  let (url,image)=f.saved(v) else{return true}
            _=show(f,image,url,app)
            app.phone.drawing(id,f.label,f.png,f.width,f.height,draft:true,activity:"Unfinished drawing")
            return true
        }
        if phase=="studio_preview"{
            guard v["model"] as? Bool==true,let count=v["marks"] as? Int,count>0 else{return true}
            if kind=="canvas",app.workSession.phase.available,!app.diagnostics.enabled,
               sketch?.preview(id,f.thumb,marks:count)==true{
                // Preserve the actual last visible preview if the user
                // redirects before there is a saved file.
                previous=(id,f.thumb)
                acknowledge(app,id,"displayed")
            }
            if kind != "canvas", (kind=="numbers" || previewingSheet==id || editor?.editor != .excel),app.workSession.phase.available,!app.diagnostics.enabled{
                let panel=sketch ?? Sketchbook();sketch=panel
                if panel.begin(id,width:f.width,height:f.height,previous:nil){
                    _=panel.preview(id,f.thumb,marks:count,sheet:true)
                }
            }
            app.phone.drawing(f.id,f.label,f.png,f.width,f.height,draft:true,activity:kind=="canvas" ? "Drawing":"Designing cells")
            return true
        }
        guard let (url,image)=f.saved(v) else{
            acknowledge(app,id,"failed")
            app.update("Check result","I couldn’t confirm the new file.")
            return true
        }
        opened=nil
        if !app.workSession.phase.available || app.diagnostics.enabled{
            finish(f,app,"Saved "+url.lastPathComponent+". Open it in Pilot’s saved files when you’re back at this Mac.","File saved")
            return true
        }
        if kind=="canvas"{
            let ok=show(f,image,url,app)
            let caption=ok ? "Open in Sketchbook. Saved a \(image.width) × \(image.height) PNG.":"Saved "+url.lastPathComponent+". I couldn’t confirm the canvas opened."
            finish(f,app,caption,ok ? "Drawing saved":"File saved",verified:ok)
            return true
        }
        guard let sheet=editor ?? SheetApplication.installed(preferring:kind=="numbers" ? .numbers:.excel) else{
            let ok=show(f,image,url,app)
            finish(f,app,"I saved the Excel workbook with "+f.cells+". "+(ok ? "It’s in Sketchbook for preview.":"Open it in Pilot’s saved files.")+" I couldn’t find Excel or Numbers.","Workbook saved")
            return true
        }
        if sheet.pendingFirstRun{previewWhileSetup(f,image,url,app);return true}
        let progress = v["live_excel"] as? [String:Any]
        let livePID = (progress?["pid"] as? NSNumber)?.int32Value
        let liveCount = progress?["updates"] as? Int ?? 0
        let activity=(livePID == nil ? "Opening ":"Checking ")+sheet.editor.rawValue
        app.phone.drawing(f.id,f.label,f.png,f.width,f.height,draft:false,activity:activity)
        app.update(activity,f.cells+" checked")
        job=Task{[weak self,weak app] in
            guard let self,let app,!Task.isCancelled,app.workSession.phase.available,id==newest else{return}
            let pid:pid_t?
            if let livePID{pid=livePID}else{pid=await sheet.open(url)}
            let start=CACurrentMediaTime()
            if let pid,AXIsProcessTrusted(){
                while CACurrentMediaTime()-start<5 && !Task.isCancelled && app.workSession.phase.available && !app.pill.stopped && id==newest {
                    if sheet.waitingForLicense(pid){previewWhileSetup(f,image,url,app);return}
                    if let m=sheet.locate(url,in:pid){
                        self.opened=m
                        if m.document{break}
                    }
                    try? await Task.sleep(for:.milliseconds(80))
                }
            }
            guard !Task.isCancelled,id==newest,!app.pill.stopped,app.workSession.phase.available else{return}
            let fallback=sheet.editor == .numbers && f.kind=="excel"
            let result:String
            if let m=opened,m.document{
                if livePID != nil && sheet.editor == .excel {
                    result="Updated the open Excel workbook \(liveCount) "+(liveCount==1 ? "time. ":"times. ")+f.cells+" verified in the saved file."
                } else {
                    let next=sheet.editor == .excel && app.access.excel == .needsConsent ? " Enable live edits in Pilot Settings under Privacy.":""
                    result=(fallback ? "Excel isn’t installed here. ":"")+"Created a workbook and opened it in "+sheet.editor.rawValue+". "+f.cells+" verified."+next
                }
            }else{
                result="Saved "+f.label+" as an Excel file with "+f.cells+". I couldn’t confirm it opened in "+sheet.editor.rawValue+"."
            }
            finish(f,app,result,"Workbook saved",verified:opened?.document==true)
        }
        return true
    }
    private func previewWhileSetup(_ f:File,_ image:CGImage,_ url:URL,_ app:Controller){
        let shown=show(f,image,url,app)
        finish(f,app,f.cells+" saved. "+(shown ? "Preview in Sketchbook. ":"")+"Numbers needs license review.","Workbook saved")
    }
    private func show(_ f:File,_ image:CGImage,_ url:URL,_ app:Controller)->Bool{
        let panel=sketch ?? Sketchbook();sketch=panel
        guard panel.present(image,file:url,name:f.label,caption:f.geometry+"    "+String(f.colors)+" colors",id:f.id) else{return false}
        if let first=NSScreen.screens.first{
            let rect=panel.convertToScreen(panel.page.convert(panel.page.bounds,to:nil))
            app.phone.observeAction("reading",["window":panel.windowNumber,"pid":getpid(),
                "point":[rect.midX,first.frame.maxY-rect.midY],"rect":[rect.minX,first.frame.maxY-rect.maxY,rect.width,rect.height]])
        }
        return true
    }
    private func finish(_ f:File,_ app:Controller,_ answer:String,_ label:String,verified:Bool=false){
        guard !resultSent,f.id==newest else{return}
        previous=(f.id,f.thumb)
        acknowledge(app,f.id,verified ? "saved":"file_only")
        app.providers.clear()
        let remote=app.phone.ownsTask(f.id)
        app.phone.drawing(f.id,f.label,f.png,f.width,f.height,draft:false,answer:answer,activity:label,verified:verified)
        app.pill.react(verified ? .done:.puzzled,force:true)
        app.update(label,f.label)
        if !remote && app.visible && app.workSession.phase.available && !app.diagnostics.enabled{
            app.replies.present(app,title:label,text:answer,final:true)
        }
        app.idle()
    }
}
