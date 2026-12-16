import AppKit

/// No listening socket or OS capture before the user presses Pair.
@MainActor final class PhoneSetup:SettingsPageView,NSMenuDelegate{
    private let remember=NSButton(checkboxWithTitle:"Remember this iPhone for tasks",target:nil,action:nil)
    private var forget:NSButton!,applyView:NSButton!,stopView:NSButton!,chooseWindow:NSButton!
    private var loadedGrant=false
    private var pair:NSButton!,hint:NSTextField!,heading:NSTextField!
    private let access=NSPopUpButton(),target=NSPopUpButton(),quality=NSPopUpButton()
    private var invitation=[NSView]()
    private var code=NSImageView()
    private var copyLink:NSButton!,number:NSTextField!,numberHint:NSTextField!
    private var lastCode=""
    private var divider:NSBox!
    private var labels=[NSTextField]()
    private var hasDefaults=false
    private var choices=[RemoteScreen.display(CGMainDisplayID())]
    private enum ViewEdit {case editing,saved,missing}
    private var viewEdit=ViewEdit.editing
    override init(){
        super.init()
        heading=label("iPhone",27,4,295,25,16,.semibold,.pilotText)
        hint=label("",27,32,475,24)
        pair=button("Pair iPhone",360,-1,155,#selector(toggle))
        access.addItems(withTitles:["Pilot tasks","Watch only","View and control"])
        access.target=self;access.action=#selector(mode)
        target.addItem(withTitle:"Main display")
        target.menu?.delegate=self
        target.target=self;target.action=#selector(mode)
        quality.target=self;quality.action=#selector(mode)
        quality.addItems(withTitles:PictureDetail.allCases.map(\.name))
        for (v,text,x,w) in [(access,"Access",19.0,158.0),(target,"Share",177.0,202.0),(quality,"Video",379.0,136.0)]{
            v.setAccessibilityLabel(text)
            labels.append(label(text,x+7,59,w-12,18,12,.medium))
            v.frame=CGRect(x:x,y:80,width:w,height:35)
            addSubview(v)
        }
        remember.frame=CGRect(x:27,y:115,width:310,height:26)
        remember.state = .on
        remember.toolTip="Save a private task link on both devices. Choose screen access once it’s paired."
        addSubview(remember)
        forget=button("Forget iPhone",355,111,160,#selector(removePhone))
        applyView=button("Save access",27,111,157,#selector(setView))
        stopView=button("End view",188,111,155,#selector(endView))
        chooseWindow=button("Pick window…",188,111,155,#selector(pickWindow))
        chooseWindow.toolTip="Choose a single window with macOS for this iPhone to watch. Other windows stay private."
        chooseWindow.isHidden=true
        applyView.isHidden=true;stopView.isHidden=true
        divider=NSBox(frame:NSRect(x:27,y:151,width:484,height:1));divider.boxType = .separator
        addSubview(divider)
        code.frame=CGRect(x:27,y:65,width:220,height:220)
        code.imageScaling = .scaleProportionallyUpOrDown
        code.setAccessibilityLabel("Private pairing code")
        addSubview(code)
        copyLink=button("Copy private link",263,188,215,#selector(copyInvitation))
        invitation=[code,copyLink,
            label("Open Pilot Remote",268,76,243,27,16,.semibold,.pilotText),
            label("Scan this square or paste the private link under Enter device code.",268,110,236,74),
            label("Keep the link private.",268,232,230,38)]
        number=label("",28,92,468,68,44,.bold,.pilotSky)
        number.font = .monospacedDigitSystemFont(ofSize:44,weight:.bold)
        numberHint=label("This number selects your Mac. Only an iPhone with its private invitation can connect.",29,174,422,78,15)
        number.isHidden=true;numberHint.isHidden=true
        for v in invitation{v.isHidden=true}
    }
    required init?(coder:NSCoder){fatalError()}
    @objc private func copyInvitation(){
        guard let host=owner?.phone.host,host.pairing == .scan,host.phase == .offering,let invite=host.offer else{return}
        let clipboard=NSPasteboard.general
        clipboard.clearContents()
        if clipboard.setString(invite.encoded,forType:.string){
            copyLink.title="Link copied"
        }
    }
    private var watch:Bool{access.indexOfSelectedItem>0}
    @objc private func mode(){
        viewEdit=watch && selected==nil ? .missing:.editing
        render()
    }
    func render(){
        guard let app=owner else{return}
        let link=app.phone.host
        if !hasDefaults && !link.open{
            hasDefaults=true
            access.selectItem(at:0)
        }
        let offering=link.phase == .offering
        let saved=app.phone.pairing.saved
        pair.title=link.open ? (offering ? "Cancel":link.pairing == .saved ? "Pause link":"End link"):(saved ? "Resume link":"Pair iPhone")
        let paired=saved && link.pairing == .saved && link.open
        if !paired{loadedGrant=false;viewEdit = .editing}
        if paired && !loadedGrant {
            let (allowed,video)=app.phone.chosenView
            access.selectItem(at:allowed.input ? 2:allowed.target != nil ? 1:0)
            quality.selectItem(at:video.rawValue)
            loadedGrant=true
        }
        if viewEdit == .saved && watch && app.phone.chosenView.0.target != selected{viewEdit = .editing}
        applyView.title=viewEdit == .saved ? "Access saved":"Save access"
        let picked=app.phone.usingPickedWindow
        let selecting=app.phone.choosingWindow
        applyView.isHidden = !paired || picked || selecting
        applyView.isEnabled=paired && app.workSession.phase.available && !app.presence.held && viewEdit != .saved && (!watch || selected != nil)
        stopView.isHidden = !paired || (app.phone.access.target == nil && !picked)
        stopView.title=picked ? "End sharing":"End view"
        chooseWindow.isHidden = !paired || !link.linked || watch || picked || app.phone.chosenView.0.target != nil || app.phone.access != .tasks
        chooseWindow.isEnabled = !selecting && app.workSession.phase.available && !app.presence.held
        remember.isHidden=offering || watch || saved
        remember.state=saved ? .on:remember.state
        remember.isEnabled = !saved && !link.open
        forget.isHidden=offering || !saved
        forget.isEnabled = !link.open || link.pairing == .saved
        pair.isEnabled=link.open || (app.connected && app.workSession.phase.available && !app.presence.held)
        heading.stringValue=offering ? "Pair iPhone":"iPhone"
        hint.stringValue=app.phone.banner
        if paired && app.phone.access == .tasks{
            let granted=app.phone.chosenView.0
            if granted.target != nil{
                let use=granted.input ? "view and control":"view"
                hint.stringValue="Your iPhone can "+use+" this Mac during tasks when it’s unlocked."
            }else{hint.stringValue="Tasks only. Allow a view below to watch from your phone."}
        }
        if selecting{hint.stringValue="Choose one window in the macOS sharing picker."}
        else if picked{hint.stringValue=app.phone.access == .tasks ? "Your next phone task can show this window.":"Sharing one window. Your other windows stay private."}
        else if let hold=app.phone.viewHold{hint.stringValue=hold.instruction}
        else if watch && viewEdit == .missing{hint.stringValue="That window closed. Choose another window to share."}
        hint.textColor=link.linked ? .pilotSky:.pilotSecondary
        for v in [target,access,quality]{v.isHidden=offering || picked;v.isEnabled = !selecting && (!link.open || paired) && (v === access || watch)}
        for v in labels{v.isHidden=offering || picked}
        divider.isHidden=offering
        let staged=offering && link.pairing == .pairedPhone
        for v in invitation{v.isHidden = !offering || staged}
        number.isHidden = !staged;numberHint.isHidden = !staged
        number.stringValue=staged ? link.offer?.displayNumber ?? "":""
        if let item=link.offer,offering,!staged{
            if item.id != lastCode,let pixels=PhoneBridge.code(item){
                copyLink.title="Copy private link"
                lastCode=item.id
                code.image=NSImage(cgImage:pixels,size:NSSize(width:pixels.width,height:pixels.height))
            }
        }else{
            code.image=nil;lastCode=""
        }
    }
    func menuNeedsUpdate(_ menu:NSMenu){
        guard menu===target.menu,let list=CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]] else{return}
        let old=selected
        menu.removeAllItems();choices=[]
        func option(_ title:String,_ value:RemoteScreen){
            let item=NSMenuItem(title:title,action:nil,keyEquivalent:"")
            item.isEnabled=true;menu.addItem(item);choices.append(value)
        }
        option("Main display",.display(CGMainDisplayID()))
        for screen in NSScreen.screens{
            if let n=screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber,n.uint32Value != CGMainDisplayID(){
                option(screen.localizedName,.display(n.uint32Value))
            }
        }
        for w in list.prefix(300) {
            guard w[kCGWindowLayer as String] as? Int==0,let pid=w[kCGWindowOwnerPID as String] as? Int32,pid != getpid(),
                  let id=w[kCGWindowNumber as String] as? UInt32,
                  let name=w[kCGWindowOwnerName as String] as? String,name != "Window Server",
                  let dict=w[kCGWindowBounds as String] as? NSDictionary,let rect=CGRect(dictionaryRepresentation:dict),
                  rect.width>=120,rect.height>=80 else{continue}
            let title=String((w[kCGWindowName as String] as? String ?? "").prefix(43))
            option(title.isEmpty ? name:name+" · "+title,.window(id,pid))
        }
        // Never silently widen a closed window's grant to the entire display.
        if let old,let index=choices.firstIndex(of:old){
            target.selectItem(at:index)
        }else{
            target.addItem(withTitle:"Choose a window")
            target.lastItem?.isEnabled=false
            target.selectItem(at:choices.count);viewEdit = .missing
            render()
        }
    }
    private var selected:RemoteScreen?{
        let i=target.indexOfSelectedItem
        return choices.indices.contains(i) ? choices[i]:nil
    }
    @objc private func setView(){
        guard let app=owner else{return}
        let mode:PhoneBridge.Access
        switch access.indexOfSelectedItem{
        case 1,2:
            guard let selected else{viewEdit = .missing;render();return}
            mode=access.indexOfSelectedItem==1 ? .follow(selected):.control(selected)
        default:mode = .tasks
        }
        let ok=app.phone.allowView(mode,detail:PictureDetail(rawValue:quality.indexOfSelectedItem) ?? .responsive)
        viewEdit = ok ? .saved:.editing
        render()
        if !ok{hint.stringValue="Couldn’t save. Check Privacy and the phone connection."}
        else if let target=mode.target,target != .display(CGMainDisplayID()){
            hint.stringValue="Shared only for this connection. Locking ends access."
        }else if mode == .tasks{hint.stringValue="Tasks only. Screen access is off."}
        else{hint.stringValue="Access saved. Your next iPhone task can open the live view."}
    }
    @objc private func pickWindow(){
        guard let app=owner else{return}
        app.phone.pickWindow(detail:PictureDetail(rawValue:quality.indexOfSelectedItem) ?? .responsive){[weak self] message in
            self?.render()
            if let message{self?.hint.stringValue=message}
        }
        render()
    }
    @objc private func endView(){
        if owner?.phone.usingPickedWindow==true{owner?.phone.stopPickedWindow()}
        else{owner?.phone.endView()}
        render()
    }
    @objc private func removePhone(){
        owner?.phone.forget()
        render()
    }
    @objc private func toggle(){
        guard let app=owner else{return}
        if app.phone.host.open{app.phone.turnOff();render();return}
        if app.phone.pairing.saved{app.phone.resumeSaved(app);render();return}
        let mode:PhoneBridge.Access
        switch access.indexOfSelectedItem{
        case 1,2:
            guard let selected else{viewEdit = .missing;render();return}
            mode=access.indexOfSelectedItem==1 ? .watch(selected):.control(selected)
        default:mode = .tasks
        }
        app.phone.start(app,mode:mode,detail:PictureDetail(rawValue:quality.indexOfSelectedItem) ?? .responsive,remember:remember.state == .on)
        render()
    }
}
