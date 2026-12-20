import SwiftUI
import WatchConnectivity

/// The wrist end of Pilot: say what you want, see what the agent is doing, stop it.
/// Everything goes through the iPhone; the watch decides nothing.
@main struct PilotWatchApp: App {
    @StateObject private var link = PhoneLink()
    var body: some Scene { WindowGroup { Wrist(link: link) } }
}

struct Wrist: View {
    @ObservedObject var link: PhoneLink

    var body: some View {
        ScrollView {
            VStack(spacing: 10) {
                Text(link.title).font(.headline).multilineTextAlignment(.center)
                if !link.line.isEmpty {
                    Text(link.line).font(.footnote).foregroundStyle(.secondary).multilineTextAlignment(.center)
                }
                TextFieldLink(prompt: Text("What should it do?")) {
                    Label("Talk", systemImage: "mic.fill").frame(maxWidth: .infinity)
                } onSubmit: { link.say($0) }
                    .buttonStyle(.borderedProminent)
                    .tint(.blue)
                if link.counting {
                    Button("Wait") { link.say("wait") }
                }
                if link.stopped || link.paused {
                    Button("Resume") { link.resume() }
                    if link.canUndo {
                        Button("Undo") { link.undo() }
                    }
                } else {
                    Button("Stop", role: .destructive) { link.stop() }
                }
            }
        }
    }
}

@MainActor final class PhoneLink: NSObject, ObservableObject, WCSessionDelegate {
    @Published private(set) var title = "Pilot"
    @Published private(set) var line = ""
    @Published private(set) var counting = false
    @Published private(set) var canUndo = false

    var stopped: Bool { title == "Stopped" }
    var paused: Bool { title == "Paused" }

    override init() {
        super.init()
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func say(_ words: String) { send(["say": words]) }
    func stop() { send(["stop": true]) }
    func resume() { send(["resume": true]) }
    func undo() { send(["undo": true]) }

    private func send(_ message: [String: Any]) {
        guard WCSession.default.isReachable else { line = "Open Pilot Remote on your iPhone"; return }
        WCSession.default.sendMessage(message) { reply in
            let note = reply["note"] as? String ?? ""
            let phase = reply["phase"] as? String
            Task { @MainActor in
                if let phase { self.take(phase: phase, words: note) } else { self.line = note }
            }
        } errorHandler: { error in
            let why = error.localizedDescription
            Task { @MainActor in self.line = why }
        }
    }

    private func take(phase: String, words: String, undo: Bool = false) {
        counting = phase == "holding"
        canUndo = undo
        title = ["ready": "Ready", "working": "Working", "holding": "About to do it", "paused": "Paused", "stopped": "Stopped"][phase] ?? "Pilot"
        line = words
    }

    nonisolated func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {}

    nonisolated func session(_ session: WCSession, didReceiveApplicationContext context: [String: Any]) {
        let phase = context["phase"] as? String ?? "", words = context["line"] as? String ?? ""
        let undo = context["can_undo"] as? Bool ?? false
        Task { @MainActor in self.take(phase: phase, words: words, undo: undo) }
    }
}
