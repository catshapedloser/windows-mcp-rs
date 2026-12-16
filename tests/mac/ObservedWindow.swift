// Print only window numbers, dimensions and foreground state for an owned
// acceptance window. Does not read user content, activate or send events.
import AppKit
let args=CommandLine.arguments
guard args.count==3,let pid=Int32(args[1]),let app=NSRunningApplication(processIdentifier:pid),
      let id=app.bundleIdentifier,id==args[2],
      ["com.apple.clock","com.apple.calculator","com.apple.TextEdit","com.apple.Preview","com.circuitpaw.pilot","com.microsoft.Excel","com.apple.Numbers"].contains(id)
else{exit(2)}
let list=(CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]]) ?? []
for row in list where row[kCGWindowOwnerPID as String] as? Int32==pid{
    guard let wid=row[kCGWindowNumber as String] as? UInt32,let b=row[kCGWindowBounds as String] as? NSDictionary,
          let r=CGRect(dictionaryRepresentation:b),r.height>58,r.width>120 else{continue}
    print(wid,Int(r.width),Int(r.height),app.isActive)
}
