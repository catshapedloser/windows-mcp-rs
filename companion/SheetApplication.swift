import AppKit

/// Only opens a local .xlsx supplied by Pilot's workbook writer. Never sends a
/// file to a web app or simulates input in a user's current spreadsheet.
@MainActor struct SheetApplication{
    enum Editor:String{
        case excel="Microsoft Excel",numbers="Numbers"
        var identifiers:[String]{
            switch self{
            case .excel:return ["com.microsoft.Excel"]
            case .numbers:return ["com.apple.Numbers","com.apple.iWork.Numbers"]
            }
        }
    }
    struct Match{
        let pid:pid_t
        let element:AXUIElement
        let document:Bool
        let title:Bool
    }
    let editor:Editor
    let bundle:URL
    let identifier:String
    static func installed(preferring editor:Editor = .excel)->Self?{
        let workspace=NSWorkspace.shared
        for kind in [editor,editor == .excel ? .numbers:.excel]{
            for id in kind.identifiers{
                guard let app=workspace.urlForApplication(withBundleIdentifier:id),
                      app.isFileURL,Bundle(url:app)?.bundleIdentifier==id else{continue}
                return Self(editor:kind,bundle:app,identifier:id)
            }
        }
        return nil
    }
    func open(_ file:URL)async->pid_t?{
        guard !Task.isCancelled,file.isFileURL,file.pathExtension=="xlsx",
              let values=try? file.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey]),
              values.isRegularFile == true,values.isSymbolicLink == false else{return nil}
        let configuration=NSWorkspace.OpenConfiguration()
        configuration.activates=false;configuration.addsToRecentItems=false
        configuration.promptsUserIfNeeded=false
        return await withCheckedContinuation{continuation in
            NSWorkspace.shared.open([file],withApplicationAt:bundle,configuration:configuration){app,error in
                guard error==nil,let app,app.bundleIdentifier==identifier else{
                    continuation.resume(returning:nil);return
                }
                continuation.resume(returning:app.processIdentifier)
            }
        }
    }
    static func value(_ element:AXUIElement,_ key:String)->AnyObject?{
        var result:CFTypeRef?
        return AXUIElementCopyAttributeValue(element,key as CFString,&result) == .success ? result:nil
    }
    static func matchesTitle(_ label:String?,_ file:URL)->Bool{
        guard let label else{return false}
        return label==file.lastPathComponent || label==file.deletingPathExtension().lastPathComponent
    }
    /// Inspect only the official first launch panel. Never click through a
    /// license, trial or sign in prompt. The .xlsx can be viewed locally.
    func waitingForLicense(_ pid:pid_t)->Bool{
        guard editor == .numbers,AXIsProcessTrusted(),NSRunningApplication(processIdentifier:pid)?.bundleIdentifier==identifier else{return false}
        let app=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app,0.06)
        guard let windows=Self.value(app,kAXWindowsAttribute) as? [AXUIElement] else{return false}
        for win in windows.prefix(4) {
            // The welcome panel can have an empty AXTitle even when the
            // window server displays the app name. Never inspect a worksheet.
            let title=Self.value(win,kAXTitleAttribute) as? String ?? ""
            if !title.isEmpty && !["Numbers","What’s New in Numbers","What's New in Numbers"].contains(title){continue}
            var nodes=[win],intro=false,button=false
            for _ in 0..<72{
                guard let el=nodes.popLast() else{break}
                let role=Self.value(el,kAXRoleAttribute) as? String ?? ""
                if ["AXTable","AXOutline","AXGrid","AXTextArea"].contains(role){continue}
                for key in [kAXTitleAttribute,kAXDescriptionAttribute,kAXValueAttribute,kAXHelpAttribute]{
                    guard let text=Self.value(el,key) as? String else{continue}
                    if text.localizedCaseInsensitiveContains("Numbers Software License Agreement"){return true}
                    if text.replacingOccurrences(of:"’",with:"'")=="What's New in Numbers"{intro=true}
                    if role=="AXButton" && text=="Continue"{button=true}
                }
                if intro && button{return true}
                if let children=Self.value(el,kAXChildrenAttribute) as? [AXUIElement]{nodes.append(contentsOf:children.prefix(40))}
            }
        }
        return false
    }
    var pendingFirstRun:Bool{
        editor == .numbers && NSRunningApplication.runningApplications(withBundleIdentifier:identifier).contains{waitingForLicense($0.processIdentifier)}
    }
    func locate(_ file:URL,in pid:pid_t)->Match?{
        guard !Task.isCancelled,pid>0,AXIsProcessTrusted(),
              NSRunningApplication(processIdentifier:pid)?.bundleIdentifier==identifier else{return nil}
        let root=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(root,0.08)
        guard let windows=Self.value(root,kAXWindowsAttribute) as? [AXUIElement] else{return nil}
        let path=file.standardizedFileURL.path
        for w in windows.prefix(20){
            AXUIElementSetMessagingTimeout(w,0.08)
            let raw=Self.value(w,kAXDocumentAttribute)
            let direct=raw as? URL
            let url=direct ?? (raw as? String).flatMap{URL(string:$0)}
            let same=(url?.isFileURL==true && url?.standardizedFileURL.path==path) || (raw as? String)==path
            let title=Self.matchesTitle(Self.value(w,kAXTitleAttribute) as? String,file)
            // Numbers may import into a new unsaved window. A title alone
            // can select a capture candidate but never confirms a document.
            if same || (title && raw==nil){
                return Match(pid:pid,element:w,document:same,title:title)
            }
        }
        return nil
    }
}
