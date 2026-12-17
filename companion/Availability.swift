import AppKit

/// OS sleep always wins. The optional lease inhibits automatic system idle
/// sleep only. A lock is not a request to quit background file or browser jobs.
@MainActor final class WorkSession {
    enum Phase: Equatable {
        case checking, ready, locked, away, sleeping
        var available: Bool { self == .ready }
    }

    private(set) var phase = Phase.checking
    private var lease: NSObjectProtocol?
    var hasLease:Bool{lease != nil}
    private var timer: Timer?
    private weak var owner: Controller?
    private weak var awakeItem: NSMenuItem?
    private var observers = [NSObjectProtocol]()

    func install(on app: Controller, menu: NSMenuItem) {
        owner = app
        awakeItem = menu
        menu.toolTip = "Prevents idle sleep for 90 minutes. You can lock or sleep this Mac normally."
        let nc = NSWorkspace.shared.notificationCenter
        func listen(_ name: Notification.Name, _ action: @escaping @MainActor (WorkSession) -> Void) {
            observers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    if let self { action(self) }
                }
            })
        }
        listen(NSWorkspace.willSleepNotification) { s in
            s.transition(.sleeping)
            s.finishLease()
        }
        listen(NSWorkspace.sessionDidResignActiveNotification) { $0.transition(.away) }
        listen(NSWorkspace.sessionDidBecomeActiveNotification) { $0.check() }
        listen(NSWorkspace.didWakeNotification) { $0.check() }
        listen(NSWorkspace.screensDidSleepNotification) { $0.owner?.screens(asleep: true) }
        listen(NSWorkspace.screensDidWakeNotification) { $0.owner?.screens(asleep: false) }
    }
    func close() {
        finishLease()
        let nc = NSWorkspace.shared.notificationCenter
        for observer in observers { nc.removeObserver(observer) }
        observers.removeAll()
        owner = nil
    }
    private func check() {
        transition(.checking)
        owner?.wire.send(["kind":"check_desktop"])
    }
    func receive(_ info: [String:Any]) {
        switch info["console"] as? String {
        case "ready": transition(.ready)
        case "locked": transition(.locked)
        default: transition(.away)
        }
    }

    private func transition(_ new: Phase) {
        let old = phase
        guard new != old else { return }
        phase = new
        guard let app = owner else { return }
        app.displayTitle?.isEnabled = new.available
        app.micTitle?.isEnabled = new.available
        if new.available { app.standByLater() }
        if !new.available {
            app.artStudio.closeForPrivacy()
            app.endOverlaySharing()
            app.phone.desktopUnavailable()
            app.access.dismiss()
            app.endSpeech()
            app.providers.clear()
            if app.feed { app.wire.send(["kind":"observe","on":false]) }
            app.guides.clear()
            app.countdown.hide()
            app.replies.clear(app)
            app.glass.orderOut(nil)
            app.entry.orderOut(nil)
            app.shelf.orderOut(nil)
            app.endAgentReview(allow:false)
            app.activity.pauseForPrivacy()
            app.status?.button?.toolTip = "Pilot is working in the background"
        } else {
            app.status?.button?.toolTip = "CircuitPaw Pilot"
            app.phone.restoreIfNeeded(app)
            if app.companionAttached && app.connected && !app.diagnostics.enabled && !app.agent.connected && app.providers.choice.startup == .automatic {app.enableChat()}
            // Never restart the microphone, a capture, a physical action, or
            // an approval automatically on return.
            if !app.presence.held && old != .checking && !app.agent.active {
                app.update("Ready","Mic off")
                app.idle()
            }
        }
    }

    func toggleLease() {
        if lease != nil { finishLease(); return }
        guard phase.available else { return }
        lease = ProcessInfo.processInfo.beginActivity(options: [.idleSystemSleepDisabled],
            reason: "Finish the current Pilot work while the Mac is locked")
        let end = Date().addingTimeInterval(90 * 60)
        let timer = Timer(fire: end, interval: 0, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.finishLease() }
        }
        self.timer = timer
        RunLoop.main.add(timer,forMode:.common)
        awakeItem?.title = "Keep awake until " + end.formatted(date:.omitted, time:.shortened)
        awakeItem?.state = .on
    }
    func finishLease() {
        timer?.invalidate()
        timer = nil
        if let lease { ProcessInfo.processInfo.endActivity(lease) }
        lease = nil
        awakeItem?.title = "Keep awake for 90 minutes"
        awakeItem?.state = .off
    }
}
