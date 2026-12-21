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
        models.onCatalog={ [weak self] choices in
            self?.wire.send(["kind":"catalog","models":choices])
        }
        models.onFeedback={ [weak self] helpful in self?.wire.send(["kind":"feedback","helpful":helpful]) }
        models.onSelection={ [weak self] choice in
            guard let self,self.connected,!self.presence.held else{return false}
            _=self.providers.save(model:choice)
            if self.agent.connected {
                self.wire.send(["kind":"preference","preference":choice])
            }
            return true
        }
        models.onSaveAPIKey={ [weak self] provider,key,done in
            guard let self else{ done(false,"Pilot not ready"); return }
            self.saveAPIKey(provider:provider,rawKey:key,completion:done)
        }
        models.onRemoveAPIKey={ [weak self] provider,done in
            guard let self else{ done(false,"Pilot not ready"); return }
            self.removeAPIKey(provider:provider,completion:done)
        }
        models.onUse={ [weak self] service,choice in
            guard let self else{return}
            switch service{
            case .local:
                useLocalModel()
                if !visible{toggle()}
                models.orderOut(nil)
            case .codex,.claude,.gemini:
                guard connected,!presence.held else{update("Pilot paused","Resume first");return}
                enableChat(preference:choice)
                if agent.connected{models.orderOut(nil)}
            case .other:exportSettings()
            }
        }
        models.onSetup={ [weak self] service in
            guard let self else{return}
            switch service{
            case .local:pickFolder()
            case .codex:addCodex()
            case .claude:addClaude()
            case .gemini:exportSettings()
            case .other:exportFleet()
            }
        }
        models.openClient={ [weak self] _,model,effort in self?.launchClaude(model,effort) }
    }
    private func launchClaude(_ model:String,_ effort:String){
        guard connected,!presence.held else{update("Pilot paused","Resume first");return}
        guard !agent.active else{update("\(payer.product) is working","Finish or stop it first");return}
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
