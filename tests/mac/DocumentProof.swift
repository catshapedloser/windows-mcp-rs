import AppKit
import PDFKit

@MainActor extension Diagnostics {
    static func sampleReport(in directory:URL)throws->URL{
        try FileManager.default.createDirectory(at:directory,withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
        let url=directory.appendingPathComponent("Service quality report.pdf")
        var box=CGRect(x:0,y:0,width:612,height:792)
        guard let ctx=CGContext(url as CFURL,mediaBox:&box,nil) else{throw DocumentIssue.save}
        ctx.beginPDFPage(nil)
        let ink=CGColor(red:0.11,green:0.10,blue:0.19,alpha:1)
        let blue=CGColor(red:0.49,green:0.84,blue:0.99,alpha:1)
        let pink=CGColor(red:1,green:0.69,blue:0.82,alpha:1)
        let white=CGColor(gray:1,alpha:1)
        func fill(_ x:Double,_ y:Double,_ w:Double,_ h:Double,_ c:CGColor){
            ctx.setFillColor(c);ctx.fill(.init(x:x,y:y,width:w,height:h))
        }
        func label(_ str:String,_ x:Double,_ y:Double,_ size:Double,_ weight:NSFont.Weight,_ color:CGColor){
            let text=NSAttributedString(string:str,attributes:[.font:NSFont.systemFont(ofSize:size,weight:weight),.foregroundColor:NSColor(cgColor:color)!])
            ctx.textPosition=CGPoint(x:x,y:y);CTLineDraw(CTLineCreateWithAttributedString(text),ctx)
        }
        fill(0,0,612,792,white);fill(0,586,612,206,ink)
        label("SERVICE DESK     /     SAMPLE DATA",40,742,11,.semibold,blue)
        label("Service quality report",40,681,36,.bold,white)
        label("Week ending December 15, 2026",40,632,15,.medium,white)
        label("18 tickets are overdue, up from 6 last week.",40,520,22,.semibold,ink)
        label("15 of the 18 overdue tickets are waiting for approval.",40,478,16,.regular,ink)
        label("No owner is assigned to the approval queue.",40,452,16,.regular,ink)
        label("Overdue tickets by week",40,373,14,.semibold,ink)
        for (i,value) in [4,5,6,18].enumerated(){
            let y=310-Double(i)*51
            label(["Nov 24","Dec 1","Dec 8","Dec 15"][i],40,y,13,.medium,ink)
            fill(151,y-6,Double(value)*19,20,i<3 ? blue:pink)
            label(String(value),162+Double(value)*19,y,13,.semibold,ink)
        }
        fill(40,90,532,1,ink)
        label("Training copy     /     No live customer information",40,58,11,.medium,ink)
        ctx.endPDFPage();ctx.closePDF()
        guard PDFDocument(url:url)?.string?.contains("18 tickets are overdue")==true else{throw DocumentIssue.format}
        let old=directory.appendingPathComponent("Old Report.pdf")
        try FileManager.default.copyItem(at:url,to:old)
        try FileManager.default.setAttributes([.modificationDate:Date(timeIntervalSinceNow:-36600)],ofItemAtPath:old.path)
        let link=directory.appendingPathComponent("Wrong report.pdf")
        try FileManager.default.createSymbolicLink(at:link,withDestinationURL:old)
        try Data("No relation".utf8).write(to:directory.appendingPathComponent("Unrelated.txt"))
        return url
    }
    func exerciseDocument(_ app:Controller)async throws{
        guard let root=DocumentRequest.labRoot else{check("fixture",false);return}
        let url=try Self.sampleReport(in:root.appendingPathComponent("Downloads"))
        let test=ProcessInfo.processInfo.environment["PILOT_DOCUMENT_MODE"] ?? "browser"
        let original=try Data(contentsOf:url)
        let systemLocked = !app.workSession.phase.available
        let simulation=test=="locked" && !systemLocked
        if simulation{app.workSession.receive(["console":"locked"])}
        info["lock_simulated"]=simulation
        info["system_unavailable"]=systemLocked
        let clip=NSPasteboard.general.changeCount,front=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let d=app.documentTask
        let input="Go to my Downloads and open a report and put it in my browser and tell me what you think of it."
        let id=DispatchTime.now().uptimeNanoseconds
        app.wire.send(["id":id,"kind":"partial","text":input])
        try await Task.sleep(for:.milliseconds(160))
        check("no_partial_open",d.phase == .idle)
        let start=CACurrentMediaTime()
        app.entry.editor.stringValue=input
        check("submitted",app.entry.editor.sendAction(app.entry.editor.action,to:app.entry.editor.target))
        let ok=await until({d.phase != .idle})
        check("routed",ok)
        guard ok else{info["phases"]=phases.suffix(12).map{$0};return}
        for _ in 0..<2200{
            if [.waiting,.finished,.failed].contains(d.phase) || app.presence.held{break}
            try await Task.sleep(for:.milliseconds(10))
        }
        info["phase"]=d.phase.rawValue
        info["action_ms"]=(d.firstAction-start)*1000
        if d.firstEvidence>0{info["evidence_ms"]=(d.firstEvidence-start)*1000}
        if d.reviewTime>0{info["total_ms"]=(d.reviewTime-start)*1000}
        guard let r=d.last else{info["error"]=d.error ?? "No result";check("finished",false);return}
        check("correct_file",r.file.url.standardizedFileURL.path==url.standardizedFileURL.path)
        check("reviewed",r.content.text.contains("15 of the 18") && !r.opinion.isEmpty && r.opinion.contains("18"))
        info["review"]=r.opinion
        info["on_device_available"]=LocalWriter.available
        check("original_unchanged",try Data(contentsOf:url)==original)
        check("no_model_turn",!phases.contains("model_used"))
        check("no_sheet",!app.models.isVisible && !app.shelf.isVisible)
        check("clipboard",clip==NSPasteboard.general.changeCount)
        info["foreground_same"]=front==NSWorkspace.shared.frontmostApplication?.processIdentifier
        if test=="locked" || systemLocked{
            check("no_unverified_desktop",r.viewer == .deferred && d.phase == .waiting && !app.shelf.isVisible)
        }else{
            check("url_and_type_verified",r.viewer == .verified("Chrome",0))
            check("browser_capture",FileManager.default.fileExists(atPath:PilotWire.directory.appendingPathComponent("DocumentInChrome.png").path))
        }
    }
}
