import AppKit
import ScreenCaptureKit

/// Window housekeeping only for the newly launched test PDF. No title or
/// coordinate guess is enough to select an existing Preview window.
@MainActor final class PreviewFixture{
    static let shared=PreviewFixture()
    var pid:pid_t?
    private var document:URL?
    private(set) var window:SCWindow?
    var positioned:((SCWindow)async throws->Void)?
    static var idle:Bool{
        [CGEventType.keyDown,.leftMouseDown,.rightMouseDown,.scrollWheel].allSatisfy{
            CGEventSource.secondsSinceLastEventType(.combinedSessionState,eventType:$0)>120
        }
    }
    static var available:Bool{
        let apps=NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.Preview")
        if apps.isEmpty{return true}
        guard apps.count==1,let p=apps.first,ProcessInfo.processInfo.environment["PILOT_UNUSED_PREVIEW"]==String(p.processIdentifier),!p.isActive else{return false}
        var result:CFTypeRef?
        let root=AXUIElementCreateApplication(p.processIdentifier)
        return AXUIElementCopyAttributeValue(root,kAXWindowsAttribute as CFString,&result) == .success && (result as? [AXUIElement])?.isEmpty==true
    }
    func launched(_ url:URL,_ id:pid_t){
        guard let lab=DocumentRequest.labRoot,url.standardizedFileURL.path.hasPrefix(lab.standardizedFileURL.path+"/Downloads/"),
              NSRunningApplication(processIdentifier:id)?.bundleIdentifier=="com.apple.Preview" else{return}
        pid=id;document=url
    }
    func owned()->AXUIElement?{
        guard let pid,let document,let p=NSRunningApplication(processIdentifier:pid),p.bundleIdentifier=="com.apple.Preview" else{return nil}
        let root=AXUIElementCreateApplication(pid)
        func read(_ v:AXUIElement,_ key:String)->AnyObject?{
            var f:CFTypeRef?
            return AXUIElementCopyAttributeValue(v,key as CFString,&f) == .success ? f:nil
        }
        guard let windows=read(root,kAXWindowsAttribute) as? [AXUIElement] else{return nil}
        return windows.first{w in
            let value=read(w,kAXDocumentAttribute)
            if let url=value as? URL{return url.standardizedFileURL.path==document.standardizedFileURL.path}
            guard let s=value as? String,let url=URL(string:s),url.isFileURL else{return false}
            return url.standardizedFileURL.path==document.standardizedFileURL.path
        }
    }
    func place()async{
        guard Self.idle,let ax=owned(),let pid,let document else{return}
        var point=CGPoint(x:81,y:97),size=CGSize(width:678,height:676)
        if let value=AXValueCreate(.cgSize,&size){_=AXUIElementSetAttributeValue(ax,kAXSizeAttribute as CFString,value)}
        if let value=AXValueCreate(.cgPoint,&point){_=AXUIElementSetAttributeValue(ax,kAXPositionAttribute as CFString,value)}
        for _ in 0..<25{
            try? await Task.sleep(for:.milliseconds(70))
            guard Self.idle,owned() != nil else{return}
            guard let windows=try? await SCShareableContent.current.windows else{continue}
            let own=windows.filter{$0.owningApplication?.processID==pid && $0.windowLayer==0 && $0.isOnScreen &&
                ($0.title ?? "").localizedCaseInsensitiveContains(document.deletingPathExtension().lastPathComponent)}
            if own.count==1,let w=own.first{
                window=w
                try? await positioned?(w)
                return
            }
        }
    }
    func close()async->Bool{
        guard pid != nil else{return true}
        if !Self.idle{return false}
        guard let ax=owned() else{return false}
        var button:CFTypeRef?
        guard AXUIElementCopyAttributeValue(ax,kAXCloseButtonAttribute as CFString,&button) == .success,let button,
             CFGetTypeID(button)==AXUIElementGetTypeID(),Self.idle else{return false}
        guard AXUIElementPerformAction(button as! AXUIElement,kAXPressAction as CFString) == .success else{return false}
        for _ in 0..<25{
            try? await Task.sleep(for:.milliseconds(60))
            if owned()==nil{return true}
        }
        return false
    }
}
