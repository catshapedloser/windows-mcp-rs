import Foundation

@main struct Replay {
    static func main() async throws {
        guard CommandLine.arguments.count>=2 else{exit(64)}
        let wire=PilotWire()
        let t0=DispatchTime.now().uptimeNanoseconds
        @Sendable func log(_ v:[String:Any]){
            var row=v
            row["ms"]=Int((DispatchTime.now().uptimeNanoseconds-t0)/1_000_000)
            var data=try! JSONSerialization.data(withJSONObject:row,options:[.sortedKeys])
            data.append(10);FileHandle.standardOutput.write(data)
        }
        let drafts=WritingDesk()
        drafts.changed={ item,visible in
            guard item.state != .writing else{return}
            log(["writer": item.state == .failed ? "failed" : item.mode.rawValue,
                 "id":item.id,"elapsed_us":item.elapsed,"body":item.body,"visible":visible,"unchanged":item.state == .unchanged])
        }
        wire.receive={v in
            log(v)
            // A physical stop ends the run, including the source. Never
            // acknowledge or resume it from a scripted replay.
            if v["phase"] as? String=="interrupted",
               (v["detail"] as? String)?.lowercased()=="stopped" {exit(75)}
            DispatchQueue.main.async{
                let id=(v["id"] as? NSNumber)?.uint64Value ?? 0
                switch v["phase"] as? String {
                case "results","draft","note_ready":drafts.detach()
                case "dismissed":drafts.cancelVisible()
                case "interrupted":drafts.clear()
                case "document":
                    drafts.detach()
                    if let mode=WritingDesk.Mode(rawValue:v["mode"] as? String ?? ""),
                       let body=v["body"] as? String{
                        if !drafts.ask(.init(id:id,mode:mode,source:body,note:"Synthetic")) {log(["writer":"rejected","id":id])}
                    }
                case "shorten":
                    if let last=drafts.visible{
                        let source=drafts.recent.first{$0.id==last}?.body ?? ""
                        _=drafts.shorten(id:id,body:source,detail:"Synthetic")
                    }
                default:break
                }
            }
        }
        guard wire.connect() else{exit(70)}
        if let root=ProcessInfo.processInfo.environment["PILOT_FOLDER"]{
            wire.send(["kind":"scope","path":root])
        }
        for path in CommandLine.arguments.dropFirst(){
        let speech=PilotSpeech(result:{id,final,text,audio in
            let packet:[String:Any]=["id":id,"kind":final ? "final":"partial","text":text]
            var recorded=packet
            if audio.isFinite{recorded["audio_end_ms"]=Int(1000*audio)}
            log(recorded)
            wire.send(packet)
        },state:{s in log(["source":s])})
        try await speech.run(file:URL(fileURLWithPath:path))
        try await Task.sleep(for:.milliseconds(800))
        for _ in 0..<100 where drafts.busy{try await Task.sleep(for:.milliseconds(100))}
        }
        wire.close()
    }
}
