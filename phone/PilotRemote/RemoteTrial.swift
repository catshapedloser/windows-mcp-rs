#if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
import Foundation
import SwiftUI
import Speech

/// Only the development simulator target can accept a test invitation. The
/// UI test exercises the production session, encoder, renderer and controls.
@MainActor extension RemoteSession{
    struct Trial:Decodable{
        let invitation:String
        let points:[[Double]]
        let mode:String
    }
    private var base:URL{URL.cachesDirectory}
    func proofStart()async{
        let file=base.appendingPathComponent("PilotTrial")
        guard let bytes=try? Data(contentsOf:file),let trial=try? JSONDecoder().decode(Trial.self,from:bytes) else{return}
        do{try FileManager.default.removeItem(at:file)}catch{return}
        proofPoints=trial.points;proofMode=trial.mode
        trialStart=CACurrentMediaTime()
        recordTrial("start")
        if trial.mode=="restore"{
            guard proofRestore() else{recordTrial("invalid");return}
        }else if ["digits","trust"].contains(trial.mode),let ticket=Invitation.decode(trial.invitation){
            if trial.mode=="digits"{proofMode="tasks"}
            guard !enterCode("000 000"),!enterCode("000"),!online else{recordTrial("fixture invalid");return}
            recordTrial("unmatched digits held")
            let pending=base.appendingPathComponent("PilotDevice"+ticket.number+".pilot")
            do{try JSONEncoder().encode([ticket]).write(to:pending,options:[.atomic,.completeFileProtection])}
            catch{recordTrial("fixture invalid");return}
            refreshDevices()
            guard devices.filter({$0.number==ticket.number}).count==1,devices.contains(where:{$0.id==ticket.id}) else{recordTrial("invalid");return}
            recordTrial("one device in picker")
            trialNumber=ticket.number
            codeEntry=true
            for _ in 0..<100{
                if online{break}
                try? await Task.sleep(for:.milliseconds(50))
            }
            trialNumber=nil
            guard online,DeviceInbox.find(ticket.number)==nil else{recordTrial("fixture invalid");return}
            recordTrial("entered device number")
        }else{useCode(trial.invitation)}
        Task{[weak self] in
            for _ in 0..<(trial.mode=="journey" ? 7500:350){
                try? await Task.sleep(for:.milliseconds(100))
                guard let self else{return}
                if case .disconnected=self.phase{self.recordTrial("disconnected");return}
                if self.observed.last=="complete"{return}
            }
            self?.recordTrial("timeout")
        }
    }
    func proofStatus(){
        guard trialStart>0 else{return}
        if observed.count==1{recordTrial("joined")}
        if ["pairedform","agentform","localform","autoform"].contains(proofMode),let state=status?.viewState{
            if state == .setup && !observed.contains("view disabled"){
                recordTrial("view disabled")
                preview(.start)
            }
            if state == .control && !observed.contains("tap View"){
                recordTrial("tap View")
                preview(.start)
            }
        }
        if proofMode=="journey"{
            if !hasDriven && canDirect{
                hasDriven=true
                Task{await self.journey()}
            }
            logStatus()
            return
        }
        let response=status?.note ?? ""
        if !response.isEmpty,priorReply != response{
            priorReply=response
            let known=["Tap an editable field first.","Field selected. Use the keyboard to type.","Text verified","Checked","Unchecked","Press sent","View changed. Tap again.","Can’t reach that control.","Control didn’t respond.","Use desktop sharing for this control.","Text wasn’t verified. Check the field."]
            recordTrial(known.contains(response) ? response:"status")
        }
        if ["trust","restore"].contains(proofMode),!hasDriven,canDirect{
            hasDriven=true
            Task{await self.testSavedPair()}
        }
        if proofMode=="space",!hasDriven,canDirect,catalog != nil{
            hasDriven=true
            Task{
                let prompts=[("Clear my temp data for some soace","retired build"),("How about now","free on this Mac"),("Please free up some more disk space","Nothing removed")]
                for (n,task) in prompts.enumerated(){
                    try? await Task.sleep(for:.milliseconds(n==0 ? 720:2000))
                    compose=task.0
                    recordTrial("request "+String(n+1));submit()
                    for _ in 0..<300 {
                        if let status,status.prompt==task.0,status.reply.contains(task.1){
                            recordTrial("verified "+String(n+1));break
                        }
                        try? await Task.sleep(for:.milliseconds(20))
                    }
                    if status?.reply.contains(task.1) != true{recordTrial("unexpected result");break}
                }
                try? await Task.sleep(for:.milliseconds(1550));recordTrial("complete")
            }
        }
        if proofMode=="care",!hasDriven,canDirect,let menu=catalog,!menu.items.isEmpty{
            hasDriven=true
            recordTrial("models available")
            Task{
                try? await Task.sleep(for:.milliseconds(580))
                compose="Clear some of my temp cache and make sure my Google Drive is running and syncing"
                recordTrial("maintenance sent");submit()
                for _ in 0..<300 {
                    if let text=status?.reply,text.contains("Cleared 1 old Pilot preview"),text.contains("Google Drive is running"){
                        recordTrial("maintenance verified")
                        break
                    }
                    try? await Task.sleep(for:.milliseconds(15))
                }
                try? await Task.sleep(for:.milliseconds(2250))
                compose="There are 19 trays with 27 seals each. Nine seals failed. How many good seals are left? Only give the number."
                recordTrial("model sent");submit()
                for _ in 0..<1100{
                    if status?.reply.trimmingCharacters(in:.whitespacesAndNewlines.union(.punctuationCharacters))=="504"{
                        recordTrial("model correct");break
                    }
                    try? await Task.sleep(for:.milliseconds(20))
                }
                try? await Task.sleep(for:.milliseconds(1300))
                recordTrial("complete")
            }
        }
        if proofMode=="choices",!hasDriven,canDirect,let menu=catalog{
            hasDriven=true
            Task{
                guard let target=menu.items.first(where:{$0.efforts.contains("high")}) else{recordTrial("fixture invalid");return}
                modelSheet=true
                for request in [
                    RemotePick(model:"",effort:"",priority:.quality),
                    RemotePick(model:target.id,effort:"",priority:.quality),
                    RemotePick(model:target.id,effort:"high",priority:.quality),
                    RemotePick(model:"",effort:"",priority:.speed),
                    RemotePick(model:target.id,effort:"high",priority:.speed)
                ]{
                    try? await Task.sleep(for:.milliseconds(730))
                    choose(request)
                    for _ in 0..<70{
                        if catalog?.selection==request{break}
                        try? await Task.sleep(for:.milliseconds(50))
                    }
                    guard catalog?.selection==request else{recordTrial("fixture invalid");return}
                    recordTrial(request.model.isEmpty ? "automatic "+request.priority.rawValue:"model "+(request.effort.isEmpty ? "default":request.effort))
                }
                try? await Task.sleep(for:.milliseconds(850))
                recordTrial("complete")
            }
        }
        if proofMode=="tasks",!hasDriven,canDirect{
            hasDriven=true
            Task{
                try? await Task.sleep(for:.milliseconds(800));compose="Total the open parts requests and draft a reply for the largest one";submit()
                for _ in 0..<75{
                    if let result=status?.reply,result.contains("P441") && result.contains("$134.42") && !result.contains("P447"){
                        recordTrial("reply visible")
                        break
                    }
                    try? await Task.sleep(for:.milliseconds(50))
                }
                try? await Task.sleep(for:.milliseconds(1000));recordTrial("complete")
            }
        }
    }
    private func testSavedPair()async{
        func expect(_ event:String,_ test:()->Bool)async->Bool{
            for _ in 0..<250 {
                if test(){recordTrial(event);return true}
                try? await Task.sleep(for:.milliseconds(20))
            }
            recordTrial("missing "+event);recordTrial("invalid")
            return false
        }
        guard await expect("saved", {current?.durable==true && status?.pairing == .saved}) else{return}
        if proofMode=="restore"{
            compose="What is my dispatch board?";submit()
            guard await expect("recalled after restart",{status?.reply=="https://tickets.example.invalid/Dispatch"}) else{return}
            try? await Task.sleep(for:.seconds(1))
            recordTrial("complete");return
        }
        try? await Task.sleep(for:.milliseconds(460))
        compose="Remember my dispatch board is https://tickets.example.invalid/Dispatch"
        recordTrial("local request");submit()
        guard await expect("saved board",{status?.reply.contains("https://tickets.example.invalid/Dispatch")==true}) else{return}
        try? await Task.sleep(for:.milliseconds(850))
        pause();recordTrial("phone background")
        try? await Task.sleep(for:.milliseconds(540))
        foreground()
        guard await expect("phone foreground",{online && canDirect && current?.durable==true}),await expect("restored answer",{status?.reply.contains("/Dispatch")==true}) else{return}
        try? await Task.sleep(for:.milliseconds(500))
        recordTrial("interrupt link");proofDrop()
        guard await expect("lost connection",{!online}),await expect("auto reconnect",{online && canDirect && current?.durable==true}) else{return}
        guard await expect("no duplicate",{status?.reply.contains("/Dispatch")==true && history.current==1}) else{return}
        try? await Task.sleep(for:.milliseconds(560))
        stop()
        guard await expect("tasks stopped",{!canDirect && status?.canResume==true}) else{return}
        try? await Task.sleep(for:.milliseconds(950))
        resume()
        guard await expect("explicit resume",{canDirect && status?.canResume==false}) else{return}
        try? await Task.sleep(for:.milliseconds(620))
        compose="What is 63 times 4?";submit()
        guard await expect("fresh answer",{status?.reply.contains("252")==true || status?.note.contains("252")==true}) else{return}
        guard await expect("answer time",{elapsed(history.current) != nil}) else{return}
        try? await Task.sleep(for:.milliseconds(1000))
        recordTrial("complete")
    }
    func proofFrame(_ seq:UInt64){
        guard trialStart>0 else{return}
        trialFrames+=1
        if trialFrames==1{recordTrial("video")}
        if ["form","pairedform","agentform","localform","autoform"].contains(proofMode),trialFrames<80{recordTrial("submitted")}
        guard !hasDriven,canControl || proofMode=="watch" else{return}
        hasDriven=true
        Task{
            do{
                if proofMode=="watch"{
                    try await Task.sleep(for:.seconds(4));recordTrial("complete");return
                }
                guard proofPoints.count==5,proofPoints.allSatisfy({$0.count==2}) else{recordTrial("fixture invalid");return}
                try await Task.sleep(for:.seconds(1))
                if ["agentform","localform","autoform"].contains(proofMode){
                    guard canDirect,proofMode=="localform" || (status?.provider == .connected && catalog != nil) else{recordTrial("provider unavailable");return}
                    compose=proofMode=="agentform" ? "In Parts desk, fill in Request number P416, set Assigned team to Parts, draft a short unsent reply asking about stock and pickup. Include the item and total from that row. Check Reviewed for pickup and click Save draft." :
                        "In Parts desk, set Request number to P416, set Assigned team to Parts, set Reply to “Three desktop label printers total $466.95. Please confirm stock before pickup.”, check Reviewed for pickup and click Save draft."
                    try await Task.sleep(for:.milliseconds(620))
                    submit()
                    recordTrial("one request")
                    for _ in 0..<550{
                        if status?.reply.contains("The app shows Saved.")==true{break}
                        try await Task.sleep(for:.milliseconds(42))
                    }
                    guard status?.reply.contains("The app shows Saved.")==true,
                          status?.reply.contains("3 fields")==true,status?.reply.contains("1 checkbox")==true
                    else{recordTrial("no proof");return}
                    recordTrial("verified receipt")
                }else{
                sendText("Must not land before selecting a field")
                try await Task.sleep(for:.milliseconds(500))
                let values=["P416","Parts","Three desktop label printers total $466.95. Please confirm stock before pickup."]
                for (i,coords) in proofPoints.enumerated(){
                    guard online && canControl else{recordTrial("control lost");return}
                    tap(CGPoint(x:coords[0],y:coords[1]));recordTrial("tap \(i)")
                    try await Task.sleep(for:.milliseconds(350))
                    if i<values.count{sendText(values[i]);recordTrial("text \(i)")}
                    try await Task.sleep(for:.milliseconds(550))
                }
                }
                try await Task.sleep(for:.milliseconds(2400))
                if ["pairedform","agentform","localform","autoform"].contains(proofMode){
                    preview(.finish);recordTrial("end view")
                    for _ in 0..<120{
                        if canDirect,status?.tasksOnly==true,!canControl,!hasPicture{break}
                        try await Task.sleep(for:.milliseconds(20))
                    }
                    guard canDirect,status?.tasksOnly==true,!canControl,!hasPicture else{recordTrial("control lost");return}
                    recordTrial("tasks restored")
                    compose="What is 19 times 8?"
                    submit()
                    for _ in 0..<180{
                        if status?.reply.contains("152")==true{break}
                        try await Task.sleep(for:.milliseconds(20))
                    }
                    guard status?.reply.contains("152")==true else{recordTrial("control lost");return}
                    recordTrial("answer without reconnect")
                    try await Task.sleep(for:.milliseconds(1450))
                }
                recordTrial("complete")
            }catch{recordTrial("cancelled")}
        }
    }
    private func logStatus(){
        guard let state=status,let trialLog else{return}
        let record:[String:Any]=["t":Int((CACurrentMediaTime()-trialStart)*1000),"title":state.activity,
            "note":state.note,"answer":state.reply,"prompt":state.prompt,"rtt":response ?? -1,
            "turn":history.current,"remembered":history.entries.count,
            "finished":state.completed?.id ?? 0,"earlier":history.earlier.count]
        if var data=try? JSONSerialization.data(withJSONObject:record){data.append(10);try? trialLog.write(contentsOf:data)}
    }
    private func journey()async{
        let files=FileManager.default
        let logs=base.appendingPathComponent("PilotJourney.jsonl")
        let pipe=base.appendingPathComponent("PilotUtterances.jsonl")
        let begin=base.appendingPathComponent("PilotBegin")
        let input=base.appendingPathComponent("PilotVoice.wav")
        let route=base.appendingPathComponent("PilotSource")
        do{
            guard files.createFile(atPath:logs.path,contents:Data()) else{throw CocoaError(.fileWriteUnknown)}
            trialLog=try FileHandle(forWritingTo:logs)
            defer{try? trialLog?.close();trialLog=nil}
            try await Task.sleep(for:.milliseconds(300))
            let installed=await SpeechTranscriber.installedLocales.contains{$0.identifier.replacingOccurrences(of:"_",with:"-")=="en-US"}
            let native=SpeechTranscriber.isAvailable && installed
            try (native ? "Simulator":"MacBook").write(to:route,atomically:true,encoding:.utf8)
            let t=Int((CACurrentMediaTime()-trialStart)*1000)
            try String(t).write(to:begin,atomically:true,encoding:.utf8)
            if native{
                let speech=PilotSpeech(result:{[weak self] _,final,text,_ in
                    Task{@MainActor in self?.speechResult(text,final:final)}
                })
                try await speech.run(file:input)
            }else{
                for _ in 0..<500 where !files.fileExists(atPath:pipe.path){try await Task.sleep(for:.milliseconds(20))}
                let reader=try FileHandle(forReadingFrom:pipe)
                defer{try? reader.close()}
                var pending=Data(),finished=false
                while online && !finished && CACurrentMediaTime()-trialStart<740{
                    if let bytes=try reader.read(upToCount:65536),!bytes.isEmpty{
                        pending.append(bytes)
                        while let eol=pending.firstIndex(of:10){
                            let line=pending.prefix(upTo:eol)
                            let event=try JSONSerialization.jsonObject(with:line) as? [String:Any]
                            pending.removeSubrange(...eol)
                            if event?["finished"] as? Bool==true{finished=true;break}
                            if let text=event?["text"] as? String,let final=event?["final"] as? Bool{
                                speechResult(text,final:final)
                            }
                        }
                    }else{try await Task.sleep(for:.milliseconds(12))}
                }
                guard finished else{recordTrial("timeout");return}
            }
            try await Task.sleep(for:.milliseconds(600))
            recordTrial("complete")
        }catch{recordTrial("cancelled")}
    }
    func recordTrial(_ event:String){
        observed.append(event)
        trialEvents.append(["ms":Int((CACurrentMediaTime()-trialStart)*1000),"event":event,"frames":trialFrames])
        var info:[String:Any]=["events":trialEvents,"pingMs":response ?? -1,"frames":trialFrames,"fps":videoFPS,"control":canControl,"direct":canDirect]
        if let code=proofKeychainStatus{info["localStore"]=code}
        try? JSONSerialization.data(withJSONObject:info,options:.sortedKeys).write(to:base.appendingPathComponent("PilotReceipt.json"),options:.atomic)
    }
}
#endif
