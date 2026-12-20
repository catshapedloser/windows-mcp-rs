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
        case local="This Mac",codex="ChatGPT",claude="Claude Code",gemini="Gemini",other="Another MCP agent"
    }
    let shell=SettingsShell()
    private final class Controls:NSView{override var isFlipped:Bool{true}}
    private let formView=Controls(frame:.init(x:0,y:0,width:538,height:623))
    let directory=AgentDirectory()
    let book=ConnectionBook(frame:NSRect(x:0,y:105,width:538,height:518))
    private let heading=NSTextField(labelWithString:"Models")
    var bookButton:NSButton{shell.button(for:book.isHidden ? .agents:.models)}
    private let strip=AgentStrip(frame:NSRect(x:27,y:118,width:484,height:40))
    let provider=NSPopUpButton(),model=NSPopUpButton(),effort=NSPopUpButton()
    let priority=NSSegmentedControl(labels:["Balanced","Faster","Quality"],trackingMode:.selectOne,target:nil,action:nil)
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
        ["model":picked,"effort":pickedEffort,"priority":priorities[max(0,priority.selectedSegment)]]
    }
    func selectionFailed(_ message:String){
        selectionState = .failed(message)
        if group == .codex{chooseProvider(.codex)}
    }
    private func applySelection(){
        guard group == .codex,connected,!choices.isEmpty,!loading else{return}
        let values=selection
        selectionState = .applying(model:picked,effort:pickedEffort,priority:priorities[max(0,priority.selectedSegment)])
        if onSelection?(values) != true {
            selectionFailed("Couldn’t change models. Check the connection.")
        }else{redraw()}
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
    private var plan:String{(current["model"] as? String)?.hasPrefix("claude-")==true ? "Claude":"ChatGPT"}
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
    private var picked:String{identifiers.indices.contains(model.indexOfSelectedItem) ? identifiers[model.indexOfSelectedItem]:""}
    private var pickedEffort:String{effortValues.indices.contains(effort.indexOfSelectedItem) ? effortValues[effort.indexOfSelectedItem]:""}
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
        func caption(_ text:String,_ x:CGFloat,_ y:CGFloat,_ size:CGFloat=13,_ weight:NSFont.Weight = .medium,_ color:NSColor = .pilotText,_ width:CGFloat=140){
            let v=NSTextField(labelWithString:text)
            v.textColor=color;v.font = .systemFont(ofSize:size,weight:weight)
            v.frame = .init(x:x,y:y,width:width,height:ceil(size*1.55))
            formView.addSubview(v)
        }
        func line(_ y:CGFloat){
            let rule=NSBox(frame:.init(x:27,y:y,width:484,height:1));rule.boxType = .separator;formView.addSubview(rule)
        }
        heading.frame = .init(x:27,y:39,width:350,height:36)
        heading.font = .systemFont(ofSize:23,weight:.semibold);heading.textColor = .pilotText
        formView.addSubview(heading)
        signed.frame = .init(x:27,y:70,width:440,height:20)
        signed.font = .systemFont(ofSize:12,weight:.medium);signed.textColor = .pilotSecondary
        formView.addSubview(signed)
        reload.frame = .init(x:477,y:51,width:32,height:32)
        reload.fire={ [weak self] in
            self?.directory.refresh(force:true)
            if self?.group == .local { self?.refreshLocalModels() } else { self?.refresh() }
        }
        formView.addSubview(reload)
        line(104)
        for (i,key) in ["Provider","Model","Reasoning","Automatic"].enumerated(){caption(key,27,132+CGFloat(i)*44)}
        for (i,field) in [provider,model,effort].enumerated(){
            field.frame = .init(x:157,y:125+CGFloat(i)*44,width:358,height:31)
            field.target=self;field.action = #selector(changed(_:))
            field.font = .systemFont(ofSize:13)
            field.setAccessibilityLabel(["Provider","Model","Reasoning effort"][i])
            formView.addSubview(field)
        }
        priority.selectedSegment=1
        priority.frame = .init(x:157,y:258,width:358,height:30)
        priority.target=self;priority.action = #selector(changed(_:))
        priority.setAccessibilityLabel("Automatic model preference")
        formView.addSubview(priority)
        provider.addItems(withTitles:Provider.allCases.map(\.rawValue))
        descriptionText.frame = .init(x:27,y:304,width:484,height:51)
        descriptionText.font = .systemFont(ofSize:13);descriptionText.textColor = .pilotSecondary
        formView.addSubview(descriptionText)
        line(368)
        caption("Performance",27,388,13,.semibold,.pilotSky,280)
        stats.isBordered=false;stats.target=self;stats.action = #selector(showStatistics)
        stats.frame = .init(x:387,y:382,width:124,height:26)
        stats.font = .systemFont(ofSize:12)
        stats.contentTintColor = .pilotText
        formView.addSubview(stats)
        summary.frame = .init(x:27,y:412,width:476,height:42);summary.font = .systemFont(ofSize:13);summary.textColor = .pilotText
        formView.addSubview(summary)
        live.frame = .init(x:27,y:458,width:400,height:21)
        live.font = .systemFont(ofSize:12,weight:.medium);live.textColor = .pilotSecondary
        formView.addSubview(live)
        for (i,b) in [good,bad].enumerated(){
            b.frame = .init(x:441+CGFloat(i)*37,y:449,width:30,height:30)
            b.fire={ [weak self] in self?.onFeedback?(i==0) }
            formView.addSubview(b)
        }
        line(489)
        other.target=self;other.action = #selector(setup)
        main.target=self;main.action = #selector(use)
        for b in [main,other]{b.bezelStyle = .rounded;b.controlSize = .large;formView.addSubview(b)}
        other.frame = .init(x:20,y:502,width:211,height:40)
        main.frame = .init(x:261,y:502,width:256,height:40)
        main.bezelColor = .pilotSky
        for item in formView.subviews where item.frame.minY>104{
            item.setFrameOrigin(.init(x:item.frame.minX,y:item.frame.minY+63))
        }
        formView.addSubview(strip);line(167)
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
                self.loadIfNeeded()
            }
        }
        center()
        chooseProvider(.local)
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
        main.isEnabled=true;other.isHidden=false;other.isEnabled=true
        stats.isEnabled = !samples.isEmpty || !checked.isEmpty
        stats.title=samples.isEmpty ? "Benchmark":"View history"
        live.stringValue=clientLabel.isEmpty ? (connected ? plan+" connected":"Local controls active") : (running ? "Running   ":"Last run   ")+clientLabel
        let relevant=samples.filter{v in group != .codex || (picked.isEmpty || v["model"] as? String==picked) && (pickedEffort.isEmpty || v["effort"] as? String==pickedEffort)}
        let rated=relevant.reduce(0){$0+($1["positive"] as? Int ?? 0)+($1["negative"] as? Int ?? 0)}
        let count=relevant.reduce(0){$0+($1["total"] as? Int ?? 0)}
        let eligible=Dictionary(grouping:relevant.filter{$0["eligible"] as? Bool==true}){$0["class"] as? String ?? ""}.filter{$1.count>=2}.count
        let auto=group == .codex && picked.isEmpty
        priority.isEnabled=auto
        signed.textColor = .pilotSecondary
        live.textColor = .pilotSecondary
        switch group{
        case .local:
            if localFellBackFromPin {
                signed.stringValue="Pinned local model blocked; using best verified model"
                signed.textColor = .pilotViolet
            } else if !localActiveKey.isEmpty {
                signed.stringValue="Verified local model active: \(localActiveKey)"
                signed.textColor = .pilotSky
            } else {
                signed.stringValue=LocalWriter.available ? "Apple Intelligence available":"Local search and commands available"
            }
            if !localSavingsPill.isEmpty {
                live.stringValue=localSavingsPill
                live.textColor = .pilotSky
            }
            descriptionText.stringValue="Search a folder, take notes or total requests. Verified local GGUF models with passing scorecards run free on this Mac."
            summary.stringValue=localCards.isEmpty
                ? "Click the orb to talk, or drop a verified Holo-Pilot-4B GGUF + scorecard.json into Models for free local runs."
                : "\(localCards.filter(\.selectable).count)/\(localCards.count) local models verified for this Mac. Blocked models show their exact gate reason."
            other.title="Choose work folder..."
            main.title=connected ? "Disconnect ChatGPT":"Use local controls"
        case .codex:
            signed.stringValue=loading ? "Checking your account…":(!failure.isEmpty ? failure:(connected ? "Connected through "+(plan=="Claude" ? "Claude Code":"Codex"):"Use your ChatGPT sign in through Codex"))
            descriptionText.stringValue=auto ? "Faster starts at the lowest effort. Once two choices have reliable results for similar tasks, Auto can use verified times. Your ratings guide quality.":"Say “Use Astra on high” or “Set reasoning to low.” The next task uses your choice. Work in progress keeps its model."
            summary.stringValue=count==0 ? "No measured results yet. Pilot keeps timings and your ratings locally, without saving prompts or replies here.":"\(count) runs     \(rated) ratings     \(eligible) task types with comparisons"
            if auto && count==0 && !measuredTables.isEmpty && priority.selectedSegment==1{
                summary.stringValue="Included benchmark   ·   Five short table questions per model\n"+measuredTables
            }
            other.title="Add Pilot to Codex"
            main.title=connected ? "Done":"Use ChatGPT"
            if connected && !loading && failure.isEmpty{
                switch selectionState{
                case .settled:
                    signed.stringValue=running ? "Changes apply to the next task":plan+" connected · Choices save automatically"
                case .applying:
                    signed.stringValue="Saving your choice…"
                case .failed(let message):
                    signed.stringValue=message
                }
            }
            if !connected && !loading && !choices.isEmpty && failure.isEmpty{
                signed.stringValue = planReady==false ? "Refresh to check your sign in":"Signed in    ·    "+selectedName
                descriptionText.stringValue="Use your ChatGPT plan for requests Pilot can’t handle here. Pilot will reconnect next time. Audio stays on this Mac."
            }
            main.isEnabled = connected || (!choices.isEmpty && !loading && failure.isEmpty && planReady != false)
        case .claude:
            signed.stringValue=claudeReady==true ? "Signed in with a Claude account":claudeReady==false ? "Sign in to Claude Code first":"Checking Claude Code…"
            descriptionText.stringValue="Claude Code owns its session and plan. Start it with Pilot attached, then ask it to listen for directions. The CLI checks model availability."
            summary.stringValue="Model names are Claude Code aliases. Effort choices depend on the model. Pilot does not read your Claude history."
            other.title="Add to Claude Code"
            main.title="Open Claude Code"
            main.isEnabled=claudeReady==true
        case .gemini:
            signed.stringValue="Gemini chooses its own plan and models"
            descriptionText.stringValue="Export Pilot settings for a Gemini client with MCP support. The Gemini Mac app and Gemini CLI have different capabilities."
            summary.stringValue="Select the model in Gemini. Pilot can verify local actions but cannot change the plan or inspect account usage."
            other.title="Open Gemini"
            main.title="Export MCP settings…"
        case .other:
            signed.stringValue="Use any compatible stdio MCP client"
            descriptionText.stringValue="Import the settings in your agent. Choose the model and reasoning level there. Ask the agent to read the Pilot guide for live steering."
            summary.stringValue="Local mode connects to this Mac. Fleet mode also lists the peers you choose to connect."
            other.title="Export fleet settings…"
            main.title="Export MCP settings…"
        }
        if group == .codex || group == .claude {
            let entry=group == .codex ? directory.codex:directory.claude
            other.isEnabled=entry.canAdd
            other.toolTip=entry.details
            if !entry.canAdd{other.title=entry.addTitle}
        }else{other.toolTip=nil}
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
        case .claude:addModels(["","opus","fable","sonnet","haiku"],["Claude Code default","Opus","Fable","Sonnet","Haiku"],select:"")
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
            possible=picked=="opus" || picked=="fable" ? ["low","medium","high","xhigh","max"] : picked=="sonnet" ? ["low","medium","high"]:[]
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
    @objc private func setup(){onSetup?(group)}
    @objc private func use(){
        if group == .claude{openClient?(group,picked,pickedEffort);return}
        if group == .codex && connected {orderOut(nil);return}
        onUse?(group,selection)
    }
    func show(_ type:Provider?=nil,focus:Bool=true){
        showSettings(.models,provider:type,focus:focus)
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
            if claude {claudeReady=res != nil;directory.signedIn("claude",res != nil);return}
            if let data=res,let packet=try? JSONSerialization.jsonObject(with:data) as? Dict{
                load(packet)
            }else{failure="Sign in to Codex with ChatGPT, then refresh";redraw()}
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
