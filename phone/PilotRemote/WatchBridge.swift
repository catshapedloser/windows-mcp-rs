import Foundation
import WatchConnectivity

/// The iPhone end of the Apple Watch app (`UF-09` + `UF-17`).
/// Mirrors live state from both local `PilotHands` and Mac `RemoteSession`, and routes
/// wrist actions (`stop`, `pause`, `resume`, `undo`, `confirm`, `say`) immediately to the active target.
final class WatchBridge: NSObject, WCSessionDelegate {
    private var macHeard = Date.distantPast
    private var localHandsActive = false
    private var remoteSession: RemoteSession?

    override init() {
        super.init()
        guard WCSession.isSupported() else { return }
        NotificationCenter.default.addObserver(forName: .handsVoice, object: nil, queue: .main) { [weak self] _ in
            self?.macHeard = Date()
        }
        NotificationCenter.default.addObserver(forName: .handsSays, object: nil, queue: .main) { [weak self] note in
            guard let self else { return }
            let phase = note.userInfo?["phase"] as? String ?? ""
            self.localHandsActive = !phase.isEmpty && phase != "gone"
            self.pushContext(note.userInfo ?? [:])
        }
        NotificationCenter.default.addObserver(forName: .remoteMirror, object: nil, queue: .main) { [weak self] note in
            guard let self, !self.localHandsActive else { return }
            self.pushContext(note.userInfo ?? [:])
        }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    @MainActor func attach(_ session: RemoteSession) {
        remoteSession = session
    }

    private func pushContext(_ info: [AnyHashable: Any]) {
        guard WCSession.default.activationState == .activated, WCSession.default.isWatchAppInstalled else { return }
        var ctx: [String: Any] = [
            "phase": info["phase"] as? String ?? "",
            "line": info["line"] as? String ?? "",
            "can_undo": info["can_undo"] as? Bool ?? false,
        ]
        if let src = info["source"] as? String, !src.isEmpty { ctx["source"] = src }
        if let step = info["step"] as? Int { ctx["step"] = step }
        if let total = info["total"] as? Int { ctx["total"] = total }
        if let pause = info["pause_reason"] as? String, !pause.isEmpty { ctx["pause_reason"] = pause }
        if let ok = info["fleet_ok"] as? Int { ctx["fleet_ok"] = ok }
        if let warn = info["fleet_warn"] as? Int { ctx["fleet_warn"] = warn }
        if let shield = info["privacy_redactions"] as? Int { ctx["privacy_redactions"] = shield }
        if let holdID = info["hold_id"] as? UInt64 { ctx["hold_id"] = Int64(bitPattern: holdID) }
        if let autopsy = info["autopsy_headline"] as? String, !autopsy.isEmpty { ctx["autopsy_headline"] = autopsy }
        if let accent = info["autopsy_accent"] as? String, !accent.isEmpty { ctx["autopsy_accent"] = accent }
        if let shieldBadge = info["focus_shield_badge"] as? String, !shieldBadge.isEmpty { ctx["focus_shield_badge"] = shieldBadge }
        try? WCSession.default.updateApplicationContext(ctx)
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any], replyHandler: @escaping ([String: Any]) -> Void) {
        DispatchQueue.main.async {
            if message["stop"] != nil {
                NotificationCenter.default.post(name: .handsStop, object: nil)
                Task { @MainActor in self.remoteSession?.stop() }
                replyHandler(["phase": "stopped", "note": "Stopped"])
            } else if message["pause"] != nil {
                NotificationCenter.default.post(name: .handsPause, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.pause) }
                replyHandler(["phase": "paused", "note": "Paused"])
            } else if message["resume"] != nil {
                NotificationCenter.default.post(name: .handsResume, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.resume) }
                replyHandler(["phase": "ready", "note": "Resumed"])
            } else if message["undo"] != nil {
                NotificationCenter.default.post(name: .handsUndo, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.undo) }
                replyHandler(["note": "Undo requested"])
            } else if let rawHold = message["confirm"] as? NSNumber {
                let holdID = rawHold.uint64Value
                NotificationCenter.default.post(name: .handsAnswer, object: nil, userInfo: ["go": true, "hold_id": holdID])
                Task { @MainActor in self.remoteSession?.confirmActiveCountdown(holdID: holdID > 0 ? holdID : nil) }
                replyHandler(["phase": "working", "note": "Confirmed"])
            } else if let goalText = message["launch_goal"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        let launched = remote.launchMacGoal(goalText, origin: .appleWatch)
                        replyHandler(launched
                            ? ["phase": "working", "note": "Mac goal started"]
                            : ["note": "Say a full goal to start"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let words = message["say"] as? String {
                let localListening = -self.macHeard.timeIntervalSinceNow < 4
                if self.localHandsActive || localListening {
                    NotificationCenter.default.post(name: .handsHeard, object: nil, userInfo: [
                        "id": Int(Date().timeIntervalSince1970), "text": words, "final": true,
                    ])
                    replyHandler(["note": "Sent to phone"])
                } else {
                    Task { @MainActor in
                        if let remote = self.remoteSession, remote.online {
                            remote.sendQuickCommand(.quickSteer(words))
                            replyHandler(["note": "Sent to Mac"])
                        } else {
                            replyHandler(["note": "Open Pilot Remote on your iPhone"])
                        }
                    }
                }
            }
        }
    }

    func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {}
    func sessionDidBecomeInactive(_ session: WCSession) {}
    func sessionDidDeactivate(_ session: WCSession) { session.activate() }
}
