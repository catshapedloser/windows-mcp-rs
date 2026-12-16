import AppKit

/// A guide tied to a real control must disappear when its position is
/// reused for another action. Never inspect an unrelated application or
/// read a field value. Hit testing runs off the animation thread.
struct ControlAnchor:Sendable {
    let id:UUID
    let pid:pid_t
    let frame:CGRect
    let role:String
    let name:String

    private static func attribute(_ item:AXUIElement,_ key:String)->AnyObject? {
        var value:CFTypeRef?
        guard AXUIElementCopyAttributeValue(item,key as CFString,&value) == .success else{return nil}
        return value
    }
    private static func parent(_ item:AXUIElement)->AXUIElement?{
        guard let v=attribute(item,kAXParentAttribute),CFGetTypeID(v)==AXUIElementGetTypeID() else{return nil}
        return (v as! AXUIElement)
    }
    func stillVisible()->Bool{
        guard pid>0,AXIsProcessTrusted() else{return false}
        let owner=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(owner,0.045)
        var hit:AXUIElement?
        guard AXUIElementCopyElementAtPosition(owner,Float(frame.midX),Float(frame.midY),&hit) == .success else{return false}
        for _ in 0..<5 {
            guard let item=hit else{return false}
            var actual:pid_t=0
            guard AXUIElementGetPid(item,&actual) == .success,actual==pid else{return false}
            AXUIElementSetMessagingTimeout(item,0.045)
            let kind=Self.attribute(item,kAXRoleAttribute) as? String
            guard kind != kAXWindowRole && kind != kAXApplicationRole else{return false}
            if kind==role{
                if Self.attribute(item,kAXEnabledAttribute) as? Bool==false{return false}
                for key in [kAXDescriptionAttribute,kAXTitleAttribute,kAXPlaceholderValueAttribute]{
                    if let text=Self.attribute(item,key) as? String,!text.isEmpty {
                        return text.split(whereSeparator:\.isWhitespace).joined(separator:" ")==name
                    }
                }
                return false
            }
            hit=Self.parent(item)
        }
        return false
    }
}
