import AppKit

/// Signing in, adding an MCP entry and opening a live connection are
/// independent actions. One directory drives both the menu and the picker.
@MainActor final class AgentDirectory {
    enum Registration:String{
        case checking,available,registered,alias,otherCopy,disabled,conflict,missing,unknown,updating
        var label:String{
            switch self{
            case .checking:return "Checking"
            case .available:return "Available"
            case .registered:return "Added"
            case .alias:return "Added under alias"
            case .otherCopy:return "Other copy added"
            case .disabled:return "Disabled"
            case .conflict:return "Name in use"
            case .missing:return "Not found"
            case .unknown:return "Check settings"
            case .updating:return "Updating"
            }
        }
    }
    struct Entry {
        var registration:Registration = .checking
        var live=0
        var account:Bool?
        var plan=AgentMode.local
        var connected:Bool{live>0 || (plan.connected && plan != .connecting)}
        var canRegister:Bool{registration == .available && live==0}
        var canAdd:Bool{canRegister && plan == .local}
        var canRemove:Bool{registration == .registered}
        var addTitle:String{
            if connected{return "Connected"}
            if plan == .connecting{return "Connecting"}
            return registration.label
        }
        var status:String{
            if live>0{return live==1 ? "MCP connected":"\(live) MCP sessions"}
            if plan == .connecting{return "Connecting"}
            if plan.connected{return plan.active ? "Working":"Connected"}
            if [.alias,.otherCopy,.registered,.disabled,.conflict,.updating,.missing].contains(registration){return registration.label}
            if let account{return account ? "Signed in":"Check sign in"}
            return registration.label
        }
        var details:String{
            var items=[String]()
            if account==true{items.append("Signed in")}
            if plan.connected {items.append(plan == .connecting ? "Connecting":"Plan connected")}
            if live>0 {items.append("\(live) open MCP "+(live==1 ? "session":"sessions"))}
            items.append("MCP · "+registration.label)
            return items.joined(separator:"\n")
        }
    }
    static let names=[("codex","Codex"),("claude","Claude Code"),("desktop","Claude Desktop"),("antigravity","Antigravity"),("lmstudio","LM Studio"),("gemini","Gemini CLI"),("cursor","Cursor"),("copilot","VS Code and Copilot"),("devin","Devin (Windsurf)")]
    static func label(_ name:String)->String{names.first{$0.0 == name}?.1 ?? "Agent"}
    enum Operation:Equatable {case idle,one(String),all,testing}
    private(set) var operation:Operation = .idle
    var busy:Bool{operation != .idle}
    var candidates:[String]{Self.names.map{$0.0}.filter{entry($0).canRegister}}
    var liveCount:Int{Self.names.reduce(other){$0+entry($1.0).live}}
    private var extra=[String:Entry]()
    private(set) var codex=Entry()
    private(set) var claude=Entry()
    private(set) var gemini=Entry()
    private(set) var other=0
    var changed:(()->Void)?
    private var latest=UUID()
    private var last:TimeInterval=0
    private var applications=[NSObjectProtocol]()
    func observeApplications(){
        guard applications.isEmpty else{return}
        let nc=NSWorkspace.shared.notificationCenter
        for note in [NSWorkspace.didLaunchApplicationNotification,NSWorkspace.didTerminateApplicationNotification,NSWorkspace.didWakeNotification]{
            applications.append(nc.addObserver(forName:note,object:nil,queue:.main){[weak self] info in
                if let name=(info.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication)?.localizedName?.lowercased(),
                   !["claude","gemini","antigravity","codex","chatgpt","lm studio","terminal","cursor","code","devin","windsurf"].contains(where:{name.contains($0)}){return}
                Task { @MainActor [weak self] in
                    self?.refresh(force:true)
                    try? await Task.sleep(for:.seconds(2))
                    self?.refresh(force:true)
                }
            })
        }
    }
    func endObserving(){
        applications.forEach{NSWorkspace.shared.notificationCenter.removeObserver($0)}
        applications.removeAll()
    }
    func plan(_ value:AgentMode){
        codex.plan=value;changed?()
    }
    func signedIn(_ name:String,_ ok:Bool){
        if name=="codex"{codex.account=ok}
        if name=="claude"{claude.account=ok}
        changed?()
    }
    func sessions(_ values:[String:Any]){
        codex.live=values["codex"] as? Int ?? 0
        claude.live=values["claude"] as? Int ?? 0
        gemini.live=values["gemini"] as? Int ?? 0
        for (name,_) in Self.names where name != "claude" && name != "codex" {
            extra[name,default:Entry()].live=values[name] as? Int ?? 0
        }
        other=values["other"] as? Int ?? 0
        changed?()
    }
    func entry(_ name:String)->Entry{name=="codex" ? codex:name=="claude" ? claude:(extra[name] ?? Entry())}
    private func set(_ name:String,_ state:Registration){
        switch name{
        case "codex":codex.registration=state
        case "claude":claude.registration=state
        default:extra[name,default:Entry()].registration=state
        }
    }
    func startTest()->Bool{
        guard !busy,Self.names.contains(where:{entry($0.0).canRemove}) else{return false}
        operation = .testing;latest=UUID();changed?()
        return true
    }
    func startAll()->[String]{
        let names=candidates
        guard !busy,!names.isEmpty else{return []}
        operation = .all;latest=UUID()
        for name in names{set(name,.updating)}
        changed?()
        return names
    }
    func start(_ name:String,remove:Bool)->Bool{
        let row=entry(name)
        guard !busy,remove ? row.canRemove:row.canRegister else{return false}
        operation = .one(name);latest=UUID()
        set(name,.updating)
        changed?()
        return true
    }
    func finished(_ completed:(()->Void)?=nil){
        operation = .idle
        changed?()
        refresh(force:true,completed:completed)
    }
    func refresh(force:Bool=false,completed:(()->Void)?=nil){
        guard !busy,force || last==0 || CACurrentMediaTime()-last>3,
              let exe=Bundle.main.url(forAuxiliaryExecutable:"PilotCore") else{return}
        last=CACurrentMediaTime()
        let tag=UUID();latest=tag
        Task {
            let values=await Task.detached(priority:.utility){()->[String:String] in
                let p=Process(),output=Pipe()
                p.executableURL=exe;p.arguments=["--client-status"];p.standardOutput=output
                p.standardInput=FileHandle.nullDevice;p.standardError=FileHandle.nullDevice
                do{
                    try p.run()
                    let data=output.fileHandleForReading.readDataToEndOfFile()
                    p.waitUntilExit()
                    guard p.terminationStatus==0,data.count<1024 else{return [:]}
                    return try JSONDecoder().decode([String:String].self,from:data)
                }catch{return [:]}
            }.value
            guard tag==latest else{return}
            for (name,_) in Self.names{set(name,Registration(rawValue:values[name] ?? "") ?? .unknown)}
            gemini.registration=NSWorkspace.shared.urlForApplication(withBundleIdentifier:"com.google.GeminiMacOS") != nil ? .available:.missing
            changed?()
            completed?()
        }
    }
}

