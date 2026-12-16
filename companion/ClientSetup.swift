import AppKit

@MainActor extension Controller{
    private static var program:URL{Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/PilotCore")}
    @objc func addCodex(){register("codex")}
    @objc func addClaude(){register("claude")}
    @objc func openAgents(){settings(.agents)}
    @objc func addClient(_ row:NSMenuItem){
        if let name=row.representedObject as? String{register(name)}
    }
    @objc func removeClient(_ row:NSMenuItem){
        if let name=row.representedObject as? String{register(name,remove:true)}
    }
    @objc func connectAll(){register("all")}
    func register(_ name:String,remove:Bool=false){
        let batch=name=="all"
        let selected=batch ? models.directory.startAll():[]
        guard batch ? !selected.isEmpty:models.directory.start(name,remove:remove) else{
            models.directory.refresh(force:true)
            update("Agent status",models.directory.entry(name).addTitle)
            return
        }
        let core=Self.program
        let title=batch ? "Agents":AgentDirectory.label(name)
        models.book.note=nil
        update(remove ? "Removing":"Connecting",title)
        pill.react(.thinking)
        Task { [weak self] in
            let result=await Task.detached(priority:.userInitiated){
                let p=Process(),out=Pipe()
                p.executableURL=core
                p.arguments=batch ? ["--connect-installed"]+selected:[remove ? "--remove-client":"--install-client",name]
                p.standardInput=FileHandle.nullDevice
                p.standardOutput=out;p.standardError=out
                do{
                    try p.run()
                    let data=out.fileHandleForReading.readDataToEndOfFile()
                    p.waitUntilExit()
                    if batch{
                        struct Result:Decodable{let added:[String];let check:[String]}
                        guard let report=try? JSONDecoder().decode(Result.self,from:data) else{return (false,"Refresh to check the apps.")}
                        if !report.check.isEmpty{return (false,"Added \(report.added.count). Check \(report.check.count) in Agents.")}
                        return (true,report.added.isEmpty ? "Already added":"Added \(report.added.count). Reopen the apps to use Pilot.")
                    }
                    let summary=String(decoding:data.prefix(256),as:UTF8.self).trimmingCharacters(in:.whitespacesAndNewlines)
                    return (p.terminationStatus==0,summary)
                }catch{return (false,"PilotCore is missing. Reinstall Pilot.")}
            }.value
            guard let self else{return}
            models.book.note=result.1
            models.directory.finished{ [weak self] in if batch && result.0{self?.checkAgentLinks()} }
            if models.isVisible && !models.book.isHidden{pill.react(result.0 ? .done:.puzzled);idle();return}
            if !visible {toggle()}
            update(result.0 ? title:"Connection issue",result.1)
            pill.react(result.0 ? .done:.puzzled)
            if result.0{idle()}
            else{
                writing.detach()
                shelf.showText("Couldn’t connect",title,result.1,action:false)
                presentShelf()
            }
        }
    }
    func checkAgentLinks(){
        guard models.directory.startTest() else{return}
        let core=Self.program
        Task{[weak self] in
            struct Entry:Decodable,Sendable{let passed:Bool}
            struct Check:Decodable,Sendable{let passed:Bool;let registrations:Int;let links:[String:Entry]}
            let detail=await Task.detached(priority:.userInitiated){()->Check? in
                let runner=Process(),pipe=Pipe()
                runner.executableURL=core;runner.arguments=["--check-clients"]
                runner.standardInput=FileHandle.nullDevice;runner.standardOutput=pipe;runner.standardError=FileHandle.nullDevice
                do{
                    try runner.run()
                    let data=pipe.fileHandleForReading.readDataToEndOfFile()
                    runner.waitUntilExit()
                    return try JSONDecoder().decode(Check.self,from:data)
                }catch{return nil as Check?}
            }.value
            guard let self else{return}
            if let detail,detail.passed{
                let lead=detail.registrations==1 ? "One saved link passed.":"All \(detail.registrations) saved links passed."
                models.book.note=lead+" Pilot answered a local task. Start a chat in an app to see it live."
            }else{
                let names=detail?.links.compactMap{ $0.value.passed ? nil:$0.key } ?? []
                let labels=names.map{AgentDirectory.label($0)}.sorted()
                models.book.note=labels.isEmpty ? "Settings changed or Pilot went offline. Refresh and try again.":"Check the saved link for "+labels.joined(separator:", ")+"."
            }
            models.directory.finished()
        }
    }
    static func clientInfo(fleet:Bool)->[String:Any]{
        let key=fleet ? "circuitpaw_fleet":"circuitpaw_pilot"
        return ["mcpServers":[key:["command":program.path,"args":[fleet ? "--fleet-stdio":"--stdio"]]]]
    }
    @objc func exportFleet(){saveSettings(true)}
    @objc func exportSettings(){saveSettings(false)}
    private func saveSettings(_ fleet:Bool){
        let dialog=NSSavePanel()
        dialog.allowedContentTypes=[.json]
        dialog.nameFieldStringValue=fleet ? "Pilot Fleet.json":"CircuitPaw Pilot.json"
        dialog.message="Import this MCP entry into your agent. Keep Pilot in the same location."
        dialog.begin{[weak self] choice in
            guard let self,choice == .OK,let url=dialog.url else{return}
            do{
                let bytes=try JSONSerialization.data(withJSONObject:Self.clientInfo(fleet:fleet),options:[.prettyPrinted,.sortedKeys,.withoutEscapingSlashes])
                try bytes.write(to:url,options:[.withoutOverwriting])
                guard try Data(contentsOf:url)==bytes else{throw CocoaError(.fileWriteUnknown)}
                update("MCP settings","Ready to import")
                pill.react(.done)
                idle()
            }catch{update("Choose a new name","File not saved");pill.react(.puzzled)}
        }
    }
}
