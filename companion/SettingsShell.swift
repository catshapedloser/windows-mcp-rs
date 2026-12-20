import AppKit

/// All configuration pages share a single panel and one navigation state.
enum SettingsPage:String,CaseIterable{
    case general="General",models="Models",agents="Agents",privacy="Privacy",devices="Devices",timing="Performance"
    var symbol:String{
        switch self{
        case .general:return "switch.2"
        case .timing:return "chart.bar.xaxis"
        case .models:return "dial.low"
        case .agents:return "point.3.connected.trianglepath.dotted"
        case .privacy:return "hand.raised"
        case .devices:return "laptopcomputer.and.iphone"
        }
    }
    var expression:Expression{
        switch self{
        case .models:return .thinking
        case .agents:return .listening
        case .privacy:return .reading
        case .devices:return .following
        case .general:return .ready
        case .timing:return .pouncing
        }
    }
}
@MainActor class SettingsPageView:NSView{
    override var isFlipped:Bool{true}
    weak var owner:Controller?
    init(){super.init(frame:.init(x:0,y:105,width:538,height:518))}
    required init?(coder:NSCoder){fatalError()}
    @discardableResult func label(_ value:String,_ x:CGFloat,_ y:CGFloat,_ width:CGFloat,_ height:CGFloat=21,_ size:CGFloat=13,_ weight:NSFont.Weight = .regular,_ color:NSColor = .pilotSecondary)->NSTextField{
        let v=NSTextField(wrappingLabelWithString:value)
        v.frame=NSRect(x:x,y:y,width:width,height:height)
        v.font = .systemFont(ofSize:size,weight:weight);v.textColor=color
        addSubview(v)
        return v
    }
    @discardableResult func button(_ title:String,_ x:CGFloat,_ y:CGFloat,_ width:CGFloat,_ action:Selector)->NSButton{
        let b=NSButton(title:title,target:self,action:action)
        b.frame=NSRect(x:x,y:y,width:width,height:35);b.bezelStyle = .rounded
        addSubview(b)
        return b
    }
    func rule(_ y:CGFloat){
        let rule=NSBox(frame:.init(x:27,y:y,width:484,height:1));rule.boxType = .separator;addSubview(rule)
    }
    func update(){}
}

@MainActor private final class SettingsPortrait:NSView{
    override var isFlipped:Bool{true}
    private var pip=Pip(),animation:Timer?
    func react(_ state:Expression){
        animation?.invalidate()
        pip.mode=state;pip.motion = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        pip.began=CACurrentMediaTime();pip.gaze=CGPoint(x:0.8,y:0.2)
        needsDisplay=true
        if pip.motion{
            let timer=Timer(timeInterval:1.0/36,repeats:true){ [weak self] timer in
                MainActor.assumeIsolated{
                    guard let self,self.window?.isVisible==true else{timer.invalidate();return}
                    let age=CACurrentMediaTime()-self.pip.began
                    self.pip.gaze.x=0.72*cos(age*4.1)*exp(-age*1.6)
                    if age>1.5{self.pip.mode = .ready;timer.invalidate()}
                    self.needsDisplay=true
                }
            }
            RunLoop.main.add(timer,forMode:.common);animation=timer
        }
    }
    override func draw(_ dirtyRect:NSRect){pip.draw(in:bounds,time:CACurrentMediaTime())}
}

@MainActor private final class NavItem:NSButton{
    let page:SettingsPage
    var selected=false{didSet{needsDisplay=true}}
    init(_ page:SettingsPage,_ y:CGFloat){
        self.page=page
        super.init(frame:.init(x:11,y:y,width:154,height:36))
        title=page.rawValue
        setAccessibilityLabel(title);isBordered=false;setButtonType(.momentaryChange)
        image=NSImage(systemSymbolName:page.symbol,accessibilityDescription:nil)
    }
    required init?(coder:NSCoder){fatalError()}
    override func draw(_ rect:NSRect){
        if selected || isHighlighted{
            NSColor.pilotViolet.withAlphaComponent(isHighlighted ? 0.29:0.16).setFill()
            NSBezierPath(roundedRect:bounds,xRadius:9,yRadius:9).fill()
        }
        let c:NSColor=selected ? .pilotText:.pilotSecondary
        let tint:NSColor=selected ? .pilotSky:.pilotSecondary
        if let icon=image?.copy() as? NSImage{
            let frame=NSRect(x:12,y:9,width:18,height:18)
            let s=min(frame.width/icon.size.width,frame.height/icon.size.height)
            let box=NSRect(x:frame.midX-icon.size.width*s/2,y:frame.midY-icon.size.height*s/2,width:icon.size.width*s,height:icon.size.height*s)
            let ctx=NSGraphicsContext.current?.cgContext
            ctx?.beginTransparencyLayer(auxiliaryInfo:nil)
            icon.draw(in:box,from:.zero,operation:.sourceOver,fraction:1,respectFlipped:true,hints:nil)
            tint.setFill();bounds.fill(using:.sourceIn)
            ctx?.endTransparencyLayer()
        }
        (title as NSString).draw(at:NSPoint(x:41,y:9),withAttributes:[.font:NSFont.systemFont(ofSize:14,weight:selected ? .semibold:.medium),.foregroundColor:c])
    }
}

