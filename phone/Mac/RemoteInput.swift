import AppKit
import ApplicationServices

/// Every pointer is normalized to a frame the phone has acknowledged. One
/// window shares only that window's accessibility controls. Never send a
/// global fallback for an unresolved or background control.
@MainActor final class RemoteInput {
    private enum Field{
        case none
        case selected(AXUIElement,pid_t,CGRect)
    }
    var cue:((ActionFocus.Kind,CGPoint,CGRect?,CGRect)->Void)?
    /// A button the phone is holding down on this desktop.
    private enum Grip{
        case none
        case holding(CGPoint,quiet:Task<Void,Never>)
    }
    private var grip=Grip.none
    private var field=Field.none
    private var cursor:CGPoint?
    private var lastPointer:Double=0
    private var lastWheel:Double=0
    static var consoleReady:Bool{
        guard let state=CGSessionCopyCurrentDictionary() as? [String:Any] else{return false}
        return state["kCGSSessionOnConsoleKey"] as? Bool == true && state["CGSSessionScreenIsLocked"] as? Bool != true
    }
    func clear(){release();field = .none;cursor=nil;lastPointer=0}
    @discardableResult private func post(_ events:[PointerPlan.Event],at p:CGPoint)->Bool{
        for next in events{
            guard let event=CGEvent(mouseEventSource:nil,mouseType:next.type,mouseCursorPosition:p,mouseButton:next.button) else{return false}
            event.setIntegerValueField(.mouseEventClickState,value:next.click)
            event.post(tap:.cghidEventTap)
        }
        return true
    }
    /// Keeps the button down while the phone keeps talking. Two quiet seconds
    /// let it go, so a dropped link never leaves this Mac dragging.
    private func hold(at p:CGPoint){
        if case .holding(_,let quiet)=grip{quiet.cancel()}
        grip = .holding(p,quiet:Task{[weak self] in
            try? await Task.sleep(for:.seconds(2))
            if !Task.isCancelled{self?.release()}
        })
    }
    /// Lets go of a held button: the phone lifted, left or went quiet.
    private func release(at p:CGPoint?=nil){
        guard case .holding(let last,let quiet)=grip else{return}
        grip = .none;quiet.cancel()
        post(PointerPlan.events(.init(x:0,y:0,count:1,frame:0,act:.up)),at:p ?? last)
    }
    private func place(_ spot:RemotePoint,in frame:CGRect)->CGPoint{
        .init(x:frame.minX+min(spot.x*frame.width,frame.width-1),
              y:frame.minY+min(spot.y*frame.height,frame.height-1))
    }
    private func showMenu(from start:AXUIElement,at p:CGPoint,frame:CGRect)->String{
        var e=start
        for _ in 0..<4{
            var names:CFArray?
            if AXUIElementCopyActionNames(e,&names) == .success,(names as? [String])?.contains(kAXShowMenuAction)==true{
                guard Self.consoleReady,AXUIElementPerformAction(e,kAXShowMenuAction as CFString) == .success else{break}
                cue?(.click,p,rect(e),frame)
                return "Menu opened"
            }
            guard let next=element(e,kAXParentAttribute) else{break}
            e=next
        }
        return "No menu there."
    }
    private func get(_ e:AXUIElement,_ key:String)->AnyObject?{
        var value:CFTypeRef?
        guard AXUIElementCopyAttributeValue(e,key as CFString,&value) == .success else{return nil}
        return value
    }
    private func element(_ e:AXUIElement,_ key:String)->AXUIElement?{
        guard let value=get(e,key),CFGetTypeID(value)==AXUIElementGetTypeID() else{return nil}
        return (value as! AXUIElement)
    }
    private func rect(_ e:AXUIElement)->CGRect?{
        guard let p=get(e,kAXPositionAttribute),let s=get(e,kAXSizeAttribute),
              CFGetTypeID(p)==AXValueGetTypeID(),CFGetTypeID(s)==AXValueGetTypeID() else{return nil}
        var point=CGPoint.zero,size=CGSize.zero
        guard AXValueGetValue(p as! AXValue,.cgPoint,&point),AXValueGetValue(s as! AXValue,.cgSize,&size) else{return nil}
        return .init(origin:point,size:size)
    }
    private func same(_ a:CGRect,_ b:CGRect)->Bool{
        abs(a.minX-b.minX)<2 && abs(a.minY-b.minY)<2 && abs(a.width-b.width)<2 && abs(a.height-b.height)<2
    }
    private func bounds(_ feed:MacStream)->CGRect?{
        guard AXIsProcessTrusted() else{return nil}
        return visibleBounds(feed)
    }
    func visibleBounds(_ feed:MacStream)->CGRect?{
        guard feed.isActive,Self.consoleReady else{return nil}
        switch feed.screen{
        case .display(let id):
            let whole=CGDisplayBounds(id)
            guard CGDisplayIsActive(id) != 0,feed.zoomed ? whole.contains(feed.bounds):same(whole,feed.bounds) else{return nil}
            return feed.bounds
        case .window(let id,let pid):
            guard let first=(CGWindowListCopyWindowInfo([.optionIncludingWindow],id) as? [[String:Any]])?.first,
                  first[kCGWindowOwnerPID as String] as? Int32==pid,
                  first[kCGWindowIsOnscreen as String] as? Bool==true,
                  let raw=first[kCGWindowBounds as String] as? NSDictionary,
                  let actual=CGRect(dictionaryRepresentation:raw),
                  abs(actual.width-feed.bounds.width)<2,abs(actual.height-feed.bounds.height)<2 else{return nil}
            return actual
        }
    }
    // Floating panels and background windows can reject a global hit test.
    // Resolve only a single matching AX window and walk its local control tree.
    private func hit(_ app:AXUIElement,at p:CGPoint,frame:CGRect)->AXUIElement?{
        guard let list=get(app,kAXWindowsAttribute) as? [AXUIElement] else{return nil}
        let windows=list.filter{item in rect(item).map{same($0,frame)}==true}
        guard windows.count==1,let window=windows.first else{return nil}
        var target:AXUIElement?
        if AXUIElementCopyElementAtPosition(app,Float(p.x),Float(p.y),&target) == .success,
           let target,let parent=element(target,kAXWindowAttribute),CFEqual(parent,window),
           let role=get(target,kAXRoleAttribute) as? String,role != kAXWindowRole,role != kAXGroupRole{return target}
        var budget=125
        let until=ProcessInfo.processInfo.systemUptime+0.105
        func visit(_ node:AXUIElement,_ depth:Int)->AXUIElement?{
            guard depth<9,budget>0,ProcessInfo.processInfo.systemUptime<until else{return nil}
            budget-=1
            guard let box=rect(node),box.contains(p) else{return nil}
            if let children=get(node,kAXChildrenAttribute) as? [AXUIElement]{
                for child in children.prefix(125).reversed(){
                    if let found=visit(child,depth+1){return found}
                }
            }
            guard depth>0,let role=get(node,kAXRoleAttribute) as? String,
                  [kAXTextFieldRole,kAXTextAreaRole,kAXComboBoxRole,kAXCheckBoxRole,kAXButtonRole,kAXRadioButtonRole,"AXLink",kAXMenuButtonRole,kAXPopUpButtonRole,kAXScrollAreaRole].contains(role) else{return nil}
            return node
        }
        return visit(window,0)
    }
    /// What to tell the phone, or nil when there is nothing to say yet.
    func point(_ spot:RemotePoint,in stream:MacStream)->String?{
        field = .none
        // A drag under way only needs the same view: the picture moves with it.
        if spot.act == .drag || spot.act == .up{
            guard spot.valid,case .holding=grip else{return nil}
            guard let frame=bounds(stream) else{release();return "View changed. Drag again."}
            let p=place(spot,in:frame)
            cursor=p;lastPointer=ProcessInfo.processInfo.systemUptime
            if spot.act == .up{release(at:p);cue?(.drag,p,nil,frame);return "Dragged"}
            post(PointerPlan.events(spot),at:p);hold(at:p)
            return nil
        }
        release()
        guard spot.valid,stream.recent(spot.frame),let frame=bounds(stream) else{return "View changed. Tap again."}
        let p=place(spot,in:frame)
        let now=ProcessInfo.processInfo.systemUptime
        guard spot.act == .second || now-lastPointer>0.045 else{return "Tap again."}
        lastPointer=now;cursor=p
        switch stream.screen{
        case .display:
            guard Self.consoleReady,post(PointerPlan.events(spot),at:p) else{return "Can’t click here."}
            if spot.act == .down{hold(at:p);return nil}
            cue?(.click,p,nil,frame)
            return spot.act == .menu ? "Right click sent":"Click sent"
        case .window(_,let pid):
            guard spot.act != .down else{return "Share the whole screen to drag."}
            let app=AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(app,0.15)
            guard var e=hit(app,at:p,frame:frame) else{return "Can’t reach that control."}
            if spot.act == .menu{return showMenu(from:e,at:p,frame:frame)}
            for _ in 0..<4{
                guard let role=get(e,kAXRoleAttribute) as? String,role != kAXWindowRole,rect(e)?.contains(p)==true else{break}
                if [kAXTextFieldRole,kAXTextAreaRole,kAXComboBoxRole].contains(role){
                    guard get(e,kAXSubroleAttribute) as? String != kAXSecureTextFieldSubrole else{return "Private field"}
                    field = .selected(e,pid,frame)
                    cue?(.click,p,rect(e),frame)
                    return "Field selected. Use the keyboard to type."
                }
                if [kAXCheckBoxRole,kAXButtonRole,kAXRadioButtonRole,"AXLink",kAXMenuButtonRole,kAXPopUpButtonRole].contains(role){
                    let was=get(e,kAXValueAttribute) as? NSNumber
                    let target=rect(e)
                    guard Self.consoleReady,AXUIElementPerformAction(e,kAXPressAction as CFString) == .success else{return "Control didn’t respond."}
                    cue?(.click,p,target,frame)
                    if role==kAXCheckBoxRole,let new=get(e,kAXValueAttribute) as? NSNumber,let was,new != was{return new.boolValue ? "Checked":"Unchecked"}
                    return "Press sent"
                }
                guard let next=element(e,kAXParentAttribute) else{break}
                e=next
            }
            return "Use desktop sharing for this control."
        }
    }
    private func editable(_ feed:MacStream,_ frame:CGRect)->AXUIElement?{
        switch feed.screen{
        case .window(_,let pid):
            guard case .selected(let e,let owner,let old)=field,pid==owner,same(old,frame),
                  let win=element(e,kAXWindowAttribute),let r=rect(win),same(r,frame) else{return nil}
            return e
        case .display:
            guard let p=cursor,ProcessInfo.processInfo.systemUptime-lastPointer<=90,let pid=NSWorkspace.shared.frontmostApplication?.processIdentifier else{return nil}
            let app=AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(app,0.15)
            guard let e=element(app,kAXFocusedUIElementAttribute),
                  get(e,kAXFocusedAttribute) as? Bool==true,rect(e)?.contains(p)==true else{return nil}
            return e
        }
    }
    func insert(_ text:String,in feed:MacStream)->String{
        guard !text.isEmpty,text.utf8.count<=4000,!text.contains("\0"),let frame=bounds(feed),
              let e=editable(feed,frame),
              let role=get(e,kAXRoleAttribute) as? String,[kAXTextFieldRole,kAXTextAreaRole,kAXComboBoxRole].contains(role),
              get(e,kAXSubroleAttribute) as? String != kAXSecureTextFieldSubrole,
              let original=get(e,kAXValueAttribute) as? String,original.utf8.count<=65536 else{return "Tap an editable field first."}
        let value=original+text
        guard Self.consoleReady,AXUIElementSetAttributeValue(e,kAXValueAttribute as CFString,value as CFString) == .success,
              get(e,kAXValueAttribute) as? String==value else{return "Text wasn’t verified. Check the field."}
        if let box=rect(e),box.intersects(frame){
            var range=CFRange(location:max(0,value.utf16.count-1),length:1)
            var response:CFTypeRef?
            if let encoded=AXValueCreate(.cfRange,&range),
               AXUIElementCopyParameterizedAttributeValue(e,kAXBoundsForRangeParameterizedAttribute as CFString,encoded,&response) == .success,
               let response,CFGetTypeID(response)==AXValueGetTypeID() {
                var glyph=CGRect.zero
                if AXValueGetValue(response as! AXValue,.cgRect,&glyph),glyph.intersects(box),glyph.height>2{
                    let context=glyph.insetBy(dx:-min(112,frame.width*0.16),dy:-12).intersection(box)
                    cue?(.typing,CGPoint(x:glyph.midX,y:glyph.midY),context,frame)
                    return "Text verified"
                }
            }
            cue?(.typing,CGPoint(x:box.midX,y:box.midY),box,frame)
        }
        return "Text verified"
    }
    func scroll(_ amount:Int,in feed:MacStream)->Bool{
        let now=ProcessInfo.processInfo.systemUptime
        guard now-lastWheel>0.015,amount != 0,(-16...16).contains(amount),let frame=bounds(feed) else{return false}
        lastWheel=now
        switch feed.screen{
        case .window(_,let pid):
            let app=AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(app,0.15)
            let p=cursor ?? CGPoint(x:frame.midX,y:frame.midY)
            guard var e=hit(app,at:p,frame:frame) else{return false}
            for _ in 0..<8{
                if let bar=element(e,kAXVerticalScrollBarAttribute),let value=get(bar,kAXValueAttribute) as? Double{
                    let next=max(0,min(1,value-Double(amount)*0.025))
                    return next != value && Self.consoleReady && AXUIElementSetAttributeValue(bar,kAXValueAttribute as CFString,next as CFNumber) == .success
                }
                guard let next=element(e,kAXParentAttribute) else{break}
                e=next
            }
        case .display:
            let p=cursor ?? CGPoint(x:frame.midX,y:frame.midY)
            guard let ev=CGEvent(scrollWheelEvent2Source:nil,units:.pixel,wheelCount:1,wheel1:Int32(amount*13),wheel2:0,wheel3:0) else{return false}
            ev.location=p;ev.post(tap:.cghidEventTap);return true
        }
        return false
    }
}
