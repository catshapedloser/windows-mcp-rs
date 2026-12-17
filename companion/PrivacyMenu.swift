import AppKit
import AVFoundation

/// Checks the process performing each operation. Only the user opens a
/// settings pane or starts an OS permission request.
@MainActor final class PrivacyMenu:NSObject,NSMenuDelegate {
    enum ExcelAccess:Equatable{
        case checking,missing,asleep,needsConsent,ready,restricted,other(Int)
        init(_ value:Int){
            switch value{
            case 0:self = .ready
            case -1:self = .missing
            case -600:self = .asleep
            case -1743:self = .restricted
            case -1744:self = .needsConsent
            default:self = .other(value)
            }
        }
    }
    private(set) var excel:ExcelAccess = .checking
    func checkExcel(request:Bool=false){
        guard let app,app.connected else{return}
        app.wire.send(["kind":"excel_access","ask":request])
    }
    func allowSheetEditing(){
        switch excel{
        case .asleep:
            guard let location=NSWorkspace.shared.urlForApplication(withBundleIdentifier:"com.microsoft.Excel") else{checkExcel();return}
            let config=NSWorkspace.OpenConfiguration()
            config.activates=false;config.addsToRecentItems=false;config.promptsUserIfNeeded=false
            NSWorkspace.shared.openApplication(at:location,configuration:config){[weak self] running,error in
                let ok=running?.bundleIdentifier=="com.microsoft.Excel" && error==nil
                Task{@MainActor in self?.checkExcel(request:ok)}
            }
        case .restricted:
            if let link=URL(string:"x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"){
                NSWorkspace.shared.open(link)
            }
        case .needsConsent:checkExcel(request:true)
        default:checkExcel()
        }
    }
    enum Service:String,CaseIterable {
        case control="Accessibility",vision="ScreenCapture",microphone="Microphone"
        var label:String{switch self{
        case .control:return "Click and type"
        case .vision:return "See windows"
        case .microphone:return "Voice input"
        }}
        var hint:String{switch self{
        case .control:return "Accessibility lets Pilot work with controls in other apps."
        case .vision:return "Screen recording lets Pilot check pixels inside a chosen window."
        case .microphone:return "Voice is transcribed on this Mac. You can always type instead."
        }}
        var location:URL?{URL(string:"x-apple.systempreferences:com.apple.preference.security?Privacy_"+rawValue)}
    }
    enum State:String{case checking="Checking",ready="Ready",locked="Managed",off="Open settings",optional="Optional"}
    // Only show an app as ready when the caller that actually needs the
    // permission has it. The phone stream runs in the app, AX in PilotCore.
    struct Access:Equatable{
        var app:Bool
        var core:Bool
        var ready:Bool{app && core}
        var needsHelper:Bool{app && !core}
    }
    enum Guide:Equatable{
        case opening,beside,confirmed,closed
        mutating func observe(ready:Bool,settings:Bool){
            guard self != .closed else{return}
            if ready{self = .confirmed}
            else if settings{self = .beside}
            else if self == .beside{self = .closed}
            else{self = .opening}
        }
    }
    private var permissions=[Service:Access]()
    private(set) var guide=Guide.closed
    var missing:Service?{[Service.control,.vision].first{states[$0] == .off}}
    func needsHelper(_ kind:Service)->Bool{permissions[kind]?.needsHelper == true}
    func appReady(_ kind:Service)->Bool{permissions[kind]?.app == true}
    weak var app:Controller?
    let root=NSMenuItem(title:"Privacy and access",action:nil,keyEquivalent:"")
    let menu=NSMenu()
    private(set) var options=[Service:NSMenuItem]()
    private(set) var states=[Service:State]()
    private let shortcut=NSMenuItem(title:"Set up Screen Recording…",action:#selector(screenShortcut),keyEquivalent:"")
    private var bootGuide=CommandLine.arguments.contains("--show-screen-card")
    private let local=NSMenuItem(title:"",action:nil,keyEquivalent:"")
    private lazy var card=AccessCard()
    private var current:Service?
    private var polling:Task<Void,Never>?
    func dismiss(){
        polling?.cancel();polling=nil
        if current != nil{card.orderOut(nil)}
        current=nil;guide = .closed
    }
    func showCard(_ kind:Service){
        guard kind != .microphone,let app,app.workSession.phase.available,!app.diagnostics.enabled else{return}
        dismiss()
        current=kind;guide = .opening
        card.configure(Bundle.main.bundleURL,heading:kind == .control ? "Accessibility":"Screen Recording")
        card.badge.helper=needsHelper(kind)
        card.onDismiss={ [weak self] in self?.dismiss() }
        card.badge.callback={ [weak self] in self?.card.result(ready:false);self?.check() }
        card.present()
        check()
        polling=Task{[weak self] in
            while !Task.isCancelled{
                try? await Task.sleep(for:.milliseconds(400))
                guard !Task.isCancelled,let self,self.current==kind,self.card.isVisible else{return}
                guard self.app?.workSession.phase.available==true else{self.dismiss();return}
                let settings=NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.systempreferences").contains{!$0.isTerminated && !$0.isHidden}
                self.guide.observe(ready:self.states[kind] == .ready,settings:settings)
                switch self.guide{
                case .opening:continue // A cold System Settings launch can take several seconds.
                case .closed:self.dismiss();return
                case .confirmed:
                    self.card.result(ready:true)
                    try? await Task.sleep(for:.milliseconds(1400))
                    if !Task.isCancelled{self.dismiss()}
                    return
                case .beside:
                    self.card.followSettings()
                    if self.needsHelper(kind),!self.card.badge.helper,NSEvent.pressedMouseButtons==0{
                        self.card.badge.helper=true
                        self.card.explainHelper()
                    }
                    self.check()
                }
            }
        }
    }
    func install(_ owner:Controller,on parent:NSMenu){
        app=owner
        shortcut.target=self
        shortcut.isHidden=true
        parent.addItem(shortcut)
        parent.addItem(root);root.submenu=menu
        let setup=NSMenuItem(title:"Set up access…",action:#selector(openGuide),keyEquivalent:"")
        setup.target=self;menu.addItem(setup);menu.addItem(.separator())
        menu.autoenablesItems=false;menu.delegate=self
        for s in Service.allCases{
            let row=NSMenuItem(title:s.label,action:#selector(open(_:)),keyEquivalent:"")
            row.target=self;row.toolTip=s.hint
            row.representedObject=s.rawValue
            menu.addItem(row);options[s]=row
        }
        menu.addItem(.separator());local.isEnabled=false;menu.addItem(local)
        let refresh=NSMenuItem(title:"Check again",action:#selector(check),keyEquivalent:"")
        refresh.target=self;menu.addItem(refresh)
        render()
    }
    @objc private func screenShortcut(){if let missing{request(missing)}}
    @objc private func openGuide(){app?.settings(.privacy)}
    func menuNeedsUpdate(_ menu:NSMenu){check()}
    @objc func check(){
        render()
        guard app?.connected==true else{return}
        app?.wire.send(["kind":"access_status"])
    }
    func apply(_ packet:[String:Any]){
        if let code=packet["excel"] as? Int {excel = .init(code)}
        if let value=packet["accessibility"] as? Bool {permissions[.control]=Access(app:AXIsProcessTrusted(),core:value)}
        if let value=packet["screen"] as? Bool {permissions[.vision]=Access(app:CGPreflightScreenCaptureAccess(),core:value)}
        let old=states
        for (key,status) in permissions{states[key]=status.ready ? .ready:.off}
        if old != states {app?.phone.permissionsChanged()}
        render()
    }
    func render(){
        switch AVCaptureDevice.authorizationStatus(for:.audio){
        case .authorized:states[.microphone] = .ready
        case .notDetermined:states[.microphone] = .optional
        case .restricted:states[.microphone] = .locked
        default:states[.microphone] = .off
        }
        for s in Service.allCases{
            let status=states[s] ?? .checking
            options[s]?.title=s.label+"     "+status.rawValue
            options[s]?.state=status == .ready ? .on:.off
            options[s]?.isEnabled=status != .checking && status != .locked
        }
        shortcut.isHidden=missing == nil
        shortcut.title=missing == .control ? "Set up Accessibility…":"Set up Screen Recording…"
        if bootGuide,let app,app.workSession.phase.available,states[.vision] != nil,
           NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.systempreferences").contains(where:{$0.isActive}){
            bootGuide=false
            if states[.vision] == .off {showCard(.vision)}
        }
        let count=states.values.filter{$0 == .off}.count
        root.title=count==0 ? "Privacy and access":"Privacy and access    "+String(count)+" off"
        local.title=app?.isListening==true ? "Microphone on this Mac":app?.mic == .standby ? "Microphone waiting for Hey Pilot":"Microphone off"
        if let app,app.models.shell.page == .privacy{app.models.shell.privacy.update()}
    }
    @objc private func open(_ sender:NSMenuItem){
        guard let raw=sender.representedObject as? String,let service=Service(rawValue:raw) else{return}
        if service == .microphone {app?.settings(.privacy);app?.models.shell.privacy.select(service)}
        else{request(service)}
    }
    func request(_ service:Service){
        if service == .microphone && states[.microphone] == .optional{
            // Opening the mic is an explicit choice. The OS owns its dialog.
            Task {
                let _=await AVCaptureDevice.requestAccess(for:.audio)
                check()
            }
        }else if let url=service.location {
            guard NSWorkspace.shared.open(url) else{
                app?.settings(.privacy);app?.models.shell.privacy.select(service);return
            }
            if states[service] != .ready{showCard(service)}
        }
    }
}
