import Foundation
import AppKit
import PDFKit
import Vision
import Darwin

/// A document request contains an intent and filename words only. Roots come
/// from macOS or the folder the person picked, never from file contents.
struct DocumentRequest:Decodable,Sendable{
    enum Root:String,Decodable,Sendable{case downloads,desktop,documents,selected}
    enum Viewer:String,Decodable,Sendable{
        case browser,safari,chrome,firefox,edge,brave,preview,none
        var needsBrowser:Bool{self != .preview && self != .none}
        var id:String?{
            switch self{
            case .chrome:return "com.google.Chrome"
            case .safari:return "com.apple.Safari"
            case .brave:return "com.brave.Browser"
            case .firefox:return "org.mozilla.firefox"
            case .edge:return "com.microsoft.edgemac"
            case .preview:return "com.apple.Preview"
            default:return nil
            }
        }
    }
    let folder:Root,viewer:Viewer,terms:[String],review:Bool,report:Bool,kind:String?
    func root(selected:URL?)throws->URL{
        let location:FileManager.SearchPathDirectory
        switch folder{
        case .downloads:location = .downloadsDirectory
        case .desktop:location = .desktopDirectory
        case .documents:location = .documentDirectory
        case .selected:guard let selected else{throw DocumentIssue.folder};return selected
        }
        if let lab=Self.labRoot{return lab.appendingPathComponent(folder.rawValue.capitalized)}
        guard let dir=FileManager.default.urls(for:location,in:.userDomainMask).first else{throw DocumentIssue.folder}
        return dir
    }
    static var labRoot:URL?{
        if CommandLine.arguments.contains("--self-test"){
            return PilotWire.directory.appendingPathComponent("lab",isDirectory:true)
        }
        return nil
    }
}
enum DocumentIssue:Error,LocalizedError{
    case folder,access,missing,changed,format,encrypted,tooLarge,noText,unsupported,viewer,save,cancelled
    var errorDescription:String?{
        switch self{
        case .folder:return "Choose a work folder in Pilot."
        case .access:return "Allow folder access or drop the folder on Pip."
        case .missing:return "No match. Say part of the file name or choose a folder."
        case .changed:return "The file changed. Ask for it again."
        case .format:return "I couldn’t read this file."
        case .encrypted:return "This PDF is locked."
        case .tooLarge:return "Choose a smaller file for the local review."
        case .noText:return "No readable text in the pages I checked."
        case .unsupported:return "Try a PDF or text export."
        case .viewer:return "I couldn’t verify the file in that app."
        case .save:return "Couldn’t save a local preview."
        case .cancelled:return "Stopped"
        }
    }
}
struct LocalDocument:Sendable{
    let url:URL,modified:Date,bytes:Int,identity:UInt64
    var title:String{url.lastPathComponent}
    var ext:String{url.pathExtension.lowercased()}
    static let allowed:Set<String>=["pdf","txt","md","csv","tsv","rtf","docx","xlsx"]
    static func matches(in folder:URL,request:DocumentRequest)throws->[Self]{
        let base=folder.standardizedFileURL
        guard base.isFileURL,!base.path.isEmpty,base.path != "/",
              (try? base.resourceValues(forKeys:[.isSymbolicLinkKey]).isSymbolicLink)==false
        else{throw DocumentIssue.folder}
        let keys:Set<URLResourceKey>=[.isRegularFileKey,.isSymbolicLinkKey,.contentModificationDateKey,.fileSizeKey,.isUbiquitousItemKey]
        let files:[URL]
        do{files=try FileManager.default.contentsOfDirectory(at:base,includingPropertiesForKeys:[.isRegularFileKey],options:[.skipsHiddenFiles])}
        catch{throw DocumentIssue.access}
        var list=[Self]()
        for url in files{
            try Task.checkCancellation()
            let ext=url.pathExtension.lowercased()
            guard allowed.contains(ext),request.kind==nil || ext==request.kind, !url.lastPathComponent.hasPrefix("~$") else{continue}
            let name=url.deletingPathExtension().lastPathComponent.folding(options:[.caseInsensitive,.diacriticInsensitive],locale:Locale(identifier:"en_US_POSIX"))
            guard !name.unicodeScalars.contains(where:{CharacterSet.controlCharacters.contains($0)}),
                  request.terms.allSatisfy({name.contains($0)}),
                  !request.report || name.contains("report") || name.contains("summary") || name.contains("analysis") else{continue}
            guard let info=try? url.resourceValues(forKeys:keys),info.isRegularFile==true,
                  info.isSymbolicLink==false,let size=info.fileSize,size>0,
                  let date=info.contentModificationDate else{continue}
            if info.isUbiquitousItem==true {
                let available=try? url.resourceValues(forKeys:[.ubiquitousItemDownloadingStatusKey]).ubiquitousItemDownloadingStatus
                if available != .current && available != .downloaded{continue}
            }
            var st=stat()
            guard lstat(url.path,&st)==0,(st.st_mode & S_IFMT)==S_IFREG,st.st_nlink==1 else{continue}
            list.append(.init(url:url,modified:date,bytes:size,identity:UInt64(st.st_ino)))
        }
        if list.isEmpty{throw DocumentIssue.missing}
        return list.sorted{a,b in a.modified==b.modified ? a.title<b.title:a.modified>b.modified}
    }
    func unchanged()->Bool{
        var statbuf=stat()
        return lstat(url.path,&statbuf)==0 && UInt64(statbuf.st_ino)==identity &&
            (statbuf.st_mode & S_IFMT)==S_IFREG && statbuf.st_nlink==1 && statbuf.st_size==bytes &&
            (try? URL(fileURLWithPath:url.path).resourceValues(forKeys:[.contentModificationDateKey]).contentModificationDate)==modified
    }
    func read()throws->Data{
        guard bytes<=32*1024*1024 else{throw DocumentIssue.tooLarge}
        let fd=open(url.path,O_RDONLY|O_NOFOLLOW|O_NONBLOCK|O_CLOEXEC)
        guard fd >= 0 else{throw DocumentIssue.access}
        let source=FileHandle(fileDescriptor:fd,closeOnDealloc:true)
        defer{try? source.close()}
        var st=stat()
        guard fstat(fd,&st)==0,UInt64(st.st_ino)==identity,(st.st_mode & S_IFMT)==S_IFREG,
              st.st_nlink==1,st.st_size==bytes else{throw DocumentIssue.changed}
        let data=try source.read(upToCount:bytes+1) ?? Data()
        guard data.count==bytes,unchanged() else{throw DocumentIssue.changed}
        return data
    }
    struct Excerpt:Sendable{
        var text:String
        let portion:String
        let highlights:[String]
        var first:String{highlights.first ?? String(text.prefix(170))}
    }
    func extract()throws->Excerpt{
        let data=try read()
        try Task.checkCancellation()
        var text="",note=""
        switch ext{
        case "pdf":
            guard data.starts(with:Data("%PDF".utf8)),let pdf=PDFDocument(data:data),pdf.pageCount>0 else{throw DocumentIssue.format}
            guard !pdf.isLocked else{throw DocumentIssue.encrypted}
            var ocrCount=0,used=0
            for n in 0..<min(32,pdf.pageCount){
                try Task.checkCancellation()
                if text.count>48000{break}
                guard let page=pdf.page(at:n) else{continue}
                var chunk=page.string?.trimmingCharacters(in:.whitespacesAndNewlines) ?? ""
                if chunk.count<12 && ocrCount<2{
                    ocrCount+=1
                    if let scanned=try? Self.ocr(page),scanned.count>chunk.count{chunk=scanned}
                }
                if !chunk.isEmpty{used+=1;text+=String(chunk.prefix(24000))+"\n"}
            }
            note="\(used) of \(pdf.pageCount) pages"+(ocrCount==0 ? "":" · OCR")
        case "rtf":
            guard bytes<4*1024*1024 else{throw DocumentIssue.tooLarge}
            let doc=try NSAttributedString(data:data,options:[.documentType:NSAttributedString.DocumentType.rtf],documentAttributes:nil)
            text=String(doc.string.prefix(48000))
        case "docx","xlsx":
            text=try OfficeText.extract(data,kind:ext)
            note=ext=="xlsx" ? "Saved cell values":"Document text"
        default:
            let bounded=data.prefix(512*1024)
            guard let doc=String(data:bounded,encoding:.utf8) ?? String(data:bounded,encoding:.utf16LittleEndian) else{throw DocumentIssue.format}
            text=String(doc.prefix(48000))
            if text.count<doc.count || data.count>bounded.count{note="First \(text.count) characters"}
        }
        let readable=text.replacingOccurrences(of:"\u{0}",with:"").trimmingCharacters(in:.whitespacesAndNewlines)
        guard !readable.isEmpty else{throw DocumentIssue.noText}
        return .init(text:readable,portion:note,highlights:Self.highlights(readable))
    }
    private static func ocr(_ page:PDFPage)throws->String{
        let pic=page.thumbnail(of:CGSize(width:1450,height:1750),for:.mediaBox)
        guard let cg=pic.cgImage(forProposedRect:nil,context:nil,hints:nil) else{throw DocumentIssue.noText}
        let request=VNRecognizeTextRequest()
        request.recognitionLevel = .fast
        request.usesLanguageCorrection=false
        try VNImageRequestHandler(cgImage:cg,options:[:]).perform([request])
        return (request.results ?? []).compactMap{$0.topCandidates(1).first?.string}.joined(separator:"\n")
    }
    static func highlights(_ text:String)->[String]{
        let signals=["overdue","late","impact","outage","unresolved","critical","delay","missing","failed","open","risk","loss","fell","declin","increase","budget","cost","variance","blocked","action","due","recommend","exception","pending","unable"]
        var seen=Set<String>(),candidates=[(Int,Int,String)]()
        for (i,s) in text.split(whereSeparator:\.isNewline).prefix(1500).enumerated(){
            let line=s.prefix(500).split(whereSeparator:\.isWhitespace).joined(separator:" ")
            guard line.count>=8,seen.insert(line).inserted else{continue}
            let low=line.lowercased()
            let weight=signals.reduce(0){$0+(low.contains($1) ? 3:0)}+(line.contains(where:\.isNumber) ? 2:0)+(line.count>22 ? 1:0)
            candidates.append((weight,i,String(line.prefix(260))))
        }
        return candidates.sorted{$0.0==$1.0 ? $0.1<$1.1:$0.0>$1.0}.prefix(5).map{$0.2}
    }
}

enum OfficeText {
    static func extract(_ input:Data,kind:String)throws->String{
        guard ["xlsx","docx"].contains(kind),let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{throw DocumentIssue.unsupported}
        let process=Process(),source=Pipe(),reply=Pipe()
        process.executableURL=core
        process.arguments=["--office-text",kind]
        process.standardInput=source;process.standardOutput=reply;process.standardError=FileHandle.nullDevice
        try process.run()
        try source.fileHandleForWriting.write(contentsOf:input)
        try source.fileHandleForWriting.close()
        let output=try reply.fileHandleForReading.readToEnd() ?? Data()
        process.waitUntilExit()
        guard process.terminationStatus==0,let s=String(data:output,encoding:.utf8),!s.isEmpty else{throw DocumentIssue.format}
        return s
    }
}
