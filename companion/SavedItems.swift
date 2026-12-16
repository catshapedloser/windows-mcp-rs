import AppKit
import ApplicationServices

/// Only the Rust owner of the saved list may request navigation or a bookmark.
/// The Mac confirms the tab by its address, never its title or page content.
@MainActor final class SavedItems {
    private var job:Task<Void,Never>?
    func cancel(){job?.cancel();job=nil}

    private func display(_ title:String,_ text:String,_ app:Controller){
        app.writing.detach()
        app.showDraft(title,"Saved in Pilot",text,final:false,revise:false)
        app.update(title,"Saved items")
        app.pill.react(.following)
        app.idle()
    }
    func sync(_ app:Controller,explicit:Bool) {
        let linked=app.peers.filter{$0.state == .online}
        if explicit && linked.isEmpty{
            display("No Mac connected","Connect a Mac in Devices. Only items saved across devices will sync.",app)
        }
        for link in linked {
            app.wire.send(["kind":"saved_sync","peer":link.peer.id,"explicit":explicit])
        }
    }
    func receive(_ v:[String:Any],_ app:Controller)->Bool {
        switch v["phase"] as? String{
        case "saved_item":
            guard let title=v["title"] as? String,let body=v["body"] as? String else{return true}
            display(title,body,app)
            if v["sync"] as? Bool == true{sync(app,explicit:false)}
        case "sync_places":sync(app,explicit:true)
        case "open_place":
            cancel()
            guard let line=v["url"] as? String,let url=BrowserAddress.valid(line),let name=v["title"] as? String else{return true}
            guard app.workSession.phase.available else{
                display("Mac locked","Ask to open \(name) once this Mac is unlocked.",app);return true
            }
            app.update("Opening",name)
            app.pill.react(.following)
            job=Task{[weak app, weak self] in
                guard let app else{return}
                let result=await DocumentViewer.show(url,in:.browser,app:app)
                guard !Task.isCancelled,!app.pill.stopped else{return}
                if case .verified(let browser,_)=result{
                    app.phone.answer("Opened \(name) in \(browser).")
                    app.update("Opened \(name)",browser);app.pill.react(.done);app.idle()
                }else{self?.display("Couldn’t confirm \(name)","I couldn’t verify the address in the browser.\n"+line,app)}
            }
        case "capture_place":
            cancel()
            let ws=NSWorkspace.shared
            guard !app.diagnostics.enabled,app.workSession.phase.available,AXIsProcessTrusted(),
                  let label=v["label"] as? String,let front=ws.frontmostApplication,
                  BrowserAddress.browsers.contains(front.bundleIdentifier ?? "") else{
                display("Choose a tab","Keep your browser in front, or say “Remember my ticket board is” and give the address.",app);return true
            }
            let pid=front.processIdentifier
            job=Task{[weak app,weak self] in
                let address=await Task.detached(priority:.userInitiated){BrowserAddress.current(pid)}.value
                guard let app,!Task.isCancelled,!app.pill.stopped,app.workSession.phase.available else{return}
                guard let address,ws.frontmostApplication?.processIdentifier==pid,!front.isTerminated else{
                    self?.display("Tab unchanged","I couldn’t verify a plain https address. Paste the address without tracking details.",app);return
                }
                app.wire.send(["kind":"capture_place","label":label,"url":address.absoluteString,"shared":v["shared"] as? Bool ?? false])
            }
        default:return false
        }
        return true
    }
}

enum BrowserAddress {
    static let browsers:Set<String>=["com.apple.Safari","com.apple.SafariTechnologyPreview","com.google.Chrome","org.mozilla.firefox","com.microsoft.edgemac","com.brave.Browser","company.thebrowser.Browser"]
    static func valid(_ s:String)->URL?{
        guard s.utf8.count<=800,s.hasPrefix("https://"),!s.contains("@"),!s.contains("\\"),
              let url=URL(string:s),url.scheme=="https",let host=url.host,!host.isEmpty,
              url.user==nil,url.password==nil,url.port==nil,url.query==nil,url.fragment==nil else{return nil}
        return url
    }
    static func matches(_ target:URL,_ other:URL)->Bool{
        guard valid(target.absoluteString) != nil,valid(other.absoluteString) != nil,
              target.host?.lowercased()==other.host?.lowercased() else{return false}
        let a=target.path(percentEncoded:true),b=other.path(percentEncoded:true)
        return (a.isEmpty ? "/":a)==(b.isEmpty ? "/":b)
    }
    static func current(_ pid:pid_t)->URL?{
        let root=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(root,0.09)
        func read(_ key:String,_ e:AXUIElement)->CFTypeRef?{
            var item:CFTypeRef?
            return AXUIElementCopyAttributeValue(e,key as CFString,&item) == .success ? item:nil
        }
        func address(_ item:CFTypeRef?)->URL?{
            if let url=item as? URL{return valid(url.absoluteString)}
            if let s=item as? String{return valid(s)}
            return nil
        }
        guard let w=read(kAXFocusedWindowAttribute,root),CFGetTypeID(w)==AXUIElementGetTypeID() else{return nil}
        let window=w as! AXUIElement
        let name=(read(kAXTitleAttribute,window) as? String ?? "").lowercased()
        guard !["incognito","private browsing","private window","inprivate"].contains(where:name.contains) else{return nil}
        let start=CACurrentMediaTime()
        func extract()->URL?{
            if let doc=read(kAXDocumentAttribute,window){return address(doc)}
            var list=[window],i=0
            while i<min(165,list.count),CACurrentMediaTime()-start<0.32{
                let child=list[i];i+=1
                if read(kAXRoleAttribute,child) as? String=="AXWebArea"{
                    return address(read(kAXURLAttribute,child))
                }
                if let children=read(kAXChildrenAttribute,child) as? [AXUIElement]{list.append(contentsOf:children.prefix(20))}
            }
            return nil
        }
        guard let url=extract(),let focused=read(kAXFocusedWindowAttribute,root),CFEqual(focused,window),
              let again=extract(),matches(url,again) else{return nil}
        return url
    }
}

@MainActor extension Controller {
    @objc func listSavedItems(){instruct("Show my saved places")}
    @objc func showWaiting(){instruct("What am I waiting for?")}
}
