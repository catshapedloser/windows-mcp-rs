// Independent observer for a single Pilot lab document. No activation,
// input, save calls or text output. Do not accept arbitrary paths.
import AppKit
import ApplicationServices
let args=CommandLine.arguments
guard args.count==3,let pid=Int32(args[1]),
      let app=NSRunningApplication(processIdentifier:pid),
      app.bundleIdentifier=="com.apple.TextEdit",AXIsProcessTrusted() else{exit(2)}
let file=URL(fileURLWithPath:args[2]).standardizedFileURL
let root=file.deletingLastPathComponent()
guard file.resolvingSymlinksInPath()==file,
      file.lastPathComponent.range(of:"^Pilot-Note-[A-Za-z0-9_-]{16}\\.txt$",options:.regularExpression) != nil,
      root.lastPathComponent=="exports",
      root.deletingLastPathComponent().lastPathComponent.range(of:"^ui[0-9]{2}[a-z0-9]*$",options:.regularExpression) != nil,
      ["work","pilot-lab-1215"].contains(root.deletingLastPathComponent().deletingLastPathComponent().lastPathComponent),
      let info=try? file.resourceValues(forKeys:[.isRegularFileKey,.fileSizeKey]),
      info.isRegularFile==true,let bytes=info.fileSize,bytes<65536 else{exit(3)}
func read(_ el:AXUIElement,_ attr:String)->CFTypeRef?{
    var result:CFTypeRef?
    guard AXUIElementCopyAttributeValue(el,attr as CFString,&result) == .success else{return nil}
    return result
}
func el(_ source:AXUIElement,_ attr:String)->AXUIElement?{
    guard let v=read(source,attr),CFGetTypeID(v)==AXUIElementGetTypeID() else{return nil}
    return (v as! AXUIElement)
}
func list(_ source:AXUIElement,_ attr:String="AXChildren")->[AXUIElement]{
    read(source,attr) as? [AXUIElement] ?? []
}
func status(_ source:AXUIElement,_ attr:String)->String{
    guard let value=read(source,attr) as? NSNumber else{return "unknown"}
    return value.stringValue
}
let owner=AXUIElementCreateApplication(pid)
let matches=list(owner,"AXWindows").filter{w in
    guard let v=read(w,"AXDocument") else{return false}
    let url=(v as? URL) ?? ((v as? String).flatMap{URL(string:$0)})
    return url?.standardizedFileURL.path==file.path
}
guard matches.count==1,let win=matches.first else{exit(4)}
print("foreground",app.isActive,"main",el(owner,"AXMainWindow")==win,"focused",el(owner,"AXFocusedWindow")==win,"edited",status(win,"AXEdited"),"bytes on disk",bytes)
let views=list(win).filter{read($0,"AXRole") as? String=="AXScrollArea"}.flatMap{list($0)}.filter{read($0,"AXRole") as? String=="AXTextArea"}
if views.count==1,let field=views.first,let value=read(field,"AXValue") as? String{
    let data=try Data(contentsOf:file)
    print("editor focus",el(owner,"AXFocusedUIElement")==field,"visible bytes",value.utf8.count,"same",Data(value.utf8)==data)
}
if let top=el(owner,"AXMenuBar"){
    for heading in list(top).prefix(6){
        for menu in list(heading).prefix(1){
            for item in list(menu).prefix(52) where (read(item,"AXMenuItemCmdChar") as? String)?.lowercased()=="s" {
                print("S modifiers",status(item,"AXMenuItemCmdModifiers"),"enabled",status(item,"AXEnabled"))
            }
        }
    }
}