@MainActor final class SettingsShell:NSView{
    override var isFlipped:Bool{true}
    private let face=SettingsPortrait(frame:.init(x:14,y:41,width:47,height:47))
    private var buttons=[SettingsPage:NavItem]()
    let content=SettingsPageView(),general=GeneralPage(),privacy=PrivacyPage(),devices=DevicesPage(),timing=TimingPage()
    private let version=NSTextField(labelWithString:"")
    private let readyBadge=NSTextField(labelWithString:"Ready Check")
    private let readyAction=NSButton(title:"Check",target:nil,action:nil)
    private var watch:Timer?
    private(set) var page:SettingsPage = .models
    private weak var book:ConnectionBook?
    private weak var modelForm:NSView?
    weak var owner:Controller?
    var whenSelected:((SettingsPage)->Void)?
    init(){
        super.init(frame:.init(x:0,y:0,width:714,height:623))
        addSubview(face)
        let title=NSTextField(labelWithString:"Pilot")
        title.font = .systemFont(ofSize:19,weight:.bold);title.textColor = .pilotText
        title.frame=NSRect(x:69,y:43,width:101,height:26);addSubview(title)
        let build=Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String ?? ""
        version.stringValue="Build "+build;version.font = .monospacedDigitSystemFont(ofSize:11,weight:.medium)
        version.textColor = .pilotSecondary;version.frame=NSRect(x:70,y:68,width:97,height:18);addSubview(version)
        for (i,p) in SettingsPage.allCases.enumerated(){
            let button=NavItem(p,CGFloat(i*40+115));button.action = #selector(pick(_:));button.target=self
            addSubview(button);buttons[p]=button
        }
        content.frame=NSRect(x:176,y:0,width:538,height:623);addSubview(content)
        _=content.label("",26,39,280,36,23,.semibold,.pilotText)
        readyBadge.frame=NSRect(x:310,y:47,width:116,height:18)
        readyBadge.font = .systemFont(ofSize:11.5,weight:.semibold)
        readyBadge.alignment = .right
        readyBadge.textColor = .pilotViolet
        readyBadge.lineBreakMode = .byTruncatingTail
        content.addSubview(readyBadge)
        readyAction.frame=NSRect(x:432,y:41,width:84,height:28)
        readyAction.bezelStyle = .rounded
        readyAction.font = .systemFont(ofSize:11,weight:.semibold)
        readyAction.contentTintColor = .pilotSky
        readyAction.target=self
        readyAction.action = #selector(runReadyCheck)
        content.addSubview(readyAction)
        content.rule(104)
        for view in [general,devices,privacy,timing]{content.addSubview(view)}
        let guide=NSTextField(wrappingLabelWithString:"Say \u{201C}Pilot stop\u{201D}\nor press Double Esc\nto stop Pilot")
        guide.frame=NSRect(x:23,y:544,width:139,height:63)
        guide.textColor = .pilotSecondary;guide.font = .systemFont(ofSize:12,weight:.medium)
        addSubview(guide)
    }
    required init?(coder:NSCoder){fatalError()}
    override func draw(_ dirtyRect:NSRect){
        NSColor.pilotInk.setFill();bounds.fill()
        NSColor.pilotBase.setFill();NSRect(x:0,y:0,width:176,height:bounds.height).fill()
    }
    func mount(_ models:NSView,_ book:ConnectionBook){
        self.book=book;content.addSubview(book)
        modelForm=models;models.frame.origin=CGPoint(x:176,y:0);addSubview(models)
        navigate(.models)
    }
    func bind(_ app:Controller){
        owner=app
        for view in [general,privacy,devices,timing]{view.owner=app}
    }
    func button(for page:SettingsPage)->NSButton{buttons[page]!}
    @objc private func pick(_ sender:NavItem){navigate(sender.page)}
    @objc private func runReadyCheck(){
        guard let app=owner else{return}
        app.access.check()
        app.access.checkExcel()
        if app.access.missing != nil {
            navigate(.privacy)
        } else {
            updateReadyHeader()
        }
    }
    private func updateReadyHeader(){
        guard let app=owner else{return}
        let ax=app.access.states[.control] ?? .checking
        let scr=app.access.states[.vision] ?? .checking
        if ax == .ready && scr == .ready {
            readyBadge.stringValue="Ready: GO"
            readyBadge.textColor = .pilotSky
            readyAction.title="Re-check"
            readyAction.contentTintColor = .pilotSky
        } else if ax == .off || scr == .off {
            readyBadge.stringValue="Setup needed"
            readyBadge.textColor = .pilotRose
            readyAction.title="Fix Now"
            readyAction.contentTintColor = .pilotRose
        } else {
            readyBadge.stringValue="Checking..."
            readyBadge.textColor = .pilotViolet
            readyAction.title="Check"
            readyAction.contentTintColor = .pilotViolet
        }
    }
    func navigate(_ target:SettingsPage){
        page=target
        for (item,button) in buttons{
            button.selected=item==target
            button.setAccessibilitySelected(button.selected)
        }
        modelForm?.isHidden=target != .models
        content.isHidden=target == .models
        book?.isHidden=target != .agents
        timing.isHidden=target != .timing
        general.isHidden=target != .general;devices.isHidden=target != .devices;privacy.isHidden=target != .privacy
        (content.subviews.first as? NSTextField)?.stringValue=target.rawValue
        face.react(target.expression)
        whenSelected?(target)
        if target == .privacy {owner?.access.checkExcel()}
        refresh()
    }
    func refresh(){
        updateReadyHeader()
        switch page{
        case .privacy:owner?.access.check();privacy.update()
        case .agents:owner?.models.directory.refresh()
        case .devices:devices.update()
        case .general:general.update()
        case .timing:timing.update()
        case .models:break
        }
    }
    func opened(){
        watch?.invalidate()
        let timer=Timer(timeInterval:1.0,repeats:true){[weak self] timer in
            MainActor.assumeIsolated{
                guard let self,self.window?.isVisible==true else{timer.invalidate();return}
                self.refresh()
            }
        }
        RunLoop.main.add(timer,forMode:.common);watch=timer
    }
}
