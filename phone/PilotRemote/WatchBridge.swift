import Foundation
import WatchConnectivity

/// The iPhone end of the watch app. Words from the wrist join the same stream as words from this
/// phone's mic, so `hands voice` on the Mac and a countdown's "wait" treat them alike.
final class WatchBridge: NSObject, WCSessionDelegate {
    private var macHeard = Date.distantPast

    override init() {
        super.init()
        guard WCSession.isSupported() else { return }
        NotificationCenter.default.addObserver(forName: .handsVoice, object: nil, queue: .main) { [weak self] _ in self?.macHeard = Date() }
        NotificationCenter.default.addObserver(forName: .handsSays, object: nil, queue: .main) { note in
            guard WCSession.default.activationState == .activated, WCSession.default.isWatchAppInstalled else { return }
            try? WCSession.default.updateApplicationContext([
                "phase": note.userInfo?["phase"] as? String ?? "", "line": note.userInfo?["line"] as? String ?? "",
            ])
        }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any], replyHandler: @escaping ([String: Any]) -> Void) {
        DispatchQueue.main.async {
            if message["stop"] != nil {
                NotificationCenter.default.post(name: .handsStop, object: nil)
                replyHandler(["phase": "stopped", "note": ""])
            } else if message["resume"] != nil {
                NotificationCenter.default.post(name: .handsResume, object: nil)
                replyHandler(["phase": "ready", "note": ""])
            } else if let words = message["say"] as? String {
                NotificationCenter.default.post(name: .handsHeard, object: nil, userInfo: [
                    "id": Int(Date().timeIntervalSince1970), "text": words, "final": true,
                ])
                let listening = -self.macHeard.timeIntervalSinceNow < 4
                replyHandler(["note": listening ? "Sent" : "Nothing is listening. Run hands voice on the Mac."])
            }
        }
    }

    func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {}
    func sessionDidBecomeInactive(_ session: WCSession) {}
    func sessionDidDeactivate(_ session: WCSession) { session.activate() }
}
