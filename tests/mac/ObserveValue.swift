// Independent readback for the signed Calculator acceptance window only.
// No clicks, capture, commands, history, unrelated windows or files.
import AppKit
import ApplicationServices

let args=CommandLine.arguments
guard args.count==3, let pid=Int32(args[1]),let window=UInt32(args[2]),AXIsProcessTrusted(),
      NSRunningApplication(processIdentifier:pid)?.bundleIdentifier=="com.apple.calculator",
      let list=CGWindowListCopyWindowInfo(.optionIncludingWindow,window) as? [[String:Any]],
      list.count==1,let current=list.first,current[kCGWindowOwnerPID as String] as? Int32==pid,
      current[kCGWindowIsOnscreen as String] as? Bool==true else{exit(2)}
func read(_ el:AXUIElement,_ attr:String)->CFTypeRef?{
    var raw:CFTypeRef?
    guard AXUIElementCopyAttributeValue(el,attr as CFString,&raw) == .success else{return nil}
    return raw
}
guard let windows=read(AXUIElementCreateApplication(pid),"AXWindows") as? [AXUIElement],
      windows.count==1,let main=windows.first else{exit(3)}
var queue=[main], count=0
while let node=queue.popLast(),count<80{
    count+=1
    if let key=read(node,"AXIdentifier") as? String,key.hasPrefix("StandardInputView;value:"){
        let text=String(key.dropFirst("StandardInputView;value:".count))
        guard !text.isEmpty,text.count<=80,text.allSatisfy({$0.isNumber || ".,−-+eE ×÷/*%()^".contains($0)}) else{exit(4)}
        print("Window",window,"display",text)
        exit(0)
    }
    if let kids=read(node,"AXChildren") as? [AXUIElement]{queue.append(contentsOf:kids.prefix(40))}
}
exit(5)
