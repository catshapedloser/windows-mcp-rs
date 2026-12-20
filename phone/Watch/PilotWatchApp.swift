import SwiftUI
import WatchConnectivity

/// Pip Liquid Glass trans palette on Apple Watch: sky, lilac, petal, paper, muted.
private enum WristTone {
    static let paper = Color(red: 0.059, green: 0.062, blue: 0.102)
    static let sky = Color(red: 0.47, green: 0.84, blue: 1.0)
    static let lilac = Color(red: 0.75, green: 0.68, blue: 1.0)
    static let petal = Color(red: 1.0, green: 0.66, blue: 0.81)
    static let muted = Color(red: 0.72, green: 0.73, blue: 0.82)
}

/// The wrist end of Pilot (`UF-09` + `UF-17`): say what you want, see live goal/fleet/shield
/// progress, pause/resume/undo/confirm countdowns, or pierce Stop in 0 ms.
@main struct PilotWatchApp: App {
    @StateObject private var link = PhoneLink()
    var body: some Scene { WindowGroup { Wrist(link: link) } }
}

struct Wrist: View {
    @ObservedObject var link: PhoneLink

    var body: some View {
        ScrollView {
            VStack(spacing: 8) {
                Text(link.headerTitle)
                    .font(.headline)
                    .foregroundStyle(link.stopped || link.paused ? WristTone.petal : Color.white)
                    .multilineTextAlignment(.center)
                if !link.line.isEmpty {
                    Text(link.line)
                        .font(.footnote)
                        .foregroundStyle(WristTone.muted)
                        .multilineTextAlignment(.center)
                        .lineLimit(3)
                }
                if let badges = link.statusBadges {
                    Text(badges)
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .foregroundStyle(link.fleetWarn > 0 || link.privacyRedactions > 0 || !link.focusShieldBadge.isEmpty ? WristTone.lilac : WristTone.sky)
                        .multilineTextAlignment(.center)
                }
                if !link.autopsyHeadline.isEmpty {
                    Text(link.autopsyHeadline)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(link.autopsyAccent == "pilotRose" ? WristTone.petal : WristTone.lilac)
                        .multilineTextAlignment(.center)
                        .lineLimit(3)
                }
                TextFieldLink(prompt: Text("What should it do?")) {
                    Label("Talk", systemImage: "mic.fill").frame(maxWidth: .infinity)
                } onSubmit: { link.say($0) }
                    .buttonStyle(.borderedProminent)
                    .tint(WristTone.sky)
                    .foregroundStyle(WristTone.paper)

                TextFieldLink(prompt: Text("Start a Mac goal")) {
                    Label("Start Goal", systemImage: "flag.checkered").frame(maxWidth: .infinity)
                } onSubmit: { link.launchGoal($0) }
                    .buttonStyle(.bordered)
                    .tint(WristTone.lilac)

                if link.counting {
                    HStack(spacing: 6) {
                        Button("Go") { link.confirmCountdown() }
                            .buttonStyle(.borderedProminent)
                            .tint(WristTone.sky)
                            .foregroundStyle(WristTone.paper)
                        Button("Wait") { link.pause() }
                            .buttonStyle(.bordered)
                            .tint(WristTone.lilac)
                    }
                }
                if link.stopped || link.paused {
                    Button("Resume") { link.resume() }
                        .buttonStyle(.borderedProminent)
                        .tint(WristTone.sky)
                        .foregroundStyle(WristTone.paper)
                    if link.canUndo {
                        Button("Undo") { link.undo() }
                            .buttonStyle(.bordered)
                            .tint(WristTone.lilac)
                    }
                } else {
                    if link.working {
                        Button("Pause") { link.pause() }
                            .buttonStyle(.bordered)
                            .tint(WristTone.lilac)
                    }
                    if link.canUndo {
                        Button("Undo") { link.undo() }
                            .buttonStyle(.bordered)
                            .tint(WristTone.lilac)
                    }
                    Button("Stop") { link.stop() }
                        .buttonStyle(.borderedProminent)
                        .tint(WristTone.petal)
                        .foregroundStyle(WristTone.paper)
                }
            }
            .padding(.horizontal, 4)
        }
    }
}

@MainActor final class PhoneLink: NSObject, ObservableObject, WCSessionDelegate {
    @Published private(set) var title = "Pilot"
    @Published private(set) var line = ""
    @Published private(set) var source = ""
    @Published private(set) var step = 0
    @Published private(set) var total = 0
    @Published private(set) var fleetOk = 0
    @Published private(set) var fleetWarn = 0
    @Published private(set) var privacyRedactions = 0
    @Published private(set) var activeHoldID: UInt64 = 0
    @Published private(set) var counting = false
    @Published private(set) var working = false
    @Published private(set) var canUndo = false
    @Published private(set) var autopsyHeadline = ""
    @Published private(set) var autopsyAccent = "pilotViolet"
    @Published private(set) var focusShieldBadge = ""

