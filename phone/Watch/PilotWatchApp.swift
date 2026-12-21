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
    @State private var commitHoldStart: Date? = nil
    @State private var commitApprovedID: String = ""

    var body: some View {
        ScrollView {
            VStack(spacing: 8) {
                if !link.commitGateID.isEmpty && link.commitGateStatus == "pending" {
                    TimelineView(.periodic(from: .now, by: 0.1)) { context in
                        let nowMs = UInt64(max(0, context.date.timeIntervalSince1970 * 1000.0))
                        let active = link.commitGateExpiresMs > 0 && nowMs < link.commitGateExpiresMs
                        let remSec = active ? max(1, Int((link.commitGateExpiresMs - nowMs + 999) / 1000)) : 0
                        let elapsedMs = (active && commitHoldStart != nil)
                            ? max(0, Int(context.date.timeIntervalSince(commitHoldStart!) * 1000.0))
                            : 0
                        let reqMs = max(800, link.commitGateHoldMs)
                        let pct = min(1.0, Double(elapsedMs) / Double(reqMs))

                        VStack(spacing: 4) {
                            Text("Can't undo")
                                .font(.caption2.weight(.bold))
                                .padding(.horizontal, 6).padding(.vertical, 2)
                                .foregroundStyle(WristTone.paper)
                                .background(WristTone.petal, in: Capsule())
                            if !link.commitGateWho.isEmpty {
                                Text(link.commitGateWho)
                                    .font(.caption2.weight(.semibold))
                                    .foregroundStyle(Color.white)
                                    .multilineTextAlignment(.center)
                                    .lineLimit(1)
                            }
                            if !link.commitGateWhat.isEmpty {
                                Text(link.commitGateWhat)
                                    .font(.caption2)
                                    .foregroundStyle(WristTone.muted)
                                    .multilineTextAlignment(.center)
                                    .lineLimit(2)
                            }
                            if active {
                                Text("Cancels in \(remSec)s")
                                    .font(.caption2.monospacedDigit())
                                    .foregroundStyle(WristTone.lilac)
                                ZStack(alignment: .leading) {
                                    Capsule().fill(WristTone.sky.opacity(0.24))
                                    GeometryReader { geo in
                                        Capsule()
                                            .fill(WristTone.sky)
                                            .frame(width: geo.size.width * CGFloat(pct))
                                    }
                                    Text(commitHoldStart == nil ? "Hold to Confirm" : "Holding...")
                                        .font(.caption2.weight(.bold))
                                        .foregroundStyle(pct > 0.45 ? WristTone.paper : WristTone.sky)
                                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                                }
                                .frame(height: 30)
                                .contentShape(Capsule())
                                .gesture(
                                    DragGesture(minimumDistance: 0)
                                        .onChanged { _ in
                                            guard active, commitApprovedID != link.commitGateID else { return }
                                            if commitHoldStart == nil { commitHoldStart = Date() }
                                            let held = Int(Date().timeIntervalSince(commitHoldStart ?? Date()) * 1000.0)
                                            if held >= reqMs {
                                                commitApprovedID = link.commitGateID
                                                commitHoldStart = nil
                                                link.approveCommitGate(heldMs: held)
                                            }
                                        }
                                        .onEnded { _ in
                                            if let start = commitHoldStart {
                                                let held = Int(Date().timeIntervalSince(start) * 1000.0)
                                                commitHoldStart = nil
                                                if held >= reqMs && active && commitApprovedID != link.commitGateID {
                                                    commitApprovedID = link.commitGateID
                                                    link.approveCommitGate(heldMs: held)
                                                }
                                            }
                                        }
                                )
                                .onChange(of: elapsedMs) { _, cur in
                                    guard active, commitHoldStart != nil, commitApprovedID != link.commitGateID else { return }
                                    if cur >= reqMs {
                                        commitApprovedID = link.commitGateID
                                        commitHoldStart = nil
                                        link.approveCommitGate(heldMs: cur)
                                    }
                                }
                                Button("Cancel") {
                                    commitHoldStart = nil
                                    link.denyCommitGate()
                                }
                                .buttonStyle(.borderedProminent)
                                .tint(WristTone.petal)
                                .foregroundStyle(WristTone.paper)
                            } else {
                                Text("Timed out (canceled)")
                                    .font(.caption2.weight(.semibold))
                                    .foregroundStyle(WristTone.lilac)
                            }
                        }
                        .padding(6)
                        .background(WristTone.petal.opacity(0.14), in: RoundedRectangle(cornerRadius: 12))
                    }
                }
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

                if !link.gameShieldBadge.isEmpty {
                    Text(link.gameShieldBadge)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(WristTone.sky)
                        .multilineTextAlignment(.center)
                        .lineLimit(1)
                }
                if !link.goalDigestHeadline.isEmpty && !link.goalDigestMuted {
                    let dColor = link.goalDigestPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky
                    VStack(spacing: 4) {
                        Text(link.goalDigestHeadline)
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(dColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        if !link.goalDigestSummary.isEmpty {
                            Text(link.goalDigestSummary)
                                .font(.caption2)
                                .foregroundStyle(WristTone.muted)
                                .multilineTextAlignment(.center)
                                .lineLimit(1)
                        }
                        Button {
                            link.replayGoalDigest()
                        } label: {
                            Label(link.goalDigestZeroTok ? "Replay (0 tok)" : "Replay", systemImage: "arrow.clockwise")
                                .lineLimit(1)
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.bordered)
                        .tint(dColor)
                    }
                }
                if !link.duplexRailLabel.isEmpty && link.duplexRailState != "quiet" {
                    let drColor = link.duplexRailPalette == "pilotRose" ? WristTone.petal : (link.duplexRailPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    VStack(spacing: 4) {
                        Text(link.duplexRailLabel)
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(drColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        if link.duplexRailHeld {
                            Text("Send/Buy held")
                                .font(.caption2)
                                .foregroundStyle(WristTone.lilac)
                                .lineLimit(1)
                        }
                        HStack(spacing: 4) {
                            Button("Interrupt") { link.bargeIn() }
                                .buttonStyle(.borderedProminent)
                                .tint(WristTone.sky)
                                .foregroundStyle(WristTone.paper)
                            Button("Hold") { link.holdCommit() }
                                .buttonStyle(.bordered)
                                .tint(WristTone.lilac)
                        }
                    }
                }
                if !link.changeDiffBadge.isEmpty {
                    let cTint = link.changeDiffReversible > 0 ? WristTone.sky : WristTone.lilac
                    Text(link.changeDiffBadge)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(cTint)
                        .multilineTextAlignment(.center)
                        .lineLimit(1)
                    if link.changeDiffReversible > 0 {
                        Button {
                            link.undoAllChanges()
                        } label: {
                            Label("Undo All", systemImage: "arrow.uturn.backward")
                                .lineLimit(1)
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.bordered)
                        .tint(WristTone.sky)
                    }
                }
                if !link.voicePartialBadge.isEmpty {
                    Text(link.voicePartialBadge)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(link.voicePartialPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                        .multilineTextAlignment(.center)
                        .lineLimit(1)
                }
                if !link.localSpeedBadge.isEmpty {
                    let sColor = link.localSpeedPalette == "pilotRose" ? WristTone.petal : (link.localSpeedPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    Text(link.localSpeedBadge)
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .foregroundStyle(sColor)
                        .multilineTextAlignment(.center)
                        .lineLimit(1)
                }
                if !link.growthBadge.isEmpty {
                    let gColor = link.growthPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky
                    VStack(spacing: 3) {
                        Text(link.growthBadge)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(gColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        GeometryReader { geo in
                            ZStack(alignment: .leading) {
                                Capsule().fill(WristTone.muted.opacity(0.25))
                                Capsule()
                                    .fill(LinearGradient(colors: [WristTone.sky, WristTone.lilac], startPoint: .leading, endPoint: .trailing))
                                    .frame(width: max(6, geo.size.width * CGFloat(min(max(link.growthSavingsPct, 0), 100)) / 100.0))
                            }
                        }
                        .frame(height: 5)
                    }
                }
                if !link.privacyDrawerBadge.isEmpty {
                    let pColor = link.privacyPalette == "pilotRose" ? WristTone.petal : (link.privacyPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    VStack(spacing: 4) {
                        Text(link.privacyDrawerBadge)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(pColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        HStack(spacing: 4) {
                            Button("Wipe") { link.wipePrivacy() }
                                .buttonStyle(.borderedProminent)
                                .tint(WristTone.petal)
                                .foregroundStyle(WristTone.paper)
                            Button(link.privacyZeroRetention ? "ZR On" : "ZR Off") {
                                link.toggleZeroRetention()
                            }
                            .buttonStyle(.bordered)
                            .tint(WristTone.lilac)
                        }
                    }
                }
                if !link.modelSwitcherBadge.isEmpty {
                    let mColor = link.modelSwitcherPalette == "pilotRose" ? WristTone.petal : (link.modelSwitcherPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    VStack(spacing: 4) {
                        Text(link.modelSwitcherBadge)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(mColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        HStack(spacing: 4) {
                            Button("Auto") { link.selectModelRoute("auto_smart") }
                                .buttonStyle(.bordered)
                                .tint(WristTone.sky)
                            Button(link.nextEffortLabel) { link.cycleEffortTier() }
                                .buttonStyle(.bordered)
                                .tint(WristTone.lilac)
                        }
                    }
                }
                if !link.streamHealthBadge.isEmpty {
                    let sColor = link.streamPalette == "pilotRose" ? WristTone.petal : (link.streamPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    VStack(spacing: 4) {
                        Text(link.streamHealthBadge)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(sColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        HStack(spacing: 4) {
                            Button(link.nextStreamQualityLabel) { link.cycleStreamQuality() }
                                .buttonStyle(.bordered)
                                .tint(WristTone.sky)
                            Button(link.streamPaused ? "Show" : "Hide") { link.toggleStreamPaused() }
                                .buttonStyle(.bordered)
                                .tint(WristTone.petal)
                        }
                    }
                }
                if !link.timelineBadge.isEmpty {
                    let tColor = link.timelinePalette == "pilotRose" ? WristTone.petal : (link.timelinePalette == "pilotViolet" ? WristTone.lilac : WristTone.sky)
                    VStack(spacing: 4) {
                        Text(link.timelineBadge)
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(tColor)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        if !link.timelineBlockedID.isEmpty {
                            HStack(spacing: 4) {
                                if !link.timelineBlockedCommitting {
                                    Button("Retry") { link.retryBlockedStep() }
                                        .buttonStyle(.borderedProminent)
                                        .tint(WristTone.sky)
                                        .foregroundStyle(WristTone.paper)
                                }
                                Button("Skip") { link.skipBlockedStep() }
                                    .buttonStyle(.bordered)
                                    .tint(WristTone.lilac)
                            }
                        }
                    }
                }
                if !link.localVsCloudBadge.isEmpty {
                    let cmpTint = link.localVsCloudPalette == "pilotViolet" ? WristTone.lilac : WristTone.sky
                    let peak = Double(max(link.localVsCloudLocalMs, link.localVsCloudCloudMs, 1))
                    let locFrac = min(1.0, max(0.14, Double(link.localVsCloudLocalMs) / peak))
                    let cldFrac = min(1.0, max(0.14, Double(link.localVsCloudCloudMs) / peak))
                    VStack(spacing: 4) {
                        Text(link.localVsCloudBadge)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(cmpTint)
                            .multilineTextAlignment(.center)
                            .lineLimit(1)
                        VStack(spacing: 2) {
                            GeometryReader { geo in
                                Capsule().fill(WristTone.sky)
                                    .frame(width: max(8, geo.size.width * CGFloat(locFrac)))
                            }
                            .frame(height: 4)
                            GeometryReader { geo in
                                Capsule().fill(WristTone.lilac)
                                    .frame(width: max(8, geo.size.width * CGFloat(cldFrac)))
                            }
                            .frame(height: 4)
                        }
                        Button(link.localVsCloudLocalFirst ? "Local First: On" : "Local First: Off") {
                            link.toggleLocalFirstMode()
                        }
                        .buttonStyle(.bordered)
                        .tint(cmpTint)
                    }
                }
                if !link.fleetHealNode.isEmpty && !link.fleetHealHeadline.isEmpty {
                    let healTint = link.fleetHealPalette == "pilotRose" ? WristTone.petal : (link.fleetHealPalette == "pilotSky" ? WristTone.sky : WristTone.lilac)
                    Text(link.fleetHealHeadline)
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(healTint)
                        .multilineTextAlignment(.center)
                        .lineLimit(2)
                    Button {
                        link.reconnectFleetPeer()
                    } label: {
                        Label("Reconnect \(link.fleetHealNode)", systemImage: "arrow.clockwise")
                            .lineLimit(1)
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .tint(healTint)
                }

                if !link.topRecipeID.isEmpty && !link.topRecipeTitle.isEmpty {
                    Button {
                        link.runTopRecipe()
                    } label: {
                        Label(link.topRecipeTitle, systemImage: "bolt.fill")
                            .lineLimit(1)
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.bordered)
                    .tint(WristTone.sky)
                }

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
    @Published private(set) var topRecipeID = ""
    @Published private(set) var topRecipeTitle = ""
    @Published private(set) var continuityBadge = ""
    @Published private(set) var fleetHealNode = ""
    @Published private(set) var fleetHealHeadline = ""
    @Published private(set) var fleetHealPalette = "pilotViolet"
    @Published private(set) var voicePartialBadge = ""
    @Published private(set) var voicePartialPalette = "pilotSky"
    @Published private(set) var localSpeedBadge = ""
    @Published private(set) var localSpeedPalette = "pilotSky"
    @Published private(set) var gameShieldBadge = ""
    @Published private(set) var goalDigestID = ""
    @Published private(set) var goalDigestHeadline = ""
    @Published private(set) var goalDigestSummary = ""
    @Published private(set) var goalDigestMuted = false
    @Published private(set) var goalDigestZeroTok = false
    @Published private(set) var goalDigestPalette = "pilotSky"
    @Published private(set) var changeDiffBadge = ""
    @Published private(set) var changeDiffReversible = 0
    @Published private(set) var duplexRailState = ""
    @Published private(set) var duplexRailLabel = ""
    @Published private(set) var duplexRailPalette = "pilotSky"
    @Published private(set) var duplexRailHeld = false
    @Published private(set) var growthBadge = ""
    @Published private(set) var growthSavingsPct = 0
    @Published private(set) var growthPalette = "pilotSky"
    @Published private(set) var privacyDrawerBadge = ""
    @Published private(set) var privacyZeroRetention = false
    @Published private(set) var privacyPalette = "pilotSky"
    @Published private(set) var modelSwitcherBadge = ""
    @Published private(set) var modelEffortTier = "balanced"
    @Published private(set) var modelSwitcherPalette = "pilotSky"
    @Published private(set) var streamHealthBadge = ""
    @Published private(set) var streamQualityTier = "auto"
    @Published private(set) var streamPaused = false
    @Published private(set) var streamPalette = "pilotSky"
    @Published private(set) var timelineBadge = ""
    @Published private(set) var timelineBlockedID = ""
    @Published private(set) var timelineBlockedCommitting = false
    @Published private(set) var timelinePalette = "pilotSky"
    @Published private(set) var commitGateID = ""
    @Published private(set) var commitGateWho = ""
    @Published private(set) var commitGateWhat = ""
    @Published private(set) var commitGateStatus = ""
    @Published private(set) var commitGateExpiresMs: UInt64 = 0
    @Published private(set) var commitGateHoldMs = 1200
    @Published private(set) var localVsCloudBadge = ""
    @Published private(set) var localVsCloudLocalMs = 0
    @Published private(set) var localVsCloudCloudMs = 0
    @Published private(set) var localVsCloudReplays = 0
    @Published private(set) var localVsCloudLocalFirst = true
    @Published private(set) var localVsCloudPalette = "pilotSky"

    var nextEffortLabel: String {
        switch modelEffortTier {
        case "fast": return "Balanced"
        case "balanced": return "Deep"
        default: return "Fast"
        }
    }

    var nextStreamQualityLabel: String {
        switch streamQualityTier {
        case "auto": return "Saver"
        case "saver": return "Crisp"
        default: return "Auto"
        }
    }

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
        if !continuityBadge.isEmpty { parts.append(continuityBadge) }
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
    func runTopRecipe() { if !topRecipeID.isEmpty { send(["run_recipe": topRecipeID]) } }
    func replayGoalDigest() { send(["replay_digest": goalDigestID]) }
    func undoAllChanges() { if changeDiffReversible > 0 { send(["undo_all": true]) } }
    func bargeIn() { send(["barge_in": true]) }
    func holdCommit() { send(["hold_commit": true]) }
    func wipePrivacy() { send(["privacy_wipe": true]) }
    func toggleZeroRetention() { send(["toggle_zero_retention": !privacyZeroRetention]) }
    func selectModelRoute(_ routeID: String) { send(["select_model_route": routeID]) }
    func cycleEffortTier() {
        let next = modelEffortTier == "fast" ? "balanced" : (modelEffortTier == "balanced" ? "deep" : "fast")
        send(["set_effort_tier": next])
    }
    func cycleStreamQuality() {
        let next = streamQualityTier == "auto" ? "saver" : (streamQualityTier == "saver" ? "crisp" : "auto")
        send(["set_stream_quality": next])
    }
    func toggleStreamPaused() {
        send(["pause_screen_stream": !streamPaused])
    }
    func retryBlockedStep() {
        if !timelineBlockedID.isEmpty && !timelineBlockedCommitting {
            send(["retry_last_step": timelineBlockedID])
        }
    }
    func skipBlockedStep() {
        if !timelineBlockedID.isEmpty {
            send(["skip_blocked_step": timelineBlockedID])
        }
    }
    func approveCommitGate(heldMs: Int) {
        guard !commitGateID.isEmpty, heldMs >= max(800, commitGateHoldMs) else { return }
        send(["approve_commit_gate": ["gate_id": commitGateID, "hold_ms": heldMs]])
    }
    func denyCommitGate() {
        guard !commitGateID.isEmpty else { return }
        send(["deny_commit_gate": commitGateID])
    }
    func toggleLocalFirstMode() {
        send(["set_local_first_mode": !localVsCloudLocalFirst])
    }
    func reconnectFleetPeer() { if !fleetHealNode.isEmpty { send(["reconnect_peer": fleetHealNode]) } }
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
        focusShieldBadge: String? = nil,
        topRecipeID: String? = nil,
        topRecipeTitle: String? = nil,
        continuityBadge: String? = nil,
        fleetHealNode: String? = nil,
        fleetHealHeadline: String? = nil,
        fleetHealPalette: String? = nil,
        voicePartialBadge: String? = nil,
        voicePartialPalette: String? = nil,
        localSpeedBadge: String? = nil,
        localSpeedPalette: String? = nil,
        gameShieldBadge: String? = nil,
        goalDigestID: String? = nil,
        goalDigestHeadline: String? = nil,
        goalDigestSummary: String? = nil,
        goalDigestMuted: Bool? = nil,
        goalDigestZeroTok: Bool? = nil,
        goalDigestPalette: String? = nil,
        changeDiffBadge: String? = nil,
        changeDiffReversible: Int? = nil,
        duplexRailState: String? = nil,
        duplexRailLabel: String? = nil,
        duplexRailPalette: String? = nil,
        duplexRailHeld: Bool? = nil,
        growthBadge: String? = nil,
        growthSavingsPct: Int? = nil,
        growthPalette: String? = nil,
        privacyDrawerBadge: String? = nil,
        privacyZeroRetention: Bool? = nil,
        privacyPalette: String? = nil,
        modelSwitcherBadge: String? = nil,
        modelEffortTier: String? = nil,
        modelSwitcherPalette: String? = nil,
        streamHealthBadge: String? = nil,
        streamQualityTier: String? = nil,
        streamPaused: Bool? = nil,
        streamPalette: String? = nil,
        timelineBadge: String? = nil,
        timelineBlockedID: String? = nil,
        timelineBlockedCommitting: Bool? = nil,
        timelinePalette: String? = nil,
        commitGateID: String? = nil,
        commitGateWho: String? = nil,
        commitGateWhat: String? = nil,
        commitGateStatus: String? = nil,
        commitGateExpiresMs: UInt64? = nil,
        commitGateHoldMs: Int? = nil,
        localVsCloudBadge: String? = nil,
        localVsCloudLocalMs: Int? = nil,
        localVsCloudCloudMs: Int? = nil,
        localVsCloudReplays: Int? = nil,
        localVsCloudLocalFirst: Bool? = nil,
        localVsCloudPalette: String? = nil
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
        if let topRecipeID { self.topRecipeID = topRecipeID }
        if let topRecipeTitle { self.topRecipeTitle = topRecipeTitle }
        if let continuityBadge { self.continuityBadge = continuityBadge }
        if let fleetHealNode { self.fleetHealNode = fleetHealNode }
        if let fleetHealHeadline { self.fleetHealHeadline = fleetHealHeadline }
        if let fleetHealPalette { self.fleetHealPalette = fleetHealPalette }
        if let voicePartialBadge { self.voicePartialBadge = voicePartialBadge }
        if let voicePartialPalette { self.voicePartialPalette = voicePartialPalette }
        if let localSpeedBadge { self.localSpeedBadge = localSpeedBadge }
        if let localSpeedPalette { self.localSpeedPalette = localSpeedPalette }
        if let gameShieldBadge { self.gameShieldBadge = gameShieldBadge }
        if let goalDigestID { self.goalDigestID = goalDigestID }
        if let goalDigestHeadline { self.goalDigestHeadline = goalDigestHeadline }
        if let goalDigestSummary { self.goalDigestSummary = goalDigestSummary }
        if let goalDigestMuted { self.goalDigestMuted = goalDigestMuted }
        if let goalDigestZeroTok { self.goalDigestZeroTok = goalDigestZeroTok }
        if let goalDigestPalette { self.goalDigestPalette = goalDigestPalette }
        if let changeDiffBadge { self.changeDiffBadge = changeDiffBadge }
        if let changeDiffReversible { self.changeDiffReversible = changeDiffReversible }
        if let duplexRailState { self.duplexRailState = duplexRailState }
        if let duplexRailLabel { self.duplexRailLabel = duplexRailLabel }
        if let duplexRailPalette { self.duplexRailPalette = duplexRailPalette }
        if let duplexRailHeld { self.duplexRailHeld = duplexRailHeld }
        if let growthBadge { self.growthBadge = growthBadge }
        if let growthSavingsPct { self.growthSavingsPct = growthSavingsPct }
        if let growthPalette { self.growthPalette = growthPalette }
        if let privacyDrawerBadge { self.privacyDrawerBadge = privacyDrawerBadge }
        if let privacyZeroRetention { self.privacyZeroRetention = privacyZeroRetention }
        if let privacyPalette { self.privacyPalette = privacyPalette }
        if let modelSwitcherBadge { self.modelSwitcherBadge = modelSwitcherBadge }
        if let modelEffortTier { self.modelEffortTier = modelEffortTier }
        if let modelSwitcherPalette { self.modelSwitcherPalette = modelSwitcherPalette }
        if let streamHealthBadge { self.streamHealthBadge = streamHealthBadge }
        if let streamQualityTier { self.streamQualityTier = streamQualityTier }
        if let streamPaused { self.streamPaused = streamPaused }
        if let streamPalette { self.streamPalette = streamPalette }
        if let timelineBadge { self.timelineBadge = timelineBadge }
        if let timelineBlockedID { self.timelineBlockedID = timelineBlockedID }
        if let timelineBlockedCommitting { self.timelineBlockedCommitting = timelineBlockedCommitting }
        if let timelinePalette { self.timelinePalette = timelinePalette }
        if let commitGateID { self.commitGateID = commitGateID }
        if let commitGateWho { self.commitGateWho = commitGateWho }
        if let commitGateWhat { self.commitGateWhat = commitGateWhat }
        if let commitGateStatus { self.commitGateStatus = commitGateStatus }
        if let commitGateExpiresMs { self.commitGateExpiresMs = commitGateExpiresMs }
        if let commitGateHoldMs { self.commitGateHoldMs = commitGateHoldMs }
        if let localVsCloudBadge { self.localVsCloudBadge = localVsCloudBadge }
        if let localVsCloudLocalMs { self.localVsCloudLocalMs = localVsCloudLocalMs }
        if let localVsCloudCloudMs { self.localVsCloudCloudMs = localVsCloudCloudMs }
        if let localVsCloudReplays { self.localVsCloudReplays = localVsCloudReplays }
        if let localVsCloudLocalFirst { self.localVsCloudLocalFirst = localVsCloudLocalFirst }
        if let localVsCloudPalette { self.localVsCloudPalette = localVsCloudPalette }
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
        let topRecipeID = context["top_recipe_id"] as? String ?? ""
        let topRecipeTitle = context["top_recipe_title"] as? String ?? ""
        let continuityBadge = context["continuity_badge"] as? String ?? ""
        let fleetHealNode = context["fleet_heal_node"] as? String ?? ""
        let fleetHealHeadline = context["fleet_heal_headline"] as? String ?? ""
        let fleetHealPalette = context["fleet_heal_palette"] as? String ?? "pilotViolet"
        let voicePartialBadge = context["voice_partial_badge"] as? String ?? ""
        let voicePartialPalette = context["voice_partial_palette"] as? String ?? "pilotSky"
        let localSpeedBadge = context["local_speed_badge"] as? String ?? ""
        let localSpeedPalette = context["local_speed_palette"] as? String ?? "pilotSky"
        let gameShieldBadge = context["game_shield_badge"] as? String ?? ""
        let goalDigestID = context["goal_digest_id"] as? String ?? ""
        let goalDigestHeadline = context["goal_digest_headline"] as? String ?? ""
        let goalDigestSummary = context["goal_digest_summary"] as? String ?? ""
        let goalDigestMuted = context["goal_digest_muted"] as? Bool ?? false
        let goalDigestZeroTok = context["goal_digest_zero_tok"] as? Bool ?? false
        let goalDigestPalette = context["goal_digest_palette"] as? String ?? "pilotSky"
        let changeDiffBadge = context["change_diff_badge"] as? String ?? ""
        let changeDiffReversible = context["change_diff_reversible"] as? Int ?? 0
        let duplexRailState = context["duplex_rail_state"] as? String ?? ""
        let duplexRailLabel = context["duplex_rail_label"] as? String ?? ""
        let duplexRailPalette = context["duplex_rail_palette"] as? String ?? "pilotSky"
        let duplexRailHeld = context["duplex_rail_held"] as? Bool ?? false
        let growthBadge = context["growth_badge"] as? String ?? ""
        let growthSavingsPct = context["growth_savings_pct"] as? Int ?? 0
        let growthPalette = context["growth_palette"] as? String ?? "pilotSky"
        let privacyDrawerBadge = context["privacy_drawer_badge"] as? String ?? ""
        let privacyZeroRetention = context["privacy_zero_retention"] as? Bool ?? false
        let privacyPalette = context["privacy_palette"] as? String ?? "pilotSky"
        let modelSwitcherBadge = context["model_switcher_badge"] as? String ?? ""
        let modelEffortTier = context["model_effort_tier"] as? String ?? "balanced"
        let modelSwitcherPalette = context["model_switcher_palette"] as? String ?? "pilotSky"
        let streamHealthBadge = context["stream_health_badge"] as? String ?? ""
        let streamQualityTier = context["stream_quality_tier"] as? String ?? "auto"
        let streamPaused = context["stream_paused"] as? Bool ?? false
        let streamPalette = context["stream_palette"] as? String ?? "pilotSky"
        let timelineBadge = context["timeline_badge"] as? String ?? ""
        let timelineBlockedID = context["timeline_blocked_id"] as? String ?? ""
        let timelineBlockedCommitting = context["timeline_blocked_committing"] as? Bool ?? false
        let timelinePalette = context["timeline_palette"] as? String ?? "pilotSky"
        let commitGateID = context["commit_gate_id"] as? String ?? ""
        let commitGateWho = context["commit_gate_who"] as? String ?? ""
        let commitGateWhat = context["commit_gate_what"] as? String ?? ""
        let commitGateStatus = context["commit_gate_status"] as? String ?? ""
        let commitGateExpRaw = (context["commit_gate_expires_ms"] as? NSNumber)?.int64Value ?? 0
        let commitGateExpiresMs = commitGateExpRaw > 0 ? UInt64(bitPattern: commitGateExpRaw) : 0
        let commitGateHoldMs = context["commit_gate_hold_ms"] as? Int ?? 1200
        let localVsCloudBadge = context["local_vs_cloud_badge"] as? String ?? ""
        let localVsCloudLocalMs = context["local_vs_cloud_local_ms"] as? Int ?? 0
        let localVsCloudCloudMs = context["local_vs_cloud_cloud_ms"] as? Int ?? 0
        let localVsCloudReplays = context["local_vs_cloud_replays"] as? Int ?? 0
        let localVsCloudLocalFirst = context["local_vs_cloud_local_first"] as? Bool ?? true
        let localVsCloudPalette = context["local_vs_cloud_palette"] as? String ?? "pilotSky"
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
                focusShieldBadge: focusShieldBadge,
                topRecipeID: topRecipeID,
                topRecipeTitle: topRecipeTitle,
                continuityBadge: continuityBadge,
                fleetHealNode: fleetHealNode,
                fleetHealHeadline: fleetHealHeadline,
                fleetHealPalette: fleetHealPalette,
                voicePartialBadge: voicePartialBadge,
                voicePartialPalette: voicePartialPalette,
                localSpeedBadge: localSpeedBadge,
                localSpeedPalette: localSpeedPalette,
                gameShieldBadge: gameShieldBadge,
                goalDigestID: goalDigestID,
                goalDigestHeadline: goalDigestHeadline,
                goalDigestSummary: goalDigestSummary,
                goalDigestMuted: goalDigestMuted,
                goalDigestZeroTok: goalDigestZeroTok,
                goalDigestPalette: goalDigestPalette,
                changeDiffBadge: changeDiffBadge,
                changeDiffReversible: changeDiffReversible,
                duplexRailState: duplexRailState,
                duplexRailLabel: duplexRailLabel,
                duplexRailPalette: duplexRailPalette,
                duplexRailHeld: duplexRailHeld,
                growthBadge: growthBadge,
                growthSavingsPct: growthSavingsPct,
                growthPalette: growthPalette,
                privacyDrawerBadge: privacyDrawerBadge,
                privacyZeroRetention: privacyZeroRetention,
                privacyPalette: privacyPalette,
                modelSwitcherBadge: modelSwitcherBadge,
                modelEffortTier: modelEffortTier,
                modelSwitcherPalette: modelSwitcherPalette,
                streamHealthBadge: streamHealthBadge,
                streamQualityTier: streamQualityTier,
                streamPaused: streamPaused,
                streamPalette: streamPalette,
                timelineBadge: timelineBadge,
                timelineBlockedID: timelineBlockedID,
                timelineBlockedCommitting: timelineBlockedCommitting,
                timelinePalette: timelinePalette,
                commitGateID: commitGateID,
                commitGateWho: commitGateWho,
                commitGateWhat: commitGateWhat,
                commitGateStatus: commitGateStatus,
                commitGateExpiresMs: commitGateExpiresMs,
                commitGateHoldMs: commitGateHoldMs,
                localVsCloudBadge: localVsCloudBadge,
                localVsCloudLocalMs: localVsCloudLocalMs,
                localVsCloudCloudMs: localVsCloudCloudMs,
                localVsCloudReplays: localVsCloudReplays,
                localVsCloudLocalFirst: localVsCloudLocalFirst,
                localVsCloudPalette: localVsCloudPalette
            )
        }
    }
}
