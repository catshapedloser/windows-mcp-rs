// Independent native readback of the service desk PDF fixture. No input,
// document contents, screen recording or walking of other applications.
import AppKit
import ApplicationServices

let args=CommandLine.arguments
guard args.count==3,let pid=Int32(args[1]),let id=UInt32(args[2]),id>0,pid>0,
      AXIsProcessTrusted(),NSRunningApplication(processIdentifier:pid)?.bundleIdentifier=="com.apple.Preview",
      let rows=CGWindowListCopyWindowInfo(.optionIncludingWindow,id) as? [[String:Any]],
      rows.count==1,let row=rows.first,row[kCGWindowOwnerPID as String] as? Int32==pid,
      row[kCGWindowIsOnscreen as String] as? Bool==true
else{print("Window identity unavailable");exit(2)}
func read(_ node:AXUIElement,_ key:String)->CFTypeRef?{
    var value:CFTypeRef?
    guard AXUIElementCopyAttributeValue(node,key as CFString,&value) == .success else{return nil}
    return value
}
guard let windows=read(AXUIElementCreateApplication(pid),"AXWindows") as? [AXUIElement],
      windows.count==1,let w=windows.first else{print("Not a single window");exit(3)}
guard (read(w,"AXTitle") as? String)?.hasPrefix("Pilot-Service-Review.pdf")==true
else{print("Title mismatch");exit(3)}
guard let address=read(w,"AXDocument") as? String,let url=URL(string:address),url.isFileURL,
      url.path.hasSuffix("/ui22c/service35/Pilot-Service-Review.pdf")
else{print("Document mismatch");exit(3)}
let labels=["THIS WEEK","QUESTION FOR THE MEETING","Harbor Cycle Repair Weekly service review","OPEN REPAIRS","NEXT STEPS","SPARE PARTS ORDER"]
var queue=[w],count=0,values=[Int:CGSize](),zoom=0
while let node=queue.popLast(),count<450{
    count+=1
    let role=read(node,"AXRole") as? String
    if role=="AXStaticText",let value=read(node,"AXValue") as? String,let index=labels.firstIndex(of:value),
       let raw=read(node,"AXSize"),CFGetTypeID(raw)==AXValueGetTypeID(){
        var size=CGSize.zero
        if AXValueGetValue(raw as! AXValue,.cgSize,&size),size.width>0,size.height>0{values[index]=size}
    }
    if role=="AXButton",let name=read(node,"AXDescription") as? String,["zoom in","zoom out"].contains(name.lowercased()){
        zoom+=1
    }
    if ["AXTextField","AXTextArea","AXSearchField","AXSheet","AXMenu"].contains(role ?? ""){continue}
    if let children=read(node,"AXChildren") as? [AXUIElement]{queue.append(contentsOf:children.prefix(65))}
}
print("Window",id,"nodes",count,"zoom buttons",zoom,"foreground",NSRunningApplication(processIdentifier:pid)?.isActive == true)
for i in values.keys.sorted(){if let s=values[i]{print("line",i,"width",Int(s.width.rounded()),"height",Int(s.height.rounded()))}}
guard values.count>=2 else{exit(4)}