@MainActor final class AgentStrip:NSView{
    private var headers=[NSTextField]()
    private var statuses=[NSTextField]()
    override var isFlipped:Bool{true}
    override init(frame:NSRect){
        super.init(frame:frame)
        for (i,name) in ["ChatGPT","Claude Code","Gemini"].enumerated(){
            let x=CGFloat(i)*166
            let label=NSTextField(labelWithString:name)
            label.frame=NSRect(x:x,y:0,width:155,height:18)
            label.font = .systemFont(ofSize:12,weight:.semibold)
            label.textColor = .pilotText
            let detail=NSTextField(labelWithString:"Checking")
            detail.frame=NSRect(x:x,y:19,width:155,height:18)
            detail.font = .systemFont(ofSize:12)
            detail.textColor = .pilotSecondary
            addSubview(label);addSubview(detail)
            headers.append(label);statuses.append(detail)
        }
    }
    required init?(coder:NSCoder){fatalError()}
    func apply(_ data:AgentDirectory){
        for (i,entry) in [data.codex,data.claude,data.gemini].enumerated(){
            let status=i==2 && entry.live==0 && entry.registration == .available ? "App installed":entry.status
            statuses[i].stringValue=status
            statuses[i].textColor=entry.connected ? .pilotSky:.pilotSecondary
            statuses[i].toolTip=entry.details;headers[i].toolTip=entry.details
            statuses[i].setAccessibilityLabel(headers[i].stringValue+" "+status)
        }
    }
}