    var stopped: Bool { title == "Stopped" }
    var paused: Bool { title == "Paused" }

    var headerTitle: String {
        if working && total > 0 {
            return source.isEmpty ? "Step \(step)/\(total)" : "\(source) \(step)/\(total)"
        }
        return source.isEmpty ? title : "\(source): \(title)"
    }

    var statusBadges: String? {
        var parts: [String] = []
        if !focusShieldBadge.isEmpty { parts.append(focusShieldBadge) }
        if privacyRedactions > 0 { parts.append("Shield \(privacyRedactions)") }
        if fleetOk + fleetWarn > 0 {
            parts.append(fleetWarn > 0 ? "\(fleetOk) ok | \(fleetWarn) warn" : "\(fleetOk) ok")
        }
        return parts.isEmpty ? nil : parts.joined(separator: "  ")
    }

    override init() {
        super.init()
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func say(_ words: String) { send(["say": words]) }
    func launchGoal(_ transcript: String) { send(["launch_goal": transcript]) }
    func stop() { send(["stop": true]) }
    func pause() { send(["pause": true]) }
    func resume() { send(["resume": true]) }
    func undo() { send(["undo": true]) }
    func confirmCountdown() { send(["confirm": NSNumber(value: activeHoldID)]) }

    private func send(_ message: [String: Any]) {
        guard WCSession.default.isReachable else { line = "Open Pilot Remote on your iPhone"; return }
        WCSession.default.sendMessage(message) { reply in
            let note = reply["note"] as? String ?? ""
            let phase = reply["phase"] as? String
            Task { @MainActor in
                if let phase {
                    self.take(phase: phase, words: note, undo: self.canUndo)
                } else if !note.isEmpty {
                    self.line = note
                }
            }
        } errorHandler: { error in
            let why = error.localizedDescription
            Task { @MainActor in self.line = why }
        }
    }

    private func take(
        phase: String,
        words: String,
        undo: Bool = false,
        source: String? = nil,
        step: Int? = nil,
        total: Int? = nil,
        fleetOk: Int? = nil,
        fleetWarn: Int? = nil,
        shield: Int? = nil,
        holdID: UInt64? = nil,
        autopsyHeadline: String? = nil,
        autopsyAccent: String? = nil,
        focusShieldBadge: String? = nil
    ) {
        counting = phase == "holding"
        working = phase == "working"
        canUndo = undo
        if let source { self.source = source }
        if let step { self.step = step }
        if let total { self.total = total }
        if let fleetOk { self.fleetOk = fleetOk }
        if let fleetWarn { self.fleetWarn = fleetWarn }
        if let shield { self.privacyRedactions = shield }
        if let holdID { self.activeHoldID = holdID }
        if let autopsyHeadline { self.autopsyHeadline = autopsyHeadline }
        if let autopsyAccent { self.autopsyAccent = autopsyAccent }
        if let focusShieldBadge { self.focusShieldBadge = focusShieldBadge }
        title = ["ready": "Ready", "working": "Working", "holding": "About to do it", "paused": "Paused", "stopped": "Stopped"][phase] ?? "Pilot"
        line = words
    }

    nonisolated func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {}

    nonisolated func session(_ session: WCSession, didReceiveApplicationContext context: [String: Any]) {
        let phase = context["phase"] as? String ?? ""
        let pauseReason = context["pause_reason"] as? String ?? ""
        let rawLine = context["line"] as? String ?? ""
        let words = !pauseReason.isEmpty && phase == "paused" ? pauseReason : rawLine
        let undo = context["can_undo"] as? Bool ?? false
        let src = context["source"] as? String ?? ""
        let step = context["step"] as? Int ?? 0
        let total = context["total"] as? Int ?? 0
        let ok = context["fleet_ok"] as? Int ?? 0
        let warn = context["fleet_warn"] as? Int ?? 0
        let shield = context["privacy_redactions"] as? Int ?? 0
        let holdRaw = (context["hold_id"] as? NSNumber)?.int64Value ?? 0
        let holdID = holdRaw > 0 ? UInt64(bitPattern: holdRaw) : 0
        let autopsyHeadline = context["autopsy_headline"] as? String ?? ""
        let autopsyAccent = context["autopsy_accent"] as? String ?? "pilotViolet"
        let focusShieldBadge = context["focus_shield_badge"] as? String ?? ""
        Task { @MainActor in
            self.take(
                phase: phase,
                words: words,
                undo: undo,
                source: src,
                step: step,
                total: total,
                fleetOk: ok,
                fleetWarn: warn,
                shield: shield,
                holdID: holdID,
                autopsyHeadline: autopsyHeadline,
                autopsyAccent: autopsyAccent,
                focusShieldBadge: focusShieldBadge
            )
        }
    }
}
