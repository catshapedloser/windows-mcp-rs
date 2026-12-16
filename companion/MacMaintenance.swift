import AppKit
import ApplicationServices
import Darwin

/// A local maintenance request operates on Pilot's own reading cache. It
/// never follows a supplied path or opens a Drive document to test sync.
@MainActor final class MacMaintenance {
    private var job: Task<Void,Never>?
    private(set) var last = ""
    func cancel() {
        job?.cancel()
        job = nil
    }
    func receive(_ packet:[String:Any], _ app:Controller) -> Bool {
        guard packet["phase"] as? String == "mac_maintenance" else { return false }
        let storage = packet["storage"] as? String
        let check = packet["inspect_drive"] as? Bool == true
        let launch = packet["start_drive"] as? Bool == true
        guard storage != nil || check else { return true }
        guard job == nil else {
            app.update("Checking this Mac","The first check is still running")
            return true
        }
        last = ""
        app.update("Checking this Mac",check ? "Google Drive":"Storage")
        app.hud.react(.reading)
        job = Task { [weak self,weak app] in
            guard let self,let app else {return}
            var lines = [String]()
            if check {
                let running = await drive(launch && !app.diagnostics.enabled,app)
                guard !Task.isCancelled, !app.presence.held else {return}
                if let running {
                    let allowUI = app.workSession.phase.available && AXIsProcessTrusted()
                    let report = await DriveHealth.inspect(pid:running.processIdentifier,readStatus:allowUI)
                    if running.isTerminated {lines.append("Google Drive stopped during the check.")}
                    else {lines.append(report)}
                } else {
                    lines.append("Google Drive isn’t running. " + (app.workSession.phase.available ? "Open Drive on this Mac to check its sign in." : "Unlock this Mac to start it."))
                }
            }
            if let storage{lines.append(storage)}
            guard !Task.isCancelled, !app.presence.held else {return}
            let answer = lines.joined(separator:"\n\n")
            last = answer
            app.writing.detach()
            app.showDraft("Mac check","On this Mac",answer,final:false,revise:false)
            app.update("Mac check","Checked locally")
            app.hud.react(.done)
            app.idle()
            job = nil
        }
        return true
    }
    private func drive(_ launch:Bool,_ app:Controller) async -> NSRunningApplication? {
        let id = "com.google.drivefs"
        func running() -> NSRunningApplication? {
            NSRunningApplication.runningApplications(withBundleIdentifier:id).first{!$0.isTerminated && $0.isFinishedLaunching}
        }
        if let open = running(){return open}
        guard launch,app.workSession.phase.available,!app.presence.held,!Task.isCancelled,
              let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier:id),
              Bundle(url:url)?.bundleIdentifier == id else{return nil}
        let config = NSWorkspace.OpenConfiguration()
        config.activates = false
        config.addsToRecentItems = false
        config.promptsUserIfNeeded = false
        _ = try? await NSWorkspace.shared.openApplication(at:url,configuration:config)
        for _ in 0..<45 {
            if let open=running(){return open}
            guard !Task.isCancelled,app.workSession.phase.available,!app.presence.held else{return nil}
            try? await Task.sleep(for:.milliseconds(100))
        }
        return nil
    }
}

enum DriveHealth {
    enum State:String {
        case current="Drive reports that sync is up to date."
        case syncing="Drive reports that it’s syncing now."
        case paused="Drive says syncing is paused."
        case error="Drive reports a sync problem."
        case unknown="I couldn’t confirm sync. Check Sync status in Drive."
        static func match(_ input:String)->Self? {
            switch input.lowercased().trimmingCharacters(in:.whitespacesAndNewlines.union(.punctuationCharacters)){
            case "everything is up to date","all files are up to date","all files are synced","sync is up to date","your files are up to date":return .current
            case "syncing","syncing files","sync in progress":return .syncing
            case "syncing paused","sync is paused","sync paused":return .paused
            case "sync error","sync errors","can’t sync","can't sync","unable to sync","some files failed to sync":return .error
            default:return nil
            }
        }
    }
    static func inspect(pid:pid_t,readStatus:Bool) async -> String {
        let base=FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/CloudStorage",isDirectory:true)
        let entries=(try? FileManager.default.contentsOfDirectory(at:base,includingPropertiesForKeys:nil,options:.skipsHiddenFiles)) ?? []
        let roots=entries.filter { item in
            guard item.lastPathComponent.hasPrefix("GoogleDrive-") else{return false}
            var info=stat()
            return lstat(item.path,&info)==0 && info.st_mode & S_IFMT == S_IFDIR && info.st_uid==getuid()
        }
        let details=roots.isEmpty ? "Google Drive is running.": "Google Drive is running. \(roots.count==1 ? "Its folder is available.":"\(roots.count) Drive folders are available.")"
        let status=readStatus && roots.count==1 ? read(pid):.unknown
        return details+" "+status.rawValue
    }
    /// No menu clicks, logs, window titles or account/file names. A process
    /// and a mounted provider alone never prove that files are up to date.
    private static func read(_ pid:pid_t) -> State {
        let root=AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(root,0.08)
        func get(_ e:AXUIElement,_ key:String) -> AnyObject? {
            var v:CFTypeRef?
            return AXUIElementCopyAttributeValue(e,key as CFString,&v) == .success ? v:nil
        }
        guard let windows=get(root,kAXWindowsAttribute) as? [AXUIElement] else{return .unknown}
        let start=CACurrentMediaTime()
        var replies=Set<State>()
        for window in windows.prefix(3) {
            var queue=[window],i=0
            while i<min(95,queue.count),!Task.isCancelled {
                guard CACurrentMediaTime()-start<0.22 else{return .unknown}
                let element=queue[i];i+=1
                let role=get(element,kAXRoleAttribute) as? String ?? ""
                if role=="AXStaticText" {
                    if let text=get(element,kAXValueAttribute) as? String, let status=State.match(text){replies.insert(status)}
                    continue
                }
                // File lists and editable content do not count as status.
                if ["AXList","AXTable","AXOutline","AXTextArea","AXTextField","AXRow"].contains(role){continue}
                if let children=get(element,kAXChildrenAttribute) as? [AXUIElement]{queue.append(contentsOf:children.prefix(24))}
            }
        }
        return replies.count==1 ? replies.first! : .unknown
    }
}
