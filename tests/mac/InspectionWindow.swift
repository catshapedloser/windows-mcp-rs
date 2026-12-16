// Test fixture. The work order numbers are painted pixels, absent from
// the view's accessibility properties, process arguments, and model prompt.
import AppKit
import IOKit

private final class Board:NSView{
    let start=Int.random(in:1200...4899)
    let finish=Int.random(in:5200...9799)
    var second=false
    override var isFlipped:Bool{true}
    override func isAccessibilityElement()->Bool{true}
    override func accessibilityRole()->NSAccessibility.Role?{.group}
    override func accessibilityLabel()->String?{"Inspection board"}
    override func draw(_ dirtyRect:NSRect){
        NSColor(calibratedWhite:0.08,alpha:1).setFill();bounds.fill()
        func text(_ value:String,_ p:CGPoint,_ font:NSFont,_ ink:NSColor){
            (value as NSString).draw(at:p,withAttributes:[.font:font,.foregroundColor:ink])
        }
        let tone=second ? NSColor(red:1,green:0.63,blue:0.8,alpha:1):NSColor(red:0.44,green:0.84,blue:1,alpha:1)
        text("Service desk",.init(x:36,y:22),.systemFont(ofSize:20,weight:.bold),.white)
        text("CURRENT JOB",.init(x:37,y:89),.monospacedSystemFont(ofSize:18,weight:.semibold),tone)
        text(String(second ? finish:start),.init(x:31,y:103),.monospacedSystemFont(ofSize:103,weight:.semibold),.white)
        tone.setFill()
        NSBezierPath(roundedRect:.init(x:36,y:258,width:478,height:6),xRadius:3,yRadius:3).fill()
        text(second ? "Ready for pickup":"Inspection in progress",.init(x:37,y:287),.systemFont(ofSize:21,weight:.medium),.white)
    }
}
@MainActor @main final class InspectionWindow:NSObject,NSApplicationDelegate{
    private let panel=NSWindow(contentRect:.init(x:0,y:0,width:550,height:350),styleMask:[.titled],backing:.buffered,defer:false)
    private let board=Board()
    private let folder=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
    private let hid=IOServiceGetMatchingService(kIOMainPortDefault,IOServiceMatching("IOHIDSystem"))
    private let start=CACurrentMediaTime()
    private var deadline:Double?
    private var live=false
    private var triggered=false
    private func idle()->Bool{
        guard hid != 0,let value=IORegistryEntryCreateCFProperty(hid,"HIDIdleTime" as CFString,kCFAllocatorDefault,0)?.takeRetainedValue() as? NSNumber,
              value.doubleValue>120_000_000_000,
              let session=CGSessionCopyCurrentDictionary() as? [String:Any],
              session["kCGSSessionOnConsoleKey"] as? Bool==true,session["CGSSessionScreenIsLocked"] as? Bool != true else{return false}
        return true
    }
    static func main(){
        let app=NSApplication.shared
        app.setActivationPolicy(.regular)
        let d=InspectionWindow()
        app.delegate=d;withExtendedLifetime(d){app.run()}
    }
    func applicationDidFinishLaunching(_ n:Notification){
        guard idle() else{exit(75)}
        panel.title="Inspection board";panel.contentView=board
        panel.appearance=NSAppearance(named:.darkAqua)
        panel.isReleasedWhenClosed=false
        panel.center()
        NSApp.activate(ignoringOtherApps:true)
        guard idle() else{exit(75)}
        panel.makeKeyAndOrderFront(nil)
        Timer.scheduledTimer(withTimeInterval:0.016,repeats:true){_ in MainActor.assumeIsolated{self.tick()}}
    }
    private func signal(_ name:String,_ value:String=""){
        try? value.write(to:folder.appendingPathComponent(name),atomically:true,encoding:.utf8)
    }
    private func tick(){
        let now=CACurrentMediaTime()
        let focused=NSApp.isActive && panel.isKeyWindow
        if !idle() || (live && !focused) || now-start>75 || FileManager.default.fileExists(atPath:folder.appendingPathComponent("end").path){
            if !idle() || !focused{signal("released")}
            panel.orderOut(nil);NSApp.terminate(nil);return
        }
        if !live && focused{
            live=true;signal("target","\(board.start) \(board.finish)")
        }
        if live && !triggered && FileManager.default.fileExists(atPath:folder.appendingPathComponent("change").path){
            triggered=true;deadline=now+0.72
        }
        if !board.second,let deadline,now>=deadline{
            board.second=true;board.display();signal("changed")
        }
    }
}
