// A real AppKit form in a separate process. It does not know which values
// Pilot plans to enter. The only way in is its visible controls.
import AppKit
import IOKit

// This fixture only activates when a test explicitly asks for a foreground
// window, with the user idle. It never posts HID events or grabs the keyboard.
private let foreground = CommandLine.arguments.contains("--foreground")
private final class IdleGuard {
    let service=IOServiceGetMatchingService(kIOMainPortDefault,IOServiceMatching("IOHIDSystem"))
    deinit {if service != 0 {IOObjectRelease(service)}}
    func allowed() -> Bool{
        guard service != 0,let value=IORegistryEntryCreateCFProperty(service,"HIDIdleTime" as CFString,kCFAllocatorDefault,0)?.takeRetainedValue() as? NSNumber,
              value.doubleValue>=120_000_000_000,
              let session=CGSessionCopyCurrentDictionary() as? [String:Any],
              session["kCGSSessionOnConsoleKey"] as? Bool == true,
              session["CGSSessionScreenIsLocked"] as? Bool != true else{return false}
        return true
    }
}
final class DeskWindow:NSPanel {
    override var canBecomeKey:Bool{foreground}
    override var canBecomeMain:Bool{foreground}
}
@main @MainActor final class Orders:NSObject,NSApplicationDelegate{
    let home=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
    let page=DeskWindow(contentRect:NSRect(x:0,y:0,width:598,height:474),styleMask:foreground ? [.titled]:[.nonactivatingPanel,.titled],backing:.buffered,defer:false)
    let ticket=NSTextField(string:"")
    let group=NSTextField(string:"")
    let note=NSTextField(wrappingLabelWithString:"")
    let ready=NSButton(checkboxWithTitle:"Reviewed for pickup",target:nil,action:nil)
    let saved=NSTextField(labelWithString:"No changes yet")
    let store=NSButton(title:"Save draft",target:nil,action:nil)
    var original=0,ticks=0,focused=0
    private let idle=IdleGuard()
    var released=false
    var content=""
    var didSave=false
    private var totals=[String:(NSTextField,String)]()
    var ending=false
    static func main(){
        let app=NSApplication.shared
        app.setActivationPolicy(.accessory)
        let d=Orders()
        app.delegate=d
        withExtendedLifetime(d){app.run()}
    }
    func applicationDidFinishLaunching(_ notification:Notification){
        guard let screen=NSScreen.screens.first,let view=page.contentView else{exit(3)}
        page.title="Parts desk"
        page.isReleasedWhenClosed=false;page.hidesOnDeactivate=false;page.ignoresMouseEvents=true
        page.appearance=NSAppearance(named:.aqua)
        page.setFrameOrigin(.init(x:96,y:screen.frame.maxY-125-page.frame.height))
        let x=24.0
        @discardableResult func title(_ name:String,_ at:CGFloat,_ y:CGFloat,_ w:CGFloat,_ size:CGFloat,_ weight:NSFont.Weight = .regular)->NSTextField{
            let field=NSTextField(labelWithString:name)
            field.font=NSFont.systemFont(ofSize:size,weight:weight)
            field.textColor=size<14 ? .secondaryLabelColor:.labelColor
            field.frame = .init(x:at,y:y,width:w,height:ceil(size*1.45))
            view.addSubview(field)
            return field
        }
        func box(_ field:NSTextField,_ label:String,_ x:CGFloat,_ y:CGFloat,_ w:CGFloat,_ h:CGFloat){
            field.isEditable=true;field.isSelectable=true;field.isBezeled=true;field.drawsBackground=true
            field.font = .systemFont(ofSize:15)
            field.placeholderString=label;field.setAccessibilityLabel(label)
            field.frame=CGRect(x:x,y:y,width:w,height:h)
            view.addSubview(field)
        }
        box(ticket,"Request number",x,209,219,27)
        box(group,"Assigned team",263,209,310,27)
        box(note,"Reply",x,75,549,100)
        note.usesSingleLineMode=false;note.maximumNumberOfLines=5;note.lineBreakMode = .byWordWrapping
        title("Parts requests",x,421,360,23,.semibold)
        let tableURL=home.appendingPathComponent("parts-requests.csv")
        guard let source=try? String(contentsOf:tableURL,encoding:.utf8)else{exit(4)}
        let lines=source.split(separator:"\n").dropFirst().map{line->[String] in
            var fields=[String](),part=""
            var quote=false
            for ch in line{
                if ch=="\""{quote.toggle()}
                else if ch=="," && !quote{fields.append(part);part=""}else{part.append(ch)}
            }
            return fields+[part]
        }
        let left:[CGFloat]=[x,101,203,440,495],widths:[CGFloat]=[72,99,224,51,84]
        for (i,key) in ["Request","Status","Item","Qty","Total"].enumerated(){title(key,left[i],391,widths[i],12,.medium)}
        for (n,row) in lines.prefix(5).enumerated() where row.count==8{
            let y=365-CGFloat(n)*24
            for (i,s) in [row[0],row[1],row[3],row[4],"$"+row[6]].enumerated(){
                let label=title(s,left[i],y,widths[i],14,i==0 ? .medium:.regular)
                if i==4{totals[row[0]]=(label,s)}
            }
        }
        title("Request number",x,238,221,12,.medium)
        title("Assigned team",263,238,215,12,.medium)
        title("Unsent reply",x,177,400,12,.medium)
        let line=NSBox(frame:.init(x:x,y:264,width:549,height:1));line.boxType = .separator;view.addSubview(line)
        ready.frame = .init(x:23,y:25,width:181,height:26)
        ready.setAccessibilityLabel("Reviewed for pickup")
        ready.target=self;ready.action=#selector(tick)
        view.addSubview(ready)
        saved.textColor = .secondaryLabelColor;saved.frame = .init(x:215,y:28,width:205,height:21)
        view.addSubview(saved)
        store.frame = .init(x:451,y:21,width:131,height:33)
        store.target=self;store.action=#selector(save)
        view.addSubview(store)
        original=NSPasteboard.general.changeCount
        if foreground {
            guard idle.allowed() else{exit(75)}
            NSApp.activate(ignoringOtherApps:true)
            guard idle.allowed() else{end();return}
            page.makeKeyAndOrderFront(nil)
        } else{page.orderBack(nil)}
        tick()
        Timer.scheduledTimer(withTimeInterval:0.015,repeats:true){_ in MainActor.assumeIsolated{self.tick()}}
        DispatchQueue.main.asyncAfter(deadline:.now()+(foreground ? 6:150)){self.end()}
    }
    @objc func save(){
        guard !didSave,!ticket.stringValue.isEmpty,!group.stringValue.isEmpty,!note.stringValue.isEmpty else{return}
        let body="\(ticket.stringValue)\n\(group.stringValue)\n\(note.stringValue)\n"
        let file=home.appendingPathComponent("Reply.txt")
        do{
            try Data(body.utf8).write(to:file,options:.withoutOverwriting)
            if try String(contentsOf:file,encoding:.utf8)==body{
                didSave=true;store.title="Saved";store.isEnabled=false
                saved.stringValue="Saved to Reply.txt";tick()
            }
        }catch{saved.stringValue="Check save location"}
    }
    @objc func tick(){
        guard !ending else{return}
        ticks+=1
        // Let the data source reprice an order while a separate process
        // is reading the window. It never modifies the editable fields.
        if CommandLine.arguments.contains("--reprice"){
            let file=home.appendingPathComponent("refresh-total")
            if let command=try? String(contentsOf:file,encoding:.utf8),
               let (label,original)=totals[command.trimmingCharacters(in:.whitespacesAndNewlines)]{
                label.stringValue=label.stringValue==original ? "$583.10":original
                try? FileManager.default.removeItem(at:file)
            }
        }
        if foreground && (!idle.allowed() || (focused>0 && (!page.isKeyWindow || !NSApp.isActive))) {
            released=true;end();return
        }
        if foreground ? (page.isKeyWindow && NSApp.isActive) : (page.isKeyWindow || NSApp.isActive){focused+=1}
        if FileManager.default.fileExists(atPath:home.appendingPathComponent("close").path){end();return}
        let text="\(ticket.stringValue) \(group.stringValue) \(note.stringValue) \(ready.state.rawValue) \(didSave) \(focused>0)"
        if text != content{
            if !content.isEmpty && !didSave{saved.stringValue="Unsaved changes"}
            content=text;observe()
        }
    }
    func observe(){
        let top=NSScreen.screens.first!.frame.maxY
        let frames=[ticket,group,note,ready,store].map{field->[CGFloat] in
            let global=page.convertToScreen(field.frame)
            return [global.minX,top-global.maxY,global.width,global.height]
        }
        let record:[String:Any]=["pid":getpid(),"window":page.windowNumber,"fields":frames,"request":ticket.stringValue,"team":group.stringValue,"reply":note.stringValue,"reviewed":ready.state == .on,"saved":didSave,"changedClipboard":NSPasteboard.general.changeCount != original,"focusSamples":focused,"samples":ticks,"closed":ending,"released":released,"foregroundTest":foreground]
        try? JSONSerialization.data(withJSONObject:record,options:[.sortedKeys]).write(to:home.appendingPathComponent("result.json"),options:.atomic)
    }
    func end(){
        if ending{return}
        ending=true;observe()
        page.orderOut(nil);NSApp.terminate(nil)
    }
}
