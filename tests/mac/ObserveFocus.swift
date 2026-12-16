// Read only during operator testing. Never logs user app names, text,
// document titles, input, or identifiers of any unrelated processes.
import AppKit
import ApplicationServices

@main enum ObserveFocus {
    @MainActor static func main() async {
        let args=CommandLine.arguments
        guard args.count==4,let clock=Int32(args[1]),let pilot=Int32(args[2]),let seconds=Int(args[3]),
              (1...240).contains(seconds),
              NSRunningApplication(processIdentifier:clock)?.bundleIdentifier=="com.apple.clock",
              NSRunningApplication(processIdentifier:pilot)?.bundleIdentifier=="com.circuitpaw.pilot"
        else {exit(2)}
        func label(_ pid:Int32?) -> String {
            switch pid {
            case clock:return "clock"
            case pilot:return "lab"
            case nil,0:return "none"
            default:return "other"
            }
        }
        let start=ContinuousClock.now,end=start.advanced(by:.seconds(seconds))
        var last=""
        let system=AXUIElementCreateSystemWide()
        AXUIElementSetMessagingTimeout(system,0.045)
        while ContinuousClock.now<end {
            let workspace=NSWorkspace.shared.frontmostApplication?.processIdentifier
            var element:CFTypeRef?
            var pid:pid_t=0
            if AXUIElementCopyAttributeValue(system,kAXFocusedApplicationAttribute as CFString,&element) == .success,
                let element,CFGetTypeID(element)==AXUIElementGetTypeID(){
                AXUIElementGetPid(element as! AXUIElement,&pid)
            }
            let state="workspace \(label(workspace)) AX \(label(pid))"
            if state != last {
                let t=start.duration(to:.now).components
                print(t.seconds*1000+t.attoseconds/1_000_000_000_000_000,state)
                fflush(stdout)
                last=state
            }
            try? await Task.sleep(for:.milliseconds(25))
        }
    }
}
