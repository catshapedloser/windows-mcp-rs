import AppKit

@MainActor final class PrivacyPage:SettingsPageView{
    let badge=AppBadge(frame:.init(x:27,y:352,width:305,height:76))
    private var rows=[PrivacyMenu.Service:(NSTextField,NSButton)]()
    private var descriptionText:NSTextField!
    private var heading:NSTextField!,footnote:NSTextField!
    private var switcher:NSButton!
    private var excelText:NSTextField!
    private var excelButton:NSButton!
    private var excelHint:NSTextField!
    private var speech:VoiceSetup.Readiness?
    private var assessment:Task<Void,Never>?
    override func viewDidMoveToWindow(){
        super.viewDidMoveToWindow()
        assessment?.cancel()
        guard window != nil else{return}
        assessment=Task{[weak self] in
            let value=await VoiceSetup.readiness()
            guard !Task.isCancelled else{return}
            self?.speech=value; self?.update()
        }
    }
    private var focused:PrivacyMenu.Service?
    private var wasReady=false
    override init(){
        super.init()
        let labels=["Accessibility","Screen recording","Microphone"]
        for (i,service) in PrivacyMenu.Service.allCases.enumerated(){
            let y=CGFloat(i*66+8)
            label(labels[i],27,y,295,21,15,.semibold,.pilotText)
            let state=label("Checking",220,y+1,135,20,12,.medium,.pilotSecondary)
            label(service.hint,27,y+22,315,35,12)
            let button=button("Open Settings",348,y+9,168,#selector(open(_:)))
            button.tag=i
            button.setAccessibilityLabel("Open "+labels[i])
            rows[service]=(state,button)
            rule(y+61)
        }
        label("Live Excel edits",27,207,190,21,15,.semibold,.pilotText)
        excelText=label("",220,208,132,20,12,.medium,.pilotSecondary)
        excelHint=label("",27,229,315,33,12)
        excelButton=button("Check Excel",348,215,168,#selector(excelAction))
        rule(266)
        heading=label("Drag Pilot into System Settings",27,275,462,22,15,.semibold,.pilotText)
        descriptionText=label("",27,299,480,50)
        badge.setAccessibilityElement(true);badge.setAccessibilityLabel("Drag "+badge.name)
        badge.callback={ [weak self] in self?.owner?.access.check() }
        addSubview(badge)
        button("Reveal in Finder",343,352,173,#selector(reveal))
        switcher=button("Use PilotCore",343,391,173,#selector(swap))
        footnote=label("",27,443,483,59,12)
    }
    required init?(coder:NSCoder){fatalError()}
    func select(_ service:PrivacyMenu.Service?){
        owner?.access.checkExcel()
        focused=service;wasReady=false
        badge.helper=service.map{owner?.access.needsHelper($0)==true} ?? false
        switcher.title=badge.helper ? "Use app":"Use PilotCore"
        update()
    }
    @objc private func excelAction(){owner?.access.allowSheetEditing()}
    @objc private func swap(){
        badge.helper.toggle();switcher.title=badge.helper ? "Use app":"Use PilotCore";update()
    }
    @objc private func reveal(){NSWorkspace.shared.activateFileViewerSelecting([badge.payload])}
    @objc private func open(_ b:NSButton){
        let service=PrivacyMenu.Service.allCases[b.tag]
        select(service)
        if service != .microphone{window?.orderOut(nil)}
        owner?.access.request(service)
    }
    override func update(){
        guard let app=owner else{return}
        for (s,(text,button)) in rows{
            let state=app.access.states[s] ?? .checking
            text.stringValue=state == .off ? "Off":state.rawValue
            text.textColor=state == .ready ? .pilotSky:state == .off ? .pilotRose:.pilotSecondary
            button.title=state == .optional ? "Allow microphone":state == .ready ? "View in Settings":state == .locked ? "Managed":"Set up"
            button.setAccessibilityLabel(button.title+" · "+s.label)
            button.isEnabled=state != .locked && state != .checking
        }
        let extra:(String,String,String)
        switch app.access.excel{
        case .checking:extra=("Checking","Open Excel workbooks as Pilot fills them.","Check again")
        case .missing:extra=("No Excel","Pilot can still make an editable workbook.","Check again")
        case .ready:extra=("Ready","Watch cells change while Pilot draws.","Check again")
        case .needsConsent:extra=("Optional","Allow Pilot to format new workbooks in Excel.","Allow live edits")
        case .asleep:extra=("Excel closed","Open Excel to check access for live edits.","Open and check")
        case .restricted:extra=("Off","Turn on Excel under Pilot in Automation.","Open Automation")
        case .other(let code):extra=("Unavailable","Excel didn’t confirm access (\(code)).","Check again")
        }
        excelText.stringValue=extra.0
        excelText.textColor=app.access.excel == .ready ? .pilotSky:.pilotSecondary
        excelHint.stringValue=extra.1
        excelButton.title=extra.2
        excelButton.setAccessibilityLabel(extra.2+" · Live Excel edits")
        let ready=focused.map{app.access.states[$0] == .ready} ?? false
        if ready && !wasReady && focused != nil {window?.level = .normal}
        wasReady=ready
        if let next=app.access.missing{
            heading.stringValue=next == .vision ? "Set up Screen Recording":"Set up Accessibility"
            descriptionText.stringValue="Choose Set up. If "+badge.name+" is already listed, turn it on. Otherwise, drag it into the list or use the plus button."
        }else if app.access.states[.control] == .ready && app.access.states[.vision] == .ready{
            heading.stringValue="Window controls are ready"
            descriptionText.stringValue="Pilot can see windows, click and type. To set up access again, drag the app below into the list in System Settings."
        }else{
            heading.stringValue="Checking this Mac"
            descriptionText.stringValue="Pilot checks the app and its helper separately."
        }
        if badge.helper{
            footnote.stringValue="Use PilotCore only when macOS lists the helper separately. If its switch is already on, finish your task before reopening Pilot."
        }else if focused == .microphone || app.access.missing == nil{
            if app.access.states[.microphone] == .locked{
                footnote.stringValue="Microphone access is managed on this Mac. You can still type or speak on your phone."
            }else{
                switch speech{
                case .unavailable:footnote.stringValue="English speech is unavailable on this Mac. You can still type or use voice on your iPhone."
                case .download:footnote.stringValue="The first time you speak, Pilot will download English speech for this Mac."
                case .ready:footnote.stringValue=app.access.states[.microphone] == .ready ? "English speech is ready. Tap the microphone on Pip to listen.":"English speech is installed. Allow the microphone above to speak on this Mac, or use your iPhone."
                case nil:footnote.stringValue="Voice on iPhone works independently of this Mac’s microphone."
                }
            }
        }else{footnote.stringValue="Keep this app in place after setup. Pilot checks access as you go."}
    }
}
