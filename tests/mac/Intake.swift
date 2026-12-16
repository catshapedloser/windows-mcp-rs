import AppKit

// An independent nonactivating application. Its own fields and receipts are
// the oracle, not the MCP server result. It is click-through and auto-closes.
final class BackgroundForm:NSPanel {
    override var canBecomeKey:Bool{false}
    override var canBecomeMain:Bool{false}
}
@MainActor final class Intake:NSObject,NSApplicationDelegate{
    let request=NSTextField(string:"")
    let team=NSTextField(string:"")
    let prepared=NSButton(checkboxWithTitle:"Ready for pickup",target:nil,action:nil)
    let inert=NSButton(title:"Check status",target:nil,action:nil)
    let destination=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
    let panel=BackgroundForm(contentRect:.init(x:0,y:0,width:277,height:136),styleMask:[.nonactivatingPanel,.titled],backing:.buffered,defer:false)
    var hits=0
    var active=0
    var samples=0
    var clipboard=0
    var last=""
    func applicationDidFinishLaunching(_ n:Notification){
        guard let screen=NSScreen.main else{exit(3)}
        panel.title="Pilot Intake "+destination.lastPathComponent
        panel.hidesOnDeactivate=false;panel.ignoresMouseEvents=true
        panel.isReleasedWhenClosed=false
        panel.level = .normal
        panel.setFrameOrigin(CGPoint(x:screen.visibleFrame.maxX-300,y:screen.visibleFrame.minY+8))
        for (i,item) in [(request,"Request number"),(team,"Assigned team")].enumerated(){
            item.0.placeholderString=item.1;item.0.setAccessibilityLabel(item.1)
            item.0.frame=NSRect(x:12,y:100-i*29,width:253,height:24)
            panel.contentView!.addSubview(item.0)
        }
        prepared.setAccessibilityLabel("Ready for pickup")
        prepared.frame=NSRect(x:12,y:40,width:210,height:22)
        prepared.target=self;prepared.action=#selector(toggle)
        inert.frame=NSRect(x:9,y:4,width:135,height:30)
        inert.target=self;inert.action=#selector(noAction)
        panel.contentView!.addSubview(prepared);panel.contentView!.addSubview(inert)
        clipboard=NSPasteboard.general.changeCount
        panel.orderBack(nil)
        tick()
        Timer.scheduledTimer(withTimeInterval:0.008,repeats:true){ _ in MainActor.assumeIsolated {self.tick()} }
        DispatchQueue.main.asyncAfter(deadline:.now()+20){self.end()}
    }
    @objc func noAction(){hits+=1;tick()}
    @objc func toggle(){tick()}
    var ending=false
    func tick(){
        if ending{return}
        samples+=1
        if panel.isKeyWindow || NSApp.isActive {active+=1}
        let change="\(request.stringValue)/\(team.stringValue)/\(prepared.state.rawValue)/\(hits)/\(active)"
        if change != last{last=change;save()}
        if FileManager.default.fileExists(atPath:destination.appendingPathComponent("close").path){end()}
    }
    func end(){
        if ending{return}
        ending=true;save()
        panel.orderOut(nil)
        NSApp.terminate(nil)
    }
    func save(){
        let data:[String:Any]=["pid":getpid(),"window":panel.windowNumber,"request":request.stringValue,"team":team.stringValue,"ready":prepared.state == .on,"inert":hits,"focus":active,"samples":samples,"clipboard_delta":NSPasteboard.general.changeCount-clipboard,"closed":ending]
        try? JSONSerialization.data(withJSONObject:data,options:[.sortedKeys]).write(to:destination.appendingPathComponent("result.json"),options:.atomic)
    }
}
@main struct Run {
    @MainActor static func main(){
        let app=NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate=Intake()
        app.delegate=delegate
        withExtendedLifetime(delegate){app.run()}
    }
}
