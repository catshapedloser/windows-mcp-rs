import AppKit

@MainActor final class GeneralPage:SettingsPageView{
    private let startup=NSSegmentedControl(labels:["Automatic","Ask first","Local only"],trackingMode:.selectOne,target:nil,action:nil)
    private var switches=[NSSwitch]()
    private var release:NSButton!,folderText:NSTextField!
    override init(){
        super.init()
        label("When Pilot starts",27,18,350,23,15,.semibold,.pilotText)
        startup.frame=NSRect(x:24,y:49,width:490,height:32)
        startup.target=self;startup.action = #selector(mode)
        startup.setAccessibilityLabel("Agent at startup")
        addSubview(startup)
        label("Automatic uses your Codex sign in when available. Familiar tasks run on this Mac first.",27,90,478,41)
        rule(143)
        for (i,d) in [
            ("Show the floating controls","Drag the orb or the line to move them."),
            ("Keep awake for 90 minutes","Work can continue at lock. Closing the lid may sleep this Mac."),
            ("Watch the screen between tasks","Off by default. Requires screen recording access."),
            ("Show Pilot in screen recordings","Include the pill, replies and marks for 15 minutes. Lock to end."),
            ("Start by saying “Hey Pilot”","Or “OK Pilot”. Keeps the mic open. Nothing is sent until you say it.")
        ].enumerated(){
            let y=CGFloat(i*48+146)
            label(d.0,27,y,400,20,14,.medium,.pilotText)
            label(d.1,27,y+19,436,18,12)
            let s=NSSwitch(frame:.init(x:470,y:y+4,width:44,height:25))
            s.tag=i;s.target=self;s.action = #selector(toggle(_:));s.setAccessibilityLabel(d.0)
            addSubview(s);switches.append(s)
        }
        rule(389)
        label("Work folder",27,398,430,22,15,.semibold,.pilotText)
        folderText=label("Drop a folder on Pip or choose one here.",27,424,470,34)
        button("Choose folder…",20,464,168,#selector(folder))
        release=button("Release",191,464,119,#selector(releaseScope))
        button("View saved files",315,464,202,#selector(saved))
    }
    required init?(coder:NSCoder){fatalError()}
    override func update(){
        guard let app=owner else{return}
        switch app.providers.choice.startup{
        case .automatic:startup.selectedSegment=0
        case .ask:startup.selectedSegment=1
        case .local:startup.selectedSegment=2
        }
        startup.isEnabled = !app.agent.active && !app.presence.held
        for (i,value) in [app.visible,app.workSession.hasLease,app.feed,app.showsOverlayInRecordings,app.handsFree].enumerated(){
            switches[i].state=value ? .on:.off
            switches[i].isEnabled=i==0 || app.workSession.phase.available
        }
        release.isEnabled=app.releaseItem?.isEnabled==true
        folderText.stringValue=app.documentTask.folder?.lastPathComponent ?? "Drop a folder on Pip or choose one here."
    }
    @objc private func mode(){
        guard let app=owner,!app.agent.active,!app.presence.held else{return}
        let mode:[Providers.Startup]=[.automatic,.ask,.local]
        guard mode.indices.contains(startup.selectedSegment) else{return}
        let choice=mode[startup.selectedSegment]
        if app.providers.save(choice){
            if choice == .local{app.localOnly()}
            if choice == .automatic && !app.agent.connected{app.enableChat()}
            if choice == .ask && app.agent.connected{
                app.wire.send(["kind":"codex","on":false])
                app.agentMode(.local)
            }
        }else{app.update("Couldn’t save","Check folder access")}
        update()
    }
    @objc private func toggle(_ s:NSSwitch){
        switch s.tag{
        case 0:owner?.toggle()
        case 1:owner?.toggleAwake()
        case 2:owner?.observe()
        case 3:owner?.toggleOverlaySharing()
        case 4:owner?.toggleHandsFree()
        default:break
        }
        update()
    }
    @objc private func folder(){owner?.pickFolder()}
    @objc private func saved(){owner?.folder()}
    @objc private func releaseScope(){owner?.releaseFolder();update()}
}

@MainActor final class DevicesPage:SettingsPageView{
    let pairing=PhoneSetup()
    private let table=NSScrollView(frame:NSRect(x:18,y:249,width:503,height:133))
    private let lines=SettingsPageView()
    private var here:NSTextField!
    private let control=NSSegmentedControl(labels:["My Mac","My iPhone"],trackingMode:.selectOne,target:nil,action:nil)
    private var controlLine:NSTextField!
    private var snapshot=""
    override init(){
        super.init()
        label("This Mac",27,20,300,25,16,.semibold,.pilotText)
        here=label("Checking…",27,49,205,37)
        label("Ask",250,20,50,25,16,.semibold,.pilotText)
        controlLine=label("Off",250,47,262,36,12)
        control.frame=NSRect(x:302,y:18,width:210,height:26)
        control.setAccessibilityLabel("Where asks go")
        control.target=self;control.action=#selector(phoneControl)
        addSubview(control)
        rule(86)
        pairing.frame=CGRect(x:0,y:90,width:538,height:296)
        addSubview(pairing)
        table.hasVerticalScroller=true;table.drawsBackground=false;table.documentView=lines
        addSubview(table)
        rule(389)
        label("Saved iPhones can reconnect for tasks while Pilot is open. Screen sharing ends when you quit or lock this Mac.",27,407,470,44)
        button("Save fleet settings…",20,456,214,#selector(export))
    }
    required init?(coder:NSCoder){fatalError()}
    override func update(){
        guard let app=owner else{return}
        pairing.owner=app;pairing.render()
        control.selectedSegment=app.phoneControl.chosen ? 1:0
        controlLine.stringValue=app.phoneControl.state.line
        table.isHidden=app.phone.host.phase == .offering
        here.stringValue=app.connected ? (app.workSession.phase.available ? "Ready for apps and background work":"Background work only"):"Pilot is offline"
        let next="local"+app.peers.map{$0.peer.id+String(describing:$0.state)}.joined()
        guard next != snapshot else{return}
        snapshot=next
        lines.subviews.forEach{$0.removeFromSuperview()}
        lines.frame=NSRect(x:0,y:0,width:492,height:max(134,CGFloat(app.peers.count)*69))
        if app.peers.isEmpty{
            lines.label("No other Mac is linked here.",9,23,435,23,14,.semibold,.pilotText)
            lines.label("This Mac can still run tasks sent through a connected Pilot hub.",9,54,450,42)
        }
        for (i,peer) in app.peers.enumerated(){
            let y=CGFloat(i*69+12)
            lines.label(peer.peer.name,9,y,298,24,15,.semibold,.pilotText)
            let status:String,button:String
            switch peer.state{
            case .offline:(status,button)=("Not connected","Connect")
            case .connecting:(status,button)=("Connecting…","Cancel")
            case .online:(status,button)=("Connected","Disconnect")
            case .failed:(status,button)=("Check the link","Try again")
            case .closing:(status,button)=("Disconnecting…","Wait")
            }
            lines.label(status,9,y+26,318,21,13,.regular,peer.state == .online ? .pilotSky:.pilotSecondary)
            let action=lines.button(button,347,y+2,139,#selector(PeerLink.toggle))
            action.target=peer;action.isEnabled=peer.state != .closing
        }
    }
    @objc private func export(){owner?.exportFleet()}
    @objc private func phoneControl(){owner?.phoneControl.choose(control.selectedSegment == 1);update()}
}
