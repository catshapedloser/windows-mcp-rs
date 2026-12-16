import AppKit
import ApplicationServices
import PDFKit

enum DocumentViewer {
    enum Receipt:Equatable,Sendable{
        case notRequested, deferred, verified(String,pid_t), unverified
        var summary:String{
            switch self{
            case .notRequested:return "Read locally"
            case .deferred:return "Reviewed while locked. Ask to open after unlock."
            case .verified(let name,_):return "Opened in "+name
            case .unverified:return "Couldn’t confirm the file opened"
            }
        }
    }
    /// For file types browsers would download again, create a clearly
    /// labelled local reading copy. The original stays untouched.
    static func preview(_ doc:LocalDocument,_ content:LocalDocument.Excerpt)throws->URL{
        let store=PilotWire.directory.appendingPathComponent("previews",isDirectory:true)
        try FileManager.default.createDirectory(at:store,withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
        guard (try store.resourceValues(forKeys:[.isSymbolicLinkKey]).isSymbolicLink)==false else{throw DocumentIssue.save}
        let file=store.appendingPathComponent("Reading copy "+UUID().uuidString.prefix(8)+".pdf")
        let data=NSMutableData()
        var rect=CGRect(x:0,y:0,width:612,height:792)
        guard let consumer=CGDataConsumer(data:data),let ctx=CGContext(consumer:consumer,mediaBox:&rect,nil) else{throw DocumentIssue.save}
        let source=NSAttributedString(string:content.text,attributes:[.font:NSFont.monospacedSystemFont(ofSize:10.5,weight:.regular),.foregroundColor:NSColor.black])
        let framesetter=CTFramesetterCreateWithAttributedString(source)
        var i=0,n=0
        while i<source.length && n<32{
            ctx.beginPDFPage(nil)
            ctx.setFillColor(CGColor(gray:1,alpha:1));ctx.fill(rect)
            let header="\(doc.title.prefix(54))   /   Reading copy   /   \(n+1)"
            let line=CTLineCreateWithAttributedString(NSAttributedString(string:header,attributes:[.font:NSFont.systemFont(ofSize:12,weight:.semibold),.foregroundColor:NSColor.black]))
            ctx.textPosition=CGPoint(x:36,y:751);CTLineDraw(line,ctx)
            let path=CGPath(rect:CGRect(x:36,y:42,width:540,height:685),transform:nil)
            let frame=CTFramesetterCreateFrame(framesetter,CFRange(location:i,length:0),path,nil)
            CTFrameDraw(frame,ctx)
            ctx.endPDFPage()
            let count=CTFrameGetVisibleStringRange(frame).length
            if count==0{throw DocumentIssue.save}
            i+=count;n+=1
        }
        ctx.closePDF()
        guard n>0,i==source.length,PDFDocument(data:data as Data)?.pageCount==n else{throw DocumentIssue.save}
        try (data as Data).write(to:file,options:.withoutOverwriting)
        guard try Data(contentsOf:file)==data as Data else{throw DocumentIssue.save}
        return file
    }
    @MainActor static func show(_ file:URL,in viewer:DocumentRequest.Viewer,app:Controller)async->Receipt{
        guard viewer != .none else{return .notRequested}
        guard app.workSession.phase.available,!app.presence.held,!Task.isCancelled else{return .deferred}
        if app.diagnostics.enabled && !file.isFileURL{return .unverified}
        if app.diagnostics.enabled && viewer.needsBrowser{
            #if PILOT_DOCUMENT_TEST
            return await BrowserFixture.open(file)
            #else
            return .unverified
            #endif
        }
        let ws=NSWorkspace.shared
        guard let bundle=viewer.id.flatMap({ws.urlForApplication(withBundleIdentifier:$0)}) ??
                (viewer == .browser ? ws.urlForApplication(toOpen:URL(string:"https://example.invalid/")!):nil)
        else{return .unverified}
        let name=bundle.deletingPathExtension().lastPathComponent
        let cfg=NSWorkspace.OpenConfiguration()
        cfg.activates=false;cfg.addsToRecentItems=false;cfg.promptsUserIfNeeded=false
        #if PILOT_DOCUMENT_TEST
        if app.diagnostics.enabled && viewer == .preview{
            guard PreviewFixture.idle, PreviewFixture.available,
                  DocumentRequest.labRoot.map({file.path.hasPrefix($0.path+"/Downloads/")})==true else{return .unverified}
            cfg.createsNewApplicationInstance=NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.Preview").isEmpty
        }
        #endif
        guard app.workSession.phase.available,!app.presence.held,!Task.isCancelled else{return .deferred}
        let pid:pid_t?=await withCheckedContinuation{continuation in
            ws.open([file],withApplicationAt:bundle,configuration:cfg){application,error in
                continuation.resume(returning:error==nil ? application?.processIdentifier:nil)
            }
        }
        guard let pid,pid>0 else{return .unverified}
        #if PILOT_DOCUMENT_TEST
        if app.diagnostics.enabled && viewer == .preview{PreviewFixture.shared.launched(file,pid)}
        #endif
        let until=CACurrentMediaTime()+4
        while CACurrentMediaTime()<until && !Task.isCancelled && !app.presence.held && app.workSession.phase.available {
            let found=await Task.detached(priority:.userInitiated){DocumentViewer.observed(file,pid:pid)}.value
            if found{
                #if PILOT_DOCUMENT_TEST
                if app.diagnostics.enabled && viewer == .preview{await PreviewFixture.shared.place()}
                #endif
                return .verified(name,pid)
            }
            try? await Task.sleep(for:.milliseconds(85))
        }
        return .unverified
    }
    // Only compare a document attribute, browser address or AXWebArea URL.
    // A window title, matching text in a page or a successful launch is insufficient.
    static func observed(_ url:URL,pid:pid_t)->Bool{
        guard AXIsProcessTrusted() else{return false}
        if !url.isFileURL {
            guard let address=BrowserAddress.current(pid) else{return false}
            return BrowserAddress.matches(url,address)
        }
        let target=url.standardizedFileURL.path
        let root=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(root,0.13)
        func read(_ element:AXUIElement,_ key:String)->AnyObject?{
            var result:CFTypeRef?
            return AXUIElementCopyAttributeValue(element,key as CFString,&result) == .success ? result:nil
        }
        func match(_ value:AnyObject?)->Bool{
            if let u=value as? URL{return u.isFileURL && u.standardizedFileURL.path==target}
            guard let s=value as? String else{return false}
            if s==target{return true}
            guard let u=URL(string:s),u.isFileURL else{return false}
            return u.standardizedFileURL.path==target
        }
        let start=CACurrentMediaTime()
        guard let windows=read(root,kAXWindowsAttribute) as? [AXUIElement] else{return false}
        for window in windows.prefix(12){
            if match(read(window,kAXDocumentAttribute)){return true}
        }
        for window in windows.prefix(5){
            var queue=[(window,0)]
            var index=0
            while index<min(queue.count,210) && CACurrentMediaTime()-start<0.35{
                let (element,depth)=queue[index];index+=1
                let role=read(element,kAXRoleAttribute) as? String ?? ""
                if role=="AXWebArea"{
                    if match(read(element,kAXURLAttribute)){return true}
                    continue
                }
                if role=="AXTextField" || role=="AXComboBox"{
                    if match(read(element,kAXValueAttribute)){return true}
                    continue
                }
                if depth<11,let kids=read(element,kAXChildrenAttribute) as? [AXUIElement]{
                    for child in kids.prefix(28){queue.append((child,depth+1))}
                }
            }
        }
        return false
    }
}
