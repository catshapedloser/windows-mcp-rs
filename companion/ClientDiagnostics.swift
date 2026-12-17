import AppKit

/// Synthetic client names over real MCP connections. This never starts an
/// agent, writes a client preference or submits a model request.
@MainActor extension Diagnostics {
    func exerciseSetup(_ app:Controller)async throws{
        let sandbox=PilotWire.directory.appendingPathComponent("sandbox").path
        let env=ProcessInfo.processInfo.environment
        guard env["HOME"]==sandbox,env["CODEX_HOME"]==sandbox+"/Codex",
              env["CLAUDE_CONFIG_DIR"]==sandbox+"/Claude",
              FileManager.default.fileExists(atPath:sandbox+"/test-folder") else{
            check("isolated_preferences",false);return
        }
        let directory=app.models.directory
        app.models.setBook(true)
        let n=AgentDirectory.names.count
        check("all_listed",await until({directory.candidates.count==n}))
        guard directory.candidates.count==n else{return}
        check("button",app.models.book.connect.isEnabled)
        app.models.book.connect.performClick(nil)
        check("entered",directory.busy)
        check("all_added",await until({AgentDirectory.names.allSatisfy{directory.entry($0.0).canRemove}}))
        check("verified",await until({app.models.book.note?.contains("saved links passed")==true}))
        check("no_double_add",!app.models.book.connect.isEnabled && !app.connectAllItem.isEnabled)
        check("test_again",app.models.book.test.isEnabled)
        app.models.book.test.performClick(nil)
        check("second_check_started",directory.operation == .testing)
        check("second_check_done",await until{directory.operation == .idle && app.models.book.test.isEnabled})
        check("not_fake_session",directory.liveCount==0)
        check("no_turn",!phases.contains("model_used"))
    }
    func exerciseConnections(_ app:Controller)async throws{
        let directory=app.models.directory
        directory.refresh(force:true)
        let ready=await until({directory.claude.registration != .checking})
        check("registrations_checked",ready)
        guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{check("core",false);return}
        var runners=[(Process,Pipe)]()
        func start(_ name:String,_ repeatHandshake:Bool=false)throws{
            let p=Process(),input=Pipe()
            p.executableURL=core;p.arguments=["--stdio"]
            p.standardOutput=FileHandle.nullDevice;p.standardError=FileHandle.nullDevice
            p.standardInput=input
            try p.run();runners.append((p,input))
            let message:[String:Any]=["jsonrpc":"2.0","id":1,"method":"initialize",
              "params":["protocolVersion":"2025-06-18","capabilities":[String:Any](),"clientInfo":["name":name,"version":"1"]]]
            let data=try JSONSerialization.data(withJSONObject:message)+Data([10])
            try input.fileHandleForWriting.write(contentsOf:data)
            if repeatHandshake{try input.fileHandleForWriting.write(contentsOf:data)}
        }
        func end(_ i:Int){try? runners[i].1.fileHandleForWriting.close()}
        defer{for (p,pipe) in runners{
            try? pipe.fileHandleForWriting.close()
            if p.isRunning{p.terminate()}
        }}
        try start("codex-cli",true)
        try start("claude-code")
        try start("gemini-cli")
        try start("custom-local")
        let joined=await until({directory.codex.live==1 && directory.claude.live==1 && directory.gemini.live==1 && directory.other==1})
        check("four_client_types",joined)
        guard joined else{return}
        check("menu_disables_duplicates",["codex","claude"].allSatisfy{app.registrationItems[$0]?.isEnabled==false})
        app.models.chooseProvider(.claude)
        check("picker_disables_duplicates",!app.models.other.isEnabled)
        try start("Claude Desktop")
        try start("LM Studio")
        try start("google-antigravity")
        try start("claude-code")
        check("seven_clients",await until({directory.claude.live==2 && directory.liveCount==8 && directory.entry("desktop").live==1 && directory.entry("lmstudio").live==1 && directory.entry("antigravity").live==1}))
        check("bulk_disabled",directory.candidates.isEmpty && !app.connectAllItem.isEnabled)
        check("all_identified",AgentDirectory.names.allSatisfy{directory.entry($0.0).live>0})
        check("all_rows",AgentDirectory.names.allSatisfy{app.registrationItems[$0.0]?.isEnabled==false})
        end(1)
        check("still_live",await until({directory.claude.live==1 && !app.models.other.isEnabled}))
        for i in [0,2,3,4,5,6,7]{end(i)}
        check("released",await until({directory.liveCount==0}))
        check("picker_restored",app.models.other.isEnabled==directory.claude.canAdd)
        check("no_window",!app.models.isVisible && !app.shelf.isVisible && !app.entry.isVisible)
        check("no_turn",!phases.contains("model_used"))
    }
}
