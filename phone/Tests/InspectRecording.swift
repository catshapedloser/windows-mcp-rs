import Foundation
import Vision
import ImageIO

// The recording contains only the controlled simulator and synthetic test
// files. A transcript receipt alone cannot prove that a reply was readable.
typealias Row = [String:Any]
func clean(_ s:String)->String{
    s.folding(options:[.diacriticInsensitive,.caseInsensitive],locale:Locale(identifier:"en_US"))
      .lowercased().filter{$0.isLetter || $0.isNumber}
}
func answerKey(_ value:String,math:Bool)->String{
    if !math{return clean(value)}
    // Vision reads the multiplication glyph as lowercase x. Keep it as
    // a required operator. Only arithmetic results use this normalization.
    return clean(value.replacingOccurrences(of:"×",with:"x"))
}
func lines(_ file:String)throws->[String]{
    let read=VNRecognizeTextRequest()
    read.recognitionLevel = .accurate
    read.recognitionLanguages=["en-US"]
    read.usesLanguageCorrection=false
    let url=URL(fileURLWithPath:file)
    try VNImageRequestHandler(url:url,options:[:]).perform([read])
    return (read.results ?? []).filter{
        $0.boundingBox.midX < 0.82 && $0.boundingBox.midY > 0.135
    }.sorted{
        $0.boundingBox.midY > $1.boundingBox.midY
    }.compactMap{$0.topCandidates(1).first?.string}
}
let raw=try String(contentsOfFile:"screen.jsonl",encoding:.utf8)
let received=try raw.split(separator:"\n").map{
    try JSONSerialization.jsonObject(with:Data($0.utf8)) as! Row
}
let beginning=Int(try String(contentsOfFile:"begin",encoding:.utf8))!
let checks=try String(contentsOfFile:"checks.tsv",encoding:.utf8).split(separator:"\n").dropFirst()
var detail="Turn\tTask\tReceivedInTime\tTitleSeen\tStartSeen\tEndSeen\tVisible\n"
var score=0, delivered=0, verified=[Int](), missed=[Int](), groups=[String:[Int]]()
for (index,input) in checks.enumerated(){
    try autoreleasepool{
        let id=index+1, file=String(format:"pixels/%03d",id)
        let words:[String]
        if let data=try? String(contentsOfFile:file+".txt",encoding:.utf8){
            words=data.components(separatedBy:"\n")
        }else{
            words=try lines(file+".png")
            try words.joined(separator:"\n").write(toFile:file+".txt",atomically:true,encoding:.utf8)
        }
        let parts=input.split(separator:"\t",omittingEmptySubsequences:false).map(String.init)
        let task=parts[2],pass=parts[4]=="true"
        let start=Int(parts[1])!*1000+beginning
        let found=received.last{
            let time=$0["t"] as? Int ?? -1
            return time>=start && time<start+5000 && ($0["title"] as? String)==parts[8]
        }
        let body=answerKey(found?["answer"] as? String ?? "",math:task=="math")
        let title=clean(parts[8])
        let head=String(body.prefix(12)),tail=String(body.suffix(12))
        // Inspect text below the current status, not an older result,
        // user question or echoed voice caption. Only a full match counts.
        let status=words.firstIndex{ line in
            let value=clean(line)
            return value==title || (!title.isEmpty && value.hasSuffix(title) && value.count<=title.count+3)
        }
        let section=status.map{answerKey(words.dropFirst($0+1).joined(),math:task=="math")} ?? ""
        let sawHead = !head.isEmpty && section.contains(head)
        let sawTail = !tail.isEmpty && section.contains(tail)
        let ok = pass && status != nil && sawHead && sawTail
        delivered += pass ? 1:0
        if ok{score+=1;verified.append(id)}else{missed.append(id)}
        var group=groups[task] ?? [0,0]
        if ok{group[0]+=1}
        group[1]+=1;groups[task]=group
        detail += [String(id),task,String(pass),String(status != nil),String(sawHead),String(sawTail),String(ok)].joined(separator:"\t")+"\n"
    }
}
let report:Row=["slots":checks.count,"inTime":delivered,"visible":score,"unverifiedSlots":missed,"byTask":groups,
    "sampleSeconds":4.83,"scope":"Apple Vision found the current title and the first and last 12 normalized answer characters under it. Math accepts x or × as multiplication. OCR misses count as unverified. The independent timing and content test must also pass."]
let data=try JSONSerialization.data(withJSONObject:report,options:[.prettyPrinted,.sortedKeys])
try data.write(to:URL(fileURLWithPath:"visible.json"),options:.atomic)
try detail.write(toFile:"visible.tsv",atomically:true,encoding:.utf8)
print("\(score) verified on video, \(delivered) delivered on time, \(checks.count) requested")
