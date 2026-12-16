import AppKit

@MainActor extension Controller{
    @objc func openSettings(){settings(.general)}
    func settings(_ page:SettingsPage){
        models.showSettings(page)
    }
    @objc func openModels(){
        models.show(.codex)
    }
    func configureModels(){
        models.shell.bind(self)
        models.requestCatalog={ [weak self] in self?.wire.send(["kind":"catalog"]) }
        if !diagnostics.enabled{models.directory.observeApplications()}
        pill.openModels={ [weak self] in self?.openModels() }
        pill.toolTip="Click Pip for settings and models. Drag the middle to move."
        models.onCatalog={ [weak self] choices in
            self?.wire.send(["kind":"catalog","models":choices])
        }
        models.onFeedback={ [weak self] helpful in self?.wire.send(["kind":"feedback","helpful":helpful]) }
        models.onSelection={ [weak self] choice in
            guard let self,self.connected,self.agent.connected,!self.pill.stopped else{return false}
            self.wire.send(["kind":"preference","preference":choice])
            return true
        }
        models.onUse={ [weak self] service,choice in
            guard let self else{return}
            switch service{
            case .local:
                localOnly()
                if !visible{toggle()}
                models.orderOut(nil)
            case .codex:
                guard connected,!pill.stopped else{update("Pilot paused","Resume first");return}
                wire.send(["kind":"preference","preference":choice])
                if !agent.connected{enableChat()}
                if agent.connected{models.orderOut(nil)}
            case .gemini,.other:exportSettings()
            case .claude:break
            }
        }
        models.onSetup={ [weak self] service in
            guard let self else{return}
            switch service{
            case .local:pickFolder()
            case .codex:addCodex()
            case .claude:addClaude()
            case .gemini:
                if let app=NSWorkspace.shared.urlForApplication(withBundleIdentifier:"com.google.GeminiMacOS"){
                    NSWorkspace.shared.open(app)
                }else{update("Gemini unavailable","Check Applications")}
            case .other:exportFleet()
            }
        }
        models.openClient={ [weak self] _,model,effort in self?.launchClaude(model,effort) }
    }
    private func launchClaude(_ model:String,_ effort:String){
        guard connected,!pill.stopped else{update("Pilot paused","Resume first");return}
        guard !agent.active else{update("Codex is working","Finish or stop it first");return}
        guard let tool=Bundle.main.url(forAuxiliaryExecutable:"PilotClaude"),
            let shell=NSWorkspace.shared.urlForApplication(withBundleIdentifier:"com.apple.Terminal") else{
            update("Launcher unavailable","Check your installation");return
        }
        do{
            let handoff=PilotWire.directory.appendingPathComponent("interactive.json")
            let data=try JSONSerialization.data(withJSONObject:["model":model,"effort":effort,"created":Date().timeIntervalSince1970])
            try data.write(to:handoff,options:.atomic)
            if agent.connected{connectCodex()}
            let config=NSWorkspace.OpenConfiguration()
            config.activates=true
            NSWorkspace.shared.open([tool],withApplicationAt:shell,configuration:config){[weak self] app,_ in
                DispatchQueue.main.async {
                    self?.update(app==nil ? "Launch failed":"Opening Claude Code",app==nil ? "Check Terminal":"Connect in Terminal")
                    if app != nil{self?.models.orderOut(nil)}
                }
            }
        }catch{update("Cannot prepare launch","Check folder access")}
    }
}
