import Foundation

// Read only the simulator's own status receipts from a synthetic workload.
// Score outputs, never the echoed prompt or the fact that a call returned.
typealias Row=[String:Any]
func rows(_ name:String)throws->[Row]{
    try String(contentsOfFile:name,encoding:.utf8).split(separator:"\n").map{
        guard let record=try JSONSerialization.jsonObject(with:Data($0.utf8)) as? Row else{throw CocoaError(.fileReadCorruptFile)}
        return record
    }
}
func phrase(_ r:Row,_ name:String)->String{(r[name] as? String ?? "").lowercased().replacingOccurrences(of:",",with:"")}
func ms(_ r:Row)->Int{r["t"] as? Int ?? -1}
func proves(_ event:Row,_ type:String,_ marker:String)->Bool{
    let title=phrase(event,"title"),body=phrase(event,"answer")
    switch type{
    case "search","steer":
        return title=="found one" && body.contains(marker) && (body.contains(".md") || body.contains(".txt"))
    case "preview":return title=="reading" && body.contains(marker) && body.contains("unit")
    case "summary":return title=="summary ready" && body.contains(marker)
    case "reply","onepass":return title=="draft ready" && body.contains(marker)
    case "math":
        return title==marker && (phrase(event,"note").contains("calculator") || body.hasSuffix(" = "+marker))
    case "remember":return title=="saved on this mac" && body.contains(marker)
    case "recall":return body.contains(marker) && (title=="meeting place" || title=="cable storage" || title=="saved on this mac")
    case "list":return title=="saved in pilot" && body.contains(marker)
    case "wait":return title=="added to waiting list" && body.contains(marker) && body.contains("monitoring is off")
    case "pending":return title=="waiting for" && body.contains(marker) && body.contains("waiting")
    case "resolve":return title=="marked received" && body.contains(marker)
    case "clear":return title=="waiting for" && body.contains(marker)
    case "forget":return title=="forgotten" && body.contains(marker)
    case "drive":return title=="mac check" && body.contains(marker) && body.contains("running") && body.contains("sync")
    case "note":return title=="note ready" && body.contains(marker)
    case "report":
        if marker=="p441" {
            return title.contains("134.42") && body.contains("p441") && body.contains("100.20") && body.contains("unsent reply") && !body.contains("p447")
        }
        return body.contains(marker) && title.contains(marker)
    default:return false
    }
}
func percentile(_ raw:[Int],_ q:Double)->Int{
    let values=raw.sorted()
    return values.isEmpty ? -1:values[Int((Double(values.count-1)*q).rounded())]
}
let events=try rows("screen.jsonl")
let turns=try String(contentsOfFile:"cases.tsv",encoding:.utf8).split(separator:"\n")
let offset=Int(try String(contentsOfFile:"begin",encoding:.utf8))!
let host=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:"mac.json"))) as! Row
let source=try String(contentsOfFile:"source",encoding:.utf8)
let transcripts=(try? rows("heard.jsonl")) ?? []
var audit="Turn\tSeconds\tTask\tPace\tVerified\tFirst result after command audio starts (ms)\tExpected\tHeard\tShown\n"
var actions=[String:[Int]](),delays=[Int](),appDelays=[Int](),missed=[Int]()
for (i,line) in turns.enumerated(){
    let cols=line.split(separator:"\t").map(String.init)
    let start=Int(cols[0])!,kind=cols[2],marker=cols[3].lowercased()
    let window=events.filter{ms($0)>=start+offset && ms($0)<start+offset+5000}
    let final=window.last{phrase($0,"title")=="working"}
    let prompt=final?["prompt"] as? String ?? ""
    // The requested outcome must arrive after the final command, before
    // the next sentence starts. Partial previews do not earn credit.
    let verified=window.first{evt in
        guard let final,ms(evt)>=ms(final),evt["prompt"] as? String==prompt,!prompt.isEmpty else{return false}
        return proves(evt,kind,marker)
    }
    var score=actions[kind] ?? [0,0]
    score[1]+=1
    var elapsed=""
    if let verified,let final{
        score[0]+=1
        let t=ms(verified)-offset-start
        delays.append(t);elapsed=String(t)
        appDelays.append(ms(verified)-ms(final))
    }else{missed.append(i+1)}
    actions[kind]=score
    let title=(verified ?? window.last ?? [:])["title"] as? String ?? ""
    audit += [String(i+1),String(start/1000),kind,cols[5],String(verified != nil),elapsed,cols[4],prompt,title]
        .map{$0.replacingOccurrences(of:"\n",with:" ")}.joined(separator:"\t")+"\n"
}
let rtts=events.compactMap{$0["rtt"] as? Int}.filter{$0>=0}
let duration=host["activeSeconds"] as? Double ?? 0
let result:Row=[
  "planned":turns.count,"verifiedOnPhone":delays.count,"missedTurns":missed,
  "source":source,"timing":"First verified response recorded in phone state, within each 5 second slot. Includes spoken words. No human touch or microphone.",
  "perTaskVerifiedAndTotal":actions,"activeSeconds":duration,
  "statusPackets":events.count,"receivedSpeechFinals":transcripts.filter{$0["final"] as? Bool==true}.count,
  "receivedSpeechPartials":transcripts.filter{$0["final"] as? Bool==false}.count,
  "audioSlotStartToResultMs":["median":percentile(delays,0.50),"p95":percentile(delays,0.95)],
  "workingStatusToResultMs":["median":percentile(appDelays,0.50),"p95":percentile(appDelays,0.95)],
  "roundtripSamplesMs":["median":percentile(rtts,0.50),"p95":percentile(rtts,0.95)],
  "hostWorkloadPass":host["passed"] as? Bool ?? false,"perfect":missed.isEmpty && duration>600 && host["passed"] as? Bool==true]
let bytes=try JSONSerialization.data(withJSONObject:result,options:[.prettyPrinted,.sortedKeys])
try bytes.write(to:URL(fileURLWithPath:"summary.json"),options:.atomic)
try audit.write(toFile:"checks.tsv",atomically:true,encoding:.utf8)
print("Verified",delays.count,"of",turns.count,"in",Int(duration),"seconds.")
