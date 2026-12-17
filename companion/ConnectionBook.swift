import AppKit

/// Connections use the same window as the model picker. A registered command
/// and a live MCP stream have different labels and removal never signs out.
@MainActor final class ConnectionBook:NSView {
    override var isFlipped:Bool{true}
    var addAll:(()->Void)?
    var checkLinks:(()->Void)?
    let test=NSButton(title:"Test links",target:nil,action:nil)
    var change:((String,Bool)->Void)?
    var note:String?{didSet{if let note{footer.stringValue=note}}}
    let connect=NSButton(title:"Connect installed agents",target:nil,action:nil)
    private let footer=NSTextField(wrappingLabelWithString:"")
    private let summary=NSTextField(labelWithString:"")
    private var rows=[String:(NSTextField,NSTextField,NSButton,NSImageView)]()
    private var slots=[String:NSView]()
    private let list=NSScrollView(frame:.init(x:0,y:45,width:543,height:358))
    private var removable=Set<String>()
    override init(frame:NSRect){
        super.init(frame:frame)
        wantsLayer=true
        layer?.backgroundColor=NSColor.pilotInk.withAlphaComponent(1).cgColor
        summary.frame=NSRect(x:27,y:17,width:489,height:22)
        summary.font = .systemFont(ofSize:14,weight:.semibold);summary.textColor = .pilotText
        addSubview(summary)
        let document=Rows(frame:.init(x:0,y:0,width:543,height:CGFloat(AgentDirectory.names.count)*58+4))
        for (i,pair) in AgentDirectory.names.enumerated(){
            let slot=Rows(frame:.init(x:0,y:CGFloat(i)*58+4,width:543,height:58))
            let icon=NSImageView(frame:.init(x:27,y:12,width:24,height:24))
            let name=NSTextField(labelWithString:pair.1)
            let detail=NSTextField(labelWithString:"Checking")
            let action=NSButton(title:"Add",target:self,action:#selector(toggle(_:)))
            name.frame=NSRect(x:64,y:4,width:284,height:21)
            name.textColor = .pilotText;name.font = .systemFont(ofSize:14,weight:.semibold)
            detail.frame=NSRect(x:64,y:25,width:323,height:20)
            detail.font = .systemFont(ofSize:12);detail.textColor = .pilotSecondary
            action.frame=NSRect(x:401,y:6,width:116,height:37)
            action.bezelStyle = .rounded;action.identifier=NSUserInterfaceItemIdentifier(pair.0)
            action.setAccessibilityLabel("Add Pilot to "+pair.1)
            for v:NSView in [icon,name,detail,action]{slot.addSubview(v)}
            rows[pair.0]=(name,detail,action,icon)
            let rule=NSBox(frame:.init(x:64,y:52,width:447,height:1));rule.boxType = .separator;slot.addSubview(rule)
            document.addSubview(slot);slots[pair.0]=slot
        }
        list.documentView=document
        list.hasVerticalScroller=true;list.autohidesScrollers=true;list.scrollerStyle = .overlay
        list.drawsBackground=false
        addSubview(list)
        footer.frame=NSRect(x:27,y:408,width:483,height:41)
        footer.font = .systemFont(ofSize:12);footer.textColor = .pilotSecondary
        addSubview(footer)
        test.frame=NSRect(x:20,y:452,width:143,height:45)
        test.bezelStyle = .rounded;test.controlSize = .large
        test.target=self;test.action = #selector(check)
        test.toolTip="Check saved commands against Pilot without calling any model."
        addSubview(test)
        connect.frame=NSRect(x:168,y:452,width:350,height:45)
        connect.bezelStyle = .rounded;connect.controlSize = .large;connect.bezelColor = .pilotSky
        connect.target=self;connect.action = #selector(all)
        addSubview(connect)
    }
    required init?(coder:NSCoder){fatalError()}
    // More agents than rows: show the scroller for a moment when the list opens.
    override func viewDidUnhide(){super.viewDidUnhide();list.flashScrollers()}
    @objc private func check(){checkLinks?()}
    @objc private func all(){addAll?()}
    @objc private func toggle(_ button:NSButton){
        if let id=button.identifier?.rawValue{change?(id,removable.contains(id))}
    }
    func apply(_ data:AgentDirectory){
        removable.removeAll()
        var added=0
        for (key,label) in AgentDirectory.names{
            guard let (name,description,button,image)=rows[key] else{continue}
            let row=data.entry(key)
            let registered=[AgentDirectory.Registration.registered,.alias,.otherCopy].contains(row.registration)
            if registered{added+=1}
            var parts=[String]()
            if row.live>0{parts.append(row.live==1 ? "Live":"\(row.live) sessions")}
            if row.plan.connected {parts.append(row.plan == .connecting ? "Connecting":"ChatGPT plan ready")}
            else if row.account==true{parts.append("Signed in")}
            if row.live==0 || !registered{parts.append(row.registration.label)}
            description.stringValue=parts.joined(separator:"   ·   ")
            let unavailable=row.registration == .missing && !row.connected
            name.textColor=unavailable ? .pilotSecondary:.pilotText
            description.toolTip=row.details
            description.textColor=row.connected ? .pilotSky:.pilotSecondary
            let symbol=row.live>0 ? "waveform":(registered ? "checkmark.circle.fill":row.connected ? "bolt.circle":"circle.dotted")
            image.image=NSImage(systemSymbolName:symbol,accessibilityDescription:nil)
            image.contentTintColor=row.live>0 ? .pilotSky:registered ? .pilotViolet:row.connected ? .pilotRose:.pilotSecondary
            if row.canRemove{removable.insert(key)}
            button.isHidden = !row.canRegister && !row.canRemove
            button.isEnabled = !data.busy && row.live==0
            button.title=row.canRemove ? "Remove":"Add"
            button.setAccessibilityLabel((row.canRemove ? "Remove Pilot from ":"Add Pilot to ")+label)
        }
        // Apps on this Mac come first, so the list opens on what can be used.
        let ids=AgentDirectory.names.map{$0.0}
        let absent=ids.filter{data.entry($0).registration == .missing && !data.entry($0).connected}
        for (i,id) in (ids.filter{!absent.contains($0)}+absent).enumerated(){
            slots[id]?.setFrameOrigin(.init(x:0,y:CGFloat(i)*58+4))
        }
        summary.stringValue="\(added) added    ·    \(data.liveCount) live "+(data.liveCount==1 ? "session":"sessions")
        test.isEnabled = !data.busy && !removable.isEmpty
        footer.stringValue=note ?? "Reopen an app after adding it. Live sessions appear when an agent connects to Pilot. Testing a link uses no model requests."
        if data.busy{footer.stringValue="Checking each app’s settings…"}
        if data.operation == .testing{footer.stringValue="Testing saved links with a local task…"}
        connect.title=data.busy ? "Checking…":data.candidates.isEmpty ? "No new apps to connect":"Connect installed agents"
        connect.isEnabled = !data.busy && !data.candidates.isEmpty
    }
}

/// Rows are laid out from the top.
private final class Rows:NSView{override var isFlipped:Bool{true}}
