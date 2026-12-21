import AppKit

struct LocalModelCardItem:Equatable {
    let key:String
    let badgeLine:String
    let selectable:Bool
    let isActive:Bool
    let blockReason:String?
    let integrityVerified:Bool
    let provenanceStatus:String?
}

@MainActor final class ModelPanel:NSPanel {
    typealias Dict=[String:Any]
    enum Provider:String,CaseIterable {
        case local="This Mac",codex="ChatGPT",claude="Claude",gemini="Gemini",other="Another MCP agent"
        static func fromClient(_ raw:String)->Provider?{
            if let direct=Provider(rawValue:raw){return direct}
            switch raw.lowercased(){
            case "claude code","claude","anthropic":return .claude
            case "chatgpt","openai","codex":return .codex
            case "gemini","google":return .gemini
            case "local","this mac","holo4":return .local
            default:return nil
            }
        }
    }
    struct ProviderReadiness {
        var loaded=false
        var chatgptPlan=false, chatgptApiSaved=false, chatgptApiDry=false, chatgptReady=false
        var chatgptStatus="Checking..."
        var claudeCli=false, claudePlan=false, claudeApiSaved=false, claudeReady=false
        var claudeStatus="Checking..."
        var geminiCli=false, geminiApp=false, geminiReady=false
        var geminiStatus="Checking..."
        var localActive="", localVerified=false, localReady=false
        var localStatus="Checking..."
        var recommended="chatgpt"
    }
    let shell=SettingsShell()
    private final class Controls:NSView{override var isFlipped:Bool{true}}
    private let formView=Controls(frame:.init(x:0,y:0,width:538,height:623))
    let directory=AgentDirectory()
    let book=ConnectionBook(frame:NSRect(x:0,y:105,width:538,height:518))
    var hasVerifiedLocalModel:Bool {
        readiness.localReady || !localActiveKey.isEmpty || localCards.contains(where:{$0.selectable})
    }
    private let heading=NSTextField(labelWithString:"Models")
    var bookButton:NSButton{shell.button(for:book.isHidden ? .agents:.models)}
    private let strip=AgentStrip(frame:NSRect(x:27,y:118,width:484,height:40))
    private let quickBar=NSSegmentedControl(labels:["Auto","ChatGPT","Claude","Gemini","Local"],trackingMode:.selectOne,target:nil,action:nil)
    let provider=NSPopUpButton(),model=NSPopUpButton(),effort=NSPopUpButton()
    let priority=NSSegmentedControl(labels:["Balanced","Faster","Quality"],trackingMode:.selectOne,target:nil,action:nil)
    private let billingCaption=NSTextField(labelWithString:"Billing")
    let billingMode=NSSegmentedControl(labels:["Auto","Plan","API Key"],trackingMode:.selectOne,target:nil,action:nil)
    private let apiKeyCaption=NSTextField(labelWithString:"API key")
    let apiKeyField=NSSecureTextField()
    let apiKeySave=NSButton(title:"Save Key",target:nil,action:nil)
    let apiKeyRemove=NSButton(title:"Remove",target:nil,action:nil)
    let apiKeyNote=NSTextField(labelWithString:"")
    let main=NSButton(title:"Use on this Mac",target:nil,action:nil)
    let other=NSButton(title:"",target:nil,action:nil)
    let stats=NSButton(title:"View history",target:nil,action:nil)
    let reload=PilotButton("arrow.clockwise","Refresh available models")
    let summary=NSTextField(wrappingLabelWithString:"")
    let descriptionText=NSTextField(wrappingLabelWithString:"")
    let signed=NSTextField(labelWithString:"")
    let live=NSTextField(labelWithString:"")
    let good=PilotButton("hand.thumbsup","That answer helped")
    let bad=PilotButton("hand.thumbsdown","That answer missed")
    private var readiness=ProviderReadiness()
    private var apiKeyFeedback=""
    private var apiKeyFeedbackError=false
    private var autoQuickSelected=false
    var onSaveAPIKey:((String,String,@escaping (Bool,String)->Void)->Void)?
    var onRemoveAPIKey:((String,@escaping (Bool,String)->Void)->Void)?
    var choices=[Dict]()
    var samples=[Dict]()
    private(set) var checked=[Dict]()
    private var localCards=[LocalModelCardItem]()
    private var localActiveKey=""
    private var localFellBackFromPin=false
    private var localSavingsPill=""
    private var localLoaded=false
    var onLocalModelsUpdated:(()->Void)?
    var localInventorySnapshot:RemoteLocalInventory?{
        guard localLoaded else{return nil}
        let cards=localCards.prefix(8).map{card in
            RemoteLocalModel(
                key:card.key,
                badgeLine:card.badgeLine,
                selectable:card.selectable,
                isActive:card.isActive,
                blockReason:card.blockReason,
                integrityVerified:card.integrityVerified,
                provenanceStatus:card.provenanceStatus
            )
        }
        return RemoteLocalInventory(
            activeKey:localActiveKey.isEmpty ? nil:localActiveKey,
            fellBackFromPin:localFellBackFromPin,
            savingsPill:localSavingsPill,
            cards:cards
        )
    }
    @discardableResult
    func selectLocalModelFromPhone(_ key:String, verifiedInventory:[RemoteLocalModel]?=nil)->Bool{
        let clean=key.trimmingCharacters(in:.whitespacesAndNewlines)
        let activeInventory=localInventorySnapshot?.cards ?? verifiedInventory
        let decision=LocalModelSelectionGate.canSelect(key:clean,inventory:activeInventory)
        guard decision.allowed else{return false}
        localPinnedKey=clean
        refreshLocalModels()
        return true
    }
    private var localPinnedKey:String{
        get{UserDefaults.standard.string(forKey:"PilotLocalModelKey") ?? ""}
        set{UserDefaults.standard.set(newValue,forKey:"PilotLocalModelKey")}
    }
    private var measuredTables:String {
        guard let best=TimingPage.sorted(checked).first,let id=best["model"] as? String,
              let ms=best["duration_ms"] as? Int else{return ""}
        return String(format:"%@   ·   %.2f s median   ·   %d models checked",TimingPage.label(id),Double(ms)/1000,checked.count)
    }
    private var current=Dict()
    private enum SelectionState {
        case settled
        case applying(model:String,effort:String,priority:String)
        case failed(String)
    }
    private var selectionState=SelectionState.settled
    private var requestedProvider:Provider?
    var onSelection:((Dict)->Bool)?
    private var selection:Dict{
        var modelId = picked
        var prov = ""
        switch group {
        case .codex:
            prov = autoQuickSelected ? "auto" : "chatgpt"
        case .claude:
            prov = "claude"
            if modelId.isEmpty { modelId = "claude-sonnet" }
            else if !modelId.hasPrefix("claude-") { modelId = "claude-" + modelId }
        case .gemini:
            prov = "gemini"
            if modelId.isEmpty { modelId = "gemini-4-carbon" }
        case .local:
            prov = "local"
        case .other:
            prov = ""
        }
        return [
            "model": modelId,
            "effort": pickedEffort,
            "priority": priorities[max(0,priority.selectedSegment)],
            "billing": billingValues[max(0,billingMode.selectedSegment)],
            "provider": prov
        ]
    }
    func selectionFailed(_ message:String){
        selectionState = .failed(message)
        if group == .codex{chooseProvider(.codex)}
        else{redraw()}
    }
    private func applySelection(){
        guard group == .codex || group == .claude || group == .gemini else{return}
        let values=selection
        selectionState = .applying(model:values["model"] as? String ?? "",effort:pickedEffort,priority:priorities[max(0,priority.selectedSegment)])
        if onSelection?(values) != true {
            selectionState = .settled
        }
        redraw()
    }
    private var planReady:Bool?
    var phoneChoice:String{current["model"] as? String ?? ""}
    private(set) var mobileChoices=[RemoteModels.Choice]()
    var phoneCatalog:RemoteModels?{
        guard !mobileChoices.isEmpty,planReady==true else{return nil}
        let priority=RemotePick.Priority(rawValue:current["priority"] as? String ?? "") ?? .speed
        let pick=RemotePick(model:phoneChoice,effort:current["effort"] as? String ?? "",priority:priority)
        return RemoteModels(items:mobileChoices,selection:pick)
    }
    func phonePreference(_ data:Data)->Dict?{
        guard let menu=phoneCatalog else{return nil}
        let pick:RemotePick
        if let request=try? JSONDecoder().decode(RemotePick.self,from:data){
            pick=request
        }else if let name=String(data:data,encoding:.utf8){
            pick=RemotePick(model:name,effort:"",priority:menu.selection.priority)
        }else{return nil}
        guard menu.valid(pick) else{return nil}
        return ["model":pick.model,"effort":pick.effort,"priority":pick.priority.rawValue]
    }
    private func refreshMobileModels(){
        var seen=Set<String>(),size=0
        mobileChoices=choices.compactMap{row in
            guard let id=row["id"] as? String,!id.isEmpty,id.utf8.count<=90,
                seen.insert(id).inserted,seen.count<=96 else{return nil}
            let label=String((row["label"] as? String ?? id).replacingOccurrences(of:"-",with:" ").prefix(72))
            let efforts=Array((row["efforts"] as? [String] ?? []).filter{!$0.isEmpty && $0.utf8.count<=24}.prefix(12))
            size += label.utf8.count+id.utf8.count+efforts.joined().utf8.count+96
            guard size<=14000 else{return nil}
            return RemoteModels.Choice(id:id,label:label.isEmpty ? id:label,efforts:efforts)
        }
    }
    /// Whose plan the chosen model runs on.
    private var plan:String{
        let m=(current["model"] as? String ?? "").lowercased()
        let p=(current["provider"] as? String ?? "").lowercased()
        if m.hasPrefix("claude-") || p == "claude" { return "Claude" }
        if m.hasPrefix("gemini-") || p == "gemini" { return "Gemini" }
        if m.hasPrefix("holo") || p == "local" { return "Holo4" }
        return "ChatGPT"
    }
    var selectedName:String {
        let key=current["model"] as? String ?? ""
        let item=choices.first{key.isEmpty ? $0["default"] as? Bool==true : $0["id"] as? String==key}
        let alias=(item?["label"] as? String)?.split(separator:"-").last.map(String.init) ?? "Auto"
        let effort=current["effort"] as? String ?? ""
        let label=key.isEmpty ? "Auto":alias
        return effort.isEmpty ? label:label+" · "+effort.capitalized
    }
    func detected(_ yes:Bool){
        planReady=yes
        directory.signedIn("codex",yes)

        redraw()
    }
    func checkOtherAgents(){
        directory.refresh()
        refreshReadiness()
        let gemini=NSWorkspace.shared.urlForApplication(withBundleIdentifier:"com.google.GeminiMacOS") != nil
        provider.item(at:3)?.title=gemini ? "Gemini     App installed":"Gemini     MCP settings"
        guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{return}
        Task {
            let ok=await Task.detached(priority:.utility){
                let p=Process()
                p.executableURL=core;p.arguments=["--check-claude"]
                p.standardOutput=FileHandle.nullDevice;p.standardError=FileHandle.nullDevice;p.standardInput=FileHandle.nullDevice
                do{try p.run();p.waitUntilExit();return p.terminationStatus==0}catch{return false}
            }.value
            claudeReady=ok
            directory.signedIn("claude",ok)

            redraw()
        }
    }
    func refreshReadiness(){
        guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{return}
        Task {
            let data=await Task.detached(priority:.utility){()->Data? in
                let p=Process(),pipe=Pipe()
                p.executableURL=core;p.arguments=["--provider-readiness"]
                p.standardOutput=pipe;p.standardError=FileHandle.nullDevice;p.standardInput=FileHandle.nullDevice
                do{try p.run()}catch{return nil}
                let out=pipe.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                return p.terminationStatus==0 ? out:nil
            }.value
            guard let data,let root=try? JSONSerialization.jsonObject(with:data) as? Dict else{return}
            var next=ProviderReadiness()
            next.loaded=true
            if let cg=root["chatgpt"] as? Dict {
                next.chatgptPlan=cg["plan_ready"] as? Bool ?? false
                next.chatgptApiSaved=cg["api_key_saved"] as? Bool ?? false
                next.chatgptApiDry=cg["api_credit_dry"] as? Bool ?? false
                next.chatgptReady=cg["ready"] as? Bool ?? false
                next.chatgptStatus=cg["status"] as? String ?? "Needs sign-in or API key"
            }
            if let cl=root["claude"] as? Dict {
                next.claudeCli=cl["cli_installed"] as? Bool ?? false
                next.claudePlan=cl["plan_ready"] as? Bool ?? false
                next.claudeApiSaved=cl["api_key_saved"] as? Bool ?? false
                next.claudeReady=cl["ready"] as? Bool ?? false
                next.claudeStatus=cl["status"] as? String ?? "Needs sign-in or API key"
                claudeReady=next.claudeReady
                directory.signedIn("claude",next.claudeReady)
            }
            if let gm=root["gemini"] as? Dict {
                next.geminiCli=gm["cli_installed"] as? Bool ?? false
                next.geminiApp=gm["app_installed"] as? Bool ?? false
                next.geminiReady=gm["ready"] as? Bool ?? false
                next.geminiStatus=gm["status"] as? String ?? "Install Antigravity CLI"
            }
            if let lc=root["local"] as? Dict {
                next.localActive=lc["active_model"] as? String ?? ""
                next.localVerified=lc["verified"] as? Bool ?? false
                next.localReady=lc["ready"] as? Bool ?? false
                next.localStatus=lc["status"] as? String ?? "Local commands"
            }
            next.recommended=root["recommended"] as? String ?? "chatgpt"
            readiness=next
            redraw()
        }
    }
    var onCatalog:(([Dict])->Void)?
    var requestCatalog:(()->Void)?
    var onUse:((Provider,Dict)->Void)?
    var onSetup:((Provider)->Void)?
    var onFeedback:((Bool)->Void)?
    var openClient:((Provider,String,String)->Void)?
    private var connected=false
    private var running=false
    private var allowRating=false
    private enum CatalogState: Equatable {
        case idle, checking(Provider, UUID)
    }
    private var lookup = CatalogState.idle
    private var loading: Bool {
        if case .checking(let requested, _) = lookup { return requested == group }
        return false
    }
    private var failure=""
    private var claudeReady:Bool?
    private var clientLabel=""
    private var identifiers=[String]()
    private var effortValues=[String]()
    private var group:Provider{Provider.allCases[max(0,provider.indexOfSelectedItem)]}
    private var priorities:[String]{["balanced","speed","quality"]}
    private var billingValues:[String]{["auto","plan","api"]}
    private var picked:String{identifiers.indices.contains(model.indexOfSelectedItem) ? identifiers[model.indexOfSelectedItem]:""}
    private var pickedEffort:String{effortValues.indices.contains(effort.indexOfSelectedItem) ? effortValues[effort.indexOfSelectedItem]:""}
    private var pickedBilling:String{billingValues.indices.contains(billingMode.selectedSegment) ? billingValues[billingMode.selectedSegment]:"auto"}
    init(){
        super.init(contentRect:shell.bounds,styleMask:[.titled,.closable,.fullSizeContentView],backing:.buffered,defer:false)
        title="Pilot Settings"
        titleVisibility = .hidden
        titlebarAppearsTransparent=true
        isReleasedWhenClosed=false
        isMovableByWindowBackground=true
        hidesOnDeactivate=false
        appearance=NSAppearance(named:.darkAqua)
        backgroundColor = .pilotInk
        contentView=shell
        @discardableResult
        func caption(_ text:String,_ x:CGFloat,_ y:CGFloat,_ size:CGFloat=13,_ weight:NSFont.Weight = .medium,_ color:NSColor = .pilotText,_ width:CGFloat=120)->NSTextField{
            let v=NSTextField(labelWithString:text)
            v.textColor=color;v.font = .systemFont(ofSize:size,weight:weight)
            v.frame = .init(x:x,y:y,width:width,height:ceil(size*1.55))
            formView.addSubview(v)
            return v
        }
        func line(_ y:CGFloat){
            let rule=NSBox(frame:.init(x:27,y:y,width:484,height:1));rule.boxType = .separator;formView.addSubview(rule)
        }
        heading.frame = .init(x:27,y:39,width:350,height:36)
        heading.font = .systemFont(ofSize:23,weight:.semibold);heading.textColor = .pilotText
        formView.addSubview(heading)
        signed.frame = .init(x:27,y:72,width:440,height:20)
        signed.font = .systemFont(ofSize:12,weight:.semibold);signed.textColor = .pilotSky
        formView.addSubview(signed)
        reload.frame = .init(x:477,y:51,width:32,height:32)
        reload.fire={ [weak self] in
            self?.directory.refresh(force:true)
            self?.refreshReadiness()
            if self?.group == .local { self?.refreshLocalModels() } else { self?.refresh() }
        }
        formView.addSubview(reload)
        line(104)
        // Top quick provider selector: always enabled, zero grayed-out buttons.
        quickBar.frame = .init(x:27,y:114,width:484,height:30)
        quickBar.selectedSegment=0
        quickBar.target=self;quickBar.action = #selector(quickSelected(_:))
        quickBar.setAccessibilityLabel("Quick provider selector")
        formView.addSubview(quickBar)
        line(154)
        for (i,key) in ["Provider","Model","Reasoning","Automatic"].enumerated(){caption(key,27,166+CGFloat(i)*38)}
        for (i,field) in [provider,model,effort].enumerated(){
            field.frame = .init(x:157,y:162+CGFloat(i)*38,width:358,height:28)
            field.target=self;field.action = #selector(changed(_:))
            field.font = .systemFont(ofSize:13)
            field.setAccessibilityLabel(["Provider","Model","Reasoning effort"][i])
            formView.addSubview(field)
        }
        priority.selectedSegment=1
        priority.frame = .init(x:157,y:276,width:358,height:28)
        priority.target=self;priority.action = #selector(changed(_:))
        priority.setAccessibilityLabel("Automatic model preference")
        formView.addSubview(priority)
        provider.addItems(withTitles:Provider.allCases.map(\.rawValue))
        // Billing mode toggle (Auto / Plan / API Key) for ChatGPT & Claude.
        billingCaption.frame = .init(x:27,y:318,width:120,height:20)
        billingCaption.font = .systemFont(ofSize:13,weight:.medium);billingCaption.textColor = .pilotText
        formView.addSubview(billingCaption)
        billingMode.selectedSegment=0
        billingMode.frame = .init(x:157,y:314,width:358,height:28)
        billingMode.target=self;billingMode.action = #selector(changed(_:))
        billingMode.setAccessibilityLabel("Billing mode")
        formView.addSubview(billingMode)
        // Inline non-modal Keychain API key editor.
        apiKeyCaption.frame = .init(x:27,y:358,width:120,height:20)
        apiKeyCaption.font = .systemFont(ofSize:13,weight:.medium);apiKeyCaption.textColor = .pilotText
        formView.addSubview(apiKeyCaption)
        apiKeyField.frame = .init(x:157,y:354,width:196,height:26)
        apiKeyField.font = .systemFont(ofSize:12)
        apiKeyField.placeholderString="Paste API key..."
        apiKeyField.setAccessibilityLabel("API key")
        formView.addSubview(apiKeyField)
        apiKeySave.bezelStyle = .rounded;apiKeySave.bezelColor = .pilotSky
        apiKeySave.font = .systemFont(ofSize:12,weight:.semibold)
        apiKeySave.frame = .init(x:359,y:351,width:82,height:31)
        apiKeySave.target=self;apiKeySave.action = #selector(saveKeyClicked)
        formView.addSubview(apiKeySave)
        apiKeyRemove.bezelStyle = .rounded;apiKeyRemove.bezelColor = .pilotRose
        apiKeyRemove.font = .systemFont(ofSize:12,weight:.medium)
        apiKeyRemove.frame = .init(x:445,y:351,width:70,height:31)
        apiKeyRemove.target=self;apiKeyRemove.action = #selector(removeKeyClicked)
        formView.addSubview(apiKeyRemove)
        apiKeyNote.frame = .init(x:157,y:384,width:358,height:18)
        apiKeyNote.font = .systemFont(ofSize:11,weight:.medium);apiKeyNote.textColor = .pilotSecondary
        formView.addSubview(apiKeyNote)
        descriptionText.frame = .init(x:27,y:406,width:484,height:38)
        descriptionText.font = .systemFont(ofSize:12.5);descriptionText.textColor = .pilotSecondary
        formView.addSubview(descriptionText)
        line(448)
        caption("Performance",27,458,13,.semibold,.pilotSky,280)
        stats.isBordered=false;stats.target=self;stats.action = #selector(showStatistics)
        stats.frame = .init(x:387,y:453,width:124,height:24)
        stats.font = .systemFont(ofSize:12)
        stats.contentTintColor = .pilotText
        formView.addSubview(stats)
        summary.frame = .init(x:27,y:482,width:484,height:34);summary.font = .systemFont(ofSize:12.5);summary.textColor = .pilotText
        formView.addSubview(summary)
        live.frame = .init(x:27,y:520,width:400,height:20)
        live.font = .systemFont(ofSize:12,weight:.medium);live.textColor = .pilotSecondary
        formView.addSubview(live)
        for (i,b) in [good,bad].enumerated(){
            b.frame = .init(x:441+CGFloat(i)*37,y:513,width:30,height:30)
            b.fire={ [weak self] in self?.onFeedback?(i==0) }
            formView.addSubview(b)
        }
        line(548)
        other.target=self;other.action = #selector(setup)
        main.target=self;main.action = #selector(use)
        for b in [main,other]{b.bezelStyle = .rounded;b.controlSize = .large;formView.addSubview(b)}
        other.frame = .init(x:27,y:562,width:224,height:38)
        main.frame = .init(x:263,y:562,width:248,height:38)
        main.bezelColor = .pilotSky
        shell.mount(formView,book)
        shell.whenSelected={ [weak self] page in
            guard let self else{return}
            if page != .privacy{self.level = .normal}
            if page == .agents{
                self.book.note=nil;self.directory.refresh(force:true)
                self.book.apply(self.directory)
            }
            if page == .models{
                self.chooseProvider(self.requestedProvider ?? (self.connected ? .codex:.local))
                self.requestedProvider=nil
                self.refreshReadiness()
                self.loadIfNeeded()
            }
        }
        center()
        chooseProvider(.local)
    }
    @objc private func quickSelected(_ sender:NSSegmentedControl){
        apiKeyFeedback=""
        switch sender.selectedSegment {
        case 0:
            autoQuickSelected=true
            chooseProvider(.codex)
            model.selectItem(at:0)
            updateLevels("")
            if connected { applySelection() }
        case 1:
            autoQuickSelected=false
            chooseProvider(.codex)
            loadIfNeeded()
        case 2:
            autoQuickSelected=false
            chooseProvider(.claude)
            loadIfNeeded()
        case 3:
            autoQuickSelected=false
            chooseProvider(.gemini)
        case 4:
            autoQuickSelected=false
            chooseProvider(.local)
            loadIfNeeded()
        default:break
        }
    }
    @objc private func saveKeyClicked(){
        let key=apiKeyField.stringValue.trimmingCharacters(in:.whitespacesAndNewlines)
        let prov=group == .claude ? "claude":"openai"
        guard !key.isEmpty else{
            apiKeyFeedback="Paste your key first"
            apiKeyFeedbackError=true
            redraw()
            return
        }
        guard let handler=onSaveAPIKey else{
            apiKeyFeedback="Could not save key"
            apiKeyFeedbackError=true
            redraw()
            return
        }
        apiKeyFeedback="Saving..."
        apiKeyFeedbackError=false
        redraw()
        handler(prov,key){ [weak self] ok,msg in
            guard let self else{return}
            if ok { self.apiKeyField.stringValue="" }
            self.apiKeyFeedback=msg
            self.apiKeyFeedbackError = !ok
            self.redraw()
        }
    }
    @objc private func removeKeyClicked(){
        let prov=group == .claude ? "claude":"openai"
        guard let handler=onRemoveAPIKey else{
            apiKeyFeedback="Could not remove key"
            apiKeyFeedbackError=true
            redraw()
            return
        }
        apiKeyFeedback="Removing..."
        apiKeyFeedbackError=false
        redraw()
        handler(prov){ [weak self] ok,msg in
            guard let self else{return}
            if ok { self.apiKeyField.stringValue="" }
            self.apiKeyFeedback=msg
            self.apiKeyFeedbackError = !ok
            self.redraw()
        }
    }
    private func addModels(_ ids:[String],_ labels:[String],select:String){
        identifiers=ids
        model.removeAllItems();model.addItems(withTitles:labels)
        model.selectItem(at:ids.firstIndex(of:select) ?? 0)
        model.isEnabled=ids.count>1
    }
    private func redraw(){
        good.isHidden = !allowRating
        bad.isHidden = !allowRating
        // Primary action and controls are ALWAYS enabled: zero mysteriously grayed-out buttons.
        main.isEnabled=true;other.isHidden=false;other.isEnabled=true
        priority.isEnabled=true
        billingMode.isEnabled=true
        quickBar.isEnabled=true
        stats.isEnabled = !samples.isEmpty || !checked.isEmpty
        stats.title=samples.isEmpty ? "Benchmark":"View history"
        live.stringValue=clientLabel.isEmpty ? (connected ? plan+" connected":"Local controls active") : (running ? "Running   ":"Last run   ")+clientLabel
        let relevant=samples.filter{v in group != .codex || (picked.isEmpty || v["model"] as? String==picked) && (pickedEffort.isEmpty || v["effort"] as? String==pickedEffort)}
        let rated=relevant.reduce(0){$0+($1["positive"] as? Int ?? 0)+($1["negative"] as? Int ?? 0)}
        let count=relevant.reduce(0){$0+($1["total"] as? Int ?? 0)}
        let eligible=Dictionary(grouping:relevant.filter{$0["eligible"] as? Bool==true}){$0["class"] as? String ?? ""}.filter{$1.count>=2}.count
        let auto=group == .codex && picked.isEmpty
        signed.textColor = .pilotSecondary
        live.textColor = .pilotSecondary

        // Sync top quick-bar selection.
        switch group {
        case .codex: quickBar.selectedSegment = autoQuickSelected ? 0 : 1
        case .claude: quickBar.selectedSegment = 2
        case .gemini: quickBar.selectedSegment = 3
        case .local: quickBar.selectedSegment = 4
        case .other: break
        }

        // Show billing toggle + inline Keychain API key row for ChatGPT and Claude only.
        let showBilling = (group == .codex || group == .claude)
        billingCaption.isHidden = !showBilling
        billingMode.isHidden = !showBilling
        apiKeyCaption.isHidden = !showBilling
        apiKeyField.isHidden = !showBilling
        apiKeySave.isHidden = !showBilling
        apiKeyNote.isHidden = !showBilling
        let hasSavedKey = group == .claude ? readiness.claudeApiSaved : readiness.chatgptApiSaved
        apiKeyRemove.isHidden = !showBilling || !hasSavedKey
        apiKeyField.placeholderString = group == .claude ? "sk-ant-... (Keychain)" : "sk-... (Keychain)"
        if !apiKeyFeedback.isEmpty {
            apiKeyNote.stringValue = apiKeyFeedback
            apiKeyNote.textColor = apiKeyFeedbackError ? .pilotRose : .pilotSky
        } else if group == .claude {
            apiKeyNote.stringValue = readiness.claudeApiSaved ? "Claude API key saved in Keychain" : "Optional: paste a Claude API key (stays in Keychain)"
            apiKeyNote.textColor = readiness.claudeApiSaved ? .pilotSky : .pilotSecondary
        } else if group == .codex {
            if readiness.chatgptApiSaved && readiness.chatgptApiDry {
                apiKeyNote.stringValue = "API credit dry -> using ChatGPT Plan (paste a new key or pick Plan)"
                apiKeyNote.textColor = .pilotViolet
            } else if readiness.chatgptApiSaved {
                apiKeyNote.stringValue = "OpenAI API key saved in Keychain"
                apiKeyNote.textColor = .pilotSky
            } else {
                apiKeyNote.stringValue = "Optional: paste an OpenAI API key (stays in Keychain)"
                apiKeyNote.textColor = .pilotSecondary
            }
        }

        switch group{
        case .local:
            if localFellBackFromPin {
                signed.stringValue="Pinned local model blocked; using best verified model"
                signed.textColor = .pilotViolet
            } else if !localActiveKey.isEmpty {
                signed.stringValue="Verified local active: \(localActiveKey)"
                signed.textColor = .pilotSky
            } else if readiness.loaded && readiness.localReady {
                signed.stringValue=readiness.localStatus
                signed.textColor = .pilotSky
            } else {
                signed.stringValue=LocalWriter.available ? "Apple Intelligence available":"Local search and commands available"
                signed.textColor = .pilotSecondary
            }
            if !localSavingsPill.isEmpty {
                live.stringValue=localSavingsPill
                live.textColor = .pilotSky
            }
            descriptionText.stringValue="Search a folder, take notes, or run verified Holo-Pilot-4B locally on this Mac. Cloud models stay one click or voice command away."
            summary.stringValue=localCards.isEmpty
                ? "Verified local GGUF models with passing scorecards run free on this Mac."
                : "\(localCards.filter(\.selectable).count)/\(localCards.count) local models verified for this Mac."
            other.title="Choose work folder..."
            if hasVerifiedLocalModel {
                main.title = (connected && (plan == "Local" || plan == "This Mac" || plan.lowercased().contains("holo"))) ? "Done" : "Use Local Model"
            } else {
                main.title=connected ? "Switch to Local only":"Use local controls"
            }
        case .codex:
            if loading {
                signed.stringValue="Checking ChatGPT..."
                signed.textColor = .pilotViolet
            } else if !failure.isEmpty && !readiness.chatgptReady {
                signed.stringValue=failure
                signed.textColor = .pilotRose
            } else if readiness.loaded {
                signed.stringValue = connected && plan == "ChatGPT"
                    ? "ChatGPT connected - \(readiness.chatgptStatus)"
                    : readiness.chatgptStatus
                signed.textColor = readiness.chatgptReady ? (readiness.chatgptApiDry ? .pilotViolet : .pilotSky) : .pilotRose
            } else if connected {
                signed.stringValue="ChatGPT connected - Choices save automatically"
                signed.textColor = .pilotSky
            } else {
                signed.stringValue="Use ChatGPT plan or OpenAI API key"
                signed.textColor = .pilotSecondary
            }
            if connected && !loading && failure.isEmpty {
                switch selectionState {
                case .applying: signed.stringValue="Saving your choice..."; signed.textColor = .pilotViolet
                case .failed(let message): signed.stringValue=message; signed.textColor = .pilotRose
                case .settled: break
                }
            }
            descriptionText.stringValue=auto ? "Say \"Use ChatGPT\", \"Use ChatGPT plan\", or \"Use OpenAI API\" anytime. Changes apply immediately and wake Pilot off local.":"Say \"Use Astra on high\" or \"Set reasoning to low.\" Changes apply to the next task."
            summary.stringValue=count==0 ? "No measured results yet. Pilot keeps timings and ratings locally, never prompts or replies.":"\(count) runs     \(rated) ratings     \(eligible) task types with comparisons"
            if auto && count==0 && !measuredTables.isEmpty && priority.selectedSegment==1{
                summary.stringValue="Included benchmark - Five short table questions per model\n"+measuredTables
            }
            other.title="Add Pilot to Codex"
            main.title=(connected && plan == "ChatGPT") ? "Done":(autoQuickSelected ? "Use Auto":"Use ChatGPT")
            main.isEnabled=true
        case .claude:
            if readiness.loaded {
                signed.stringValue = connected && plan == "Claude"
                    ? "Claude connected - \(readiness.claudeStatus)"
                    : readiness.claudeStatus
                signed.textColor = readiness.claudeReady ? .pilotSky : .pilotRose
            } else {
                signed.stringValue=claudeReady==true ? "Claude ready":claudeReady==false ? "Needs Claude sign-in or API key":"Checking Claude..."
                signed.textColor=claudeReady==true ? .pilotSky:(claudeReady==false ? .pilotRose:.pilotViolet)
            }
            descriptionText.stringValue="Runs Claude directly inside Pilot using your Claude plan or Keychain API key. Say \"Use Claude\", \"Use Claude API\", or \"Use Claude plan\" anytime."
            summary.stringValue="Switch between Opus, Sonnet, and Haiku directly. Use Billing above to pick Auto, Plan, or API Key."
            other.title="Open in Terminal"
            main.title=(connected && plan == "Claude") ? "Done":"Use Claude"
            main.isEnabled=true
        case .gemini:
            if readiness.loaded {
                signed.stringValue=readiness.geminiStatus
                signed.textColor=readiness.geminiReady ? .pilotSky : .pilotViolet
            } else {
                signed.stringValue="Ready via Antigravity or MCP"
                signed.textColor = .pilotSky
            }
            descriptionText.stringValue="Runs Gemini directly inside Pilot via Antigravity, or exports MCP settings for Gemini clients. Say \"Use Gemini\" anytime."
            summary.stringValue="Choose Carbon, Hydrogen, or Neon below, or export MCP settings for external Gemini apps."
            other.title="Export MCP settings..."
            main.title=(connected && plan == "Gemini") ? "Done":"Use Gemini"
            main.isEnabled=true
        case .other:
            signed.stringValue="Use any compatible stdio MCP client"
            signed.textColor = .pilotSecondary
            descriptionText.stringValue="Import the settings in your agent. Choose the model and reasoning level there."
            summary.stringValue="Local mode connects to this Mac. Fleet mode also lists your connected peers."
            other.title="Export fleet settings..."
            main.title="Export MCP settings..."
            main.isEnabled=true
        }
        if group == .codex {
            let entry=directory.codex
            other.isEnabled=entry.canAdd
            other.toolTip=entry.details
            if !entry.canAdd{other.title=entry.addTitle}
        } else if group == .claude {
            other.isEnabled=true
            other.toolTip="Open interactive Claude Code in Terminal with Pilot attached"
        } else {
            other.toolTip=nil
        }
    }
    func setBook(_ show:Bool){shell.navigate(show ? .agents:.models)}
    func syncDirectory(){
        book.apply(directory)
        strip.apply(directory)
        let names=["ChatGPT","Claude Code","Gemini"]
        for (i,row) in [directory.codex,directory.claude,directory.gemini].enumerated(){
            let info=i==2 && row.live==0 && row.registration == .available ? "App installed":row.status
            provider.item(at:i+1)?.title=names[i]+"     "+info
        }
        provider.item(at:4)?.title=directory.other>0 ? "Another MCP agent     \(directory.other) connected":"Another MCP agent"
        redraw()
    }
    func chooseProvider(_ target:Provider){
        provider.selectItem(at:Provider.allCases.firstIndex(of:target) ?? 0)
        switch target{
        case .local:
            if localCards.isEmpty {
                addModels([""],[LocalWriter.available ? "On device":"Local commands"],select:"")
            } else {
                let ids=[""]+localCards.map(\.key)
                let labels=["Auto (best verified local)"]+localCards.map(\.badgeLine)
                let pin=localPinnedKey
                let validPin=localCards.contains(where:{$0.key==pin && $0.selectable}) ? pin:""
                addModels(ids,labels,select:validPin)
                model.autoenablesItems=false
                for (idx,card) in localCards.enumerated() {
                    model.item(at:idx+1)?.isEnabled=card.selectable
                    model.item(at:idx+1)?.toolTip=card.blockReason
                }
            }
        case .codex:
            let key=current["model"] as? String ?? ""
            let ids=choices.compactMap{$0["id"] as? String}
            let friendly=choices.map{($0["label"] as? String ?? "Model")+(($0["default"] as? Bool==true) ? "   ·   Default":"")}
            let selected=ids.contains(key) ? key:""
            addModels([""]+ids,["Automatic"]+friendly,select:selected)
            priority.selectedSegment=priorities.firstIndex(of:current["priority"] as? String ?? "speed") ?? 1
            billingMode.selectedSegment=billingValues.firstIndex(of:current["billing"] as? String ?? "auto") ?? 0
        case .claude:
            let rawModel=current["model"] as? String ?? ""
            let alias=rawModel.hasPrefix("claude-") ? String(rawModel.dropFirst(7)) : rawModel
            let valid=["","opus","fable","sonnet","haiku"].contains(alias) ? alias : ""
            addModels(["","opus","fable","sonnet","haiku"],["Claude default (Sonnet)","Opus","Fable","Sonnet","Haiku"],select:valid)
            billingMode.selectedSegment=billingValues.firstIndex(of:current["billing"] as? String ?? "auto") ?? 0
        case .gemini:
            let rawModel=current["model"] as? String ?? ""
            let valid=["","gemini-4-carbon","gemini-4-hydrogen","gemini-4-neon"].contains(rawModel) ? rawModel : ""
            addModels(["","gemini-4-carbon","gemini-4-hydrogen","gemini-4-neon"],["Gemini default (Carbon)","Gemini 4 Carbon","Gemini 4 Hydrogen","Gemini 4 Neon"],select:valid)
        default:addModels([""],["Choose in the agent"],select:"")
        }
        updateLevels(current["effort"] as? String ?? "")
    }
    private func updateLevels(_ pin:String){
        let possible:[String]
        switch group{
        case .codex:
            let selected=choices.first{row in picked.isEmpty ? row["default"] as? Bool==true : row["id"] as? String==picked}
            possible=selected?["efforts"] as? [String] ?? []
        case .claude:
            possible=picked=="opus" || picked=="fable" ? ["low","medium","high","xhigh","max"] : picked=="sonnet" || picked.isEmpty ? ["low","medium","high"]:[]
        case .gemini:
            possible=picked=="gemini-4-carbon" || picked.isEmpty ? ["low","medium","high"] : ["low","medium","high","xhigh"]
        default:possible=[]
        }
        effortValues=[""]+possible
        effort.removeAllItems()
        effort.addItems(withTitles:[group == .local ? "On device":"Automatic"]+possible.map{$0=="xhigh" ? "Extra high":$0.capitalized})
        effort.selectItem(at:effortValues.firstIndex(of:pin) ?? 0)
        effort.isEnabled = !possible.isEmpty
        redraw()
    }
    func stageClaude(model name:String,effort:String) {
        guard group == .claude,let index=identifiers.firstIndex(of:name) else{return}
        model.selectItem(at:index)
        updateLevels(effort)
    }
    @objc private func changed(_ sender:NSControl){
        if sender===provider{chooseProvider(group);loadIfNeeded();return}
        if group == .local && sender===model {
            localPinnedKey=picked
            refreshLocalModels()
            return
        }
        if sender===model{updateLevels("")}else{redraw()}
        applySelection()
    }
    @objc private func setup(){
        if group == .claude {
            openClient?(.claude, picked, pickedEffort)
            return
        }
        onSetup?(group)
    }
    @objc private func use(){
        if group == .codex && readiness.loaded && !readiness.chatgptReady {
            apiKeyFeedback="Sign in to Codex or paste your OpenAI API key above"
            apiKeyFeedbackError=true
            makeFirstResponder(apiKeyField)
            redraw()
            return
        }
        if group == .claude && readiness.loaded && !readiness.claudeReady {
            apiKeyFeedback="Sign in to Claude Code or paste your Claude API key above"
            apiKeyFeedbackError=true
            makeFirstResponder(apiKeyField)
            redraw()
            return
        }
        if group == .codex && connected && plan == "ChatGPT" {
            applySelection()
            orderOut(nil)
            return
        }
        if group == .claude && connected && plan == "Claude" {
            applySelection()
            orderOut(nil)
            return
        }
        if group == .gemini && connected && plan == "Gemini" {
            applySelection()
            orderOut(nil)
            return
        }
        onUse?(group,selection)
    }
    func show(_ type:Provider?=nil,focus:Bool=true,focusAPIKey:Bool=false){
        showSettings(.models,provider:type,focus:focus)
        if focusAPIKey {
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.makeFirstResponder(self.apiKeyField)
            }
        }
    }
    func showSettings(_ page:SettingsPage,provider:Provider?=nil,focus:Bool=true){
        directory.refresh()
        requestedProvider=page == .models ? provider:nil
        shell.navigate(page)
        shell.opened()
        if focus{bringForward()}else{orderFrontRegardless()}
    }
    override func orderOut(_ sender:Any?){
        level = .normal
        super.orderOut(sender)
    }
    private func loadIfNeeded(){
        if group == .local && !localLoaded { refreshLocalModels() }
        if (group == .codex && choices.isEmpty && !loading) || (group == .claude && claudeReady==nil){refresh()}
    }
    func refreshLocalModels(){
        guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{return}
        let pin=localPinnedKey
        Task{
            let data=await Task.detached(priority:.utility){()->Data? in
                let p=Process(),pipe=Pipe()
                p.executableURL=core
                p.arguments=pin.isEmpty ? ["--local-models"]:["--local-models",pin]
                p.standardOutput=pipe;p.standardError=FileHandle.nullDevice;p.standardInput=FileHandle.nullDevice
                do{try p.run()}catch{return nil}
                let out=pipe.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                return p.terminationStatus==0 ? out:nil
            }.value
            guard let data,let packet=try? JSONSerialization.jsonObject(with:data) as? Dict else{return}
            localLoaded=true
            localActiveKey=packet["active_key"] as? String ?? ""
            localFellBackFromPin=packet["fell_back_from_pin"] as? Bool ?? false
            localSavingsPill=String((packet["savings_pill"] as? String ?? "").prefix(68))
            let rawCards=packet["cards"] as? [Dict] ?? []
            localCards=rawCards.compactMap{item in
                guard let key=item["key"] as? String,!key.isEmpty,
                      let badge=item["badge_line"] as? String else{return nil}
                let prov=item["provenance_status"] as? String
                let verified=(item["integrity_verified"] as? Bool) ?? (prov=="verified_sha256")
                return LocalModelCardItem(
                    key:key,
                    badgeLine:String(badge.prefix(64)),
                    selectable:item["selectable"] as? Bool ?? false,
                    isActive:item["is_active"] as? Bool ?? false,
                    blockReason:item["block_reason"] as? String,
                    integrityVerified:verified,
                    provenanceStatus:prov
                )
            }
            if group == .local { chooseProvider(.local) } else { redraw() }
            onLocalModelsUpdated?()
        }
    }
    private func refresh(){
        let claude=group == .claude
        guard group == .codex || claude else{return}
        if group == .codex && connected && !choices.isEmpty,let requestCatalog{
            requestCatalog();return
        }
        let pending = CatalogState.checking(group, UUID())
        lookup=pending
        failure="";redraw()
        guard let core=Bundle.main.url(forAuxiliaryExecutable:"PilotCore")else{lookup = .idle;failure="Engine missing";redraw();return}
        Task{
            let res=await Task.detached(priority:.userInitiated){()->Data? in
                let p=Process(),pipe=Pipe();p.executableURL=core
                p.arguments=[claude ? "--check-claude":"--list-models"]
                p.standardOutput=pipe;p.standardError=FileHandle.nullDevice;p.standardInput=FileHandle.nullDevice
                do{try p.run()}catch{return nil}
                let data=pipe.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                return p.terminationStatus==0 ? data:nil
            }.value
            guard lookup==pending else{return}
            lookup = .idle
            if claude {claudeReady=res != nil;directory.signedIn("claude",res != nil);redraw();return}
            if let data=res,let packet=try? JSONSerialization.jsonObject(with:data) as? Dict{
                load(packet)
            }else{failure="Sign in to Codex or paste an OpenAI API key above";redraw()}
        }
    }
    func load(_ packet:Dict){
        if let n=packet["added"] as? Int,n>0{
            clientLabel=n==1 ? "One new model available":"\(n) new models available"
        }
        if let models=packet["models"] as? [Dict]{
            choices=models;refreshMobileModels();failure="";detected(true)
            if packet["phase"] as? String != "model_catalog" {
                onCatalog?(models)
            }
        }
        if let data=packet["stats"] as? [Dict]{samples=data}
        if let data=packet["checked"] as? [Dict]{checked=data}
        if let can=packet["rating"] as? Bool{allowRating=can}
        if let p=packet["preference"] as? Dict{
            if case .applying(let m,let e,let priority)=selectionState,
               (m != p["model"] as? String || e != p["effort"] as? String || priority != p["priority"] as? String),
               packet["phase"] as? String=="preference"{
                // A second change can be queued before the first receipt.
                // Keep the new controls stable while it is in flight.
                current=p
                return
            }
            current=p
            selectionState = .settled
        }
        if let name=packet["model"] as? String{
            let effort=packet["effort"] as? String ?? ""
            clientLabel=[name,effort,packet["source"] as? String ?? ""].filter{!$0.isEmpty}.joined(separator:"   ·   ")
        }
        if packet["phase"] as? String=="model_feedback"{allowRating=false}
        if packet["models"] != nil || packet["preference"] != nil{
            if group == .codex{chooseProvider(.codex)}else{redraw()}
        }else{redraw()}
    }
    func agent(_ state:AgentMode){
        connected=state.connected
        directory.plan(state)
        running=state.active
        if !connected{allowRating=false;clientLabel="";selectionState = .settled}
        if running{allowRating=false}
        redraw()
    }
    @objc func showStatistics(){
        shell.timing.initialResults(showRuns:!samples.isEmpty)
        shell.navigate(.timing)
    }
}
