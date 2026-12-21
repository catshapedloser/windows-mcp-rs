import ActivityKit
import SwiftUI
import WidgetKit

@main struct PilotPillBundle: WidgetBundle {
    var body: some Widget { HandsPillWidget() }
}

private enum Tone {
    static let paper = Color(red: 0.059, green: 0.062, blue: 0.102)
    static let sky = Color(red: 0.47, green: 0.84, blue: 1)
    static let lilac = Color(red: 0.73, green: 0.65, blue: 1)
    static let petal = Color(red: 1, green: 0.66, blue: 0.81)
    static let muted = Color(red: 0.72, green: 0.73, blue: 0.82)
}

struct HandsPillWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: HandsAttributes.self) { context in
            Banner(state: context.state, stale: context.isStale)
                .activityBackgroundTint(Tone.paper.opacity(0.82))
                .activitySystemActionForegroundColor(.white)
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) { Cat(size: 36).padding(.leading, 4) }
                DynamicIslandExpandedRegion(.center) {
                    Words(state: context.state, stale: context.isStale)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    Act(state: context.state, stale: context.isStale).padding(.top, 2)
                }
            } compactLeading: {
                Cat(size: 22)
            } compactTrailing: {
                Short(state: context.state)
            } minimal: {
                Cat(size: 20)
            }
            .keylineTint((context.state.commitGatePending == true) || context.state.phase == .stopped || context.state.phase == .paused ? Tone.petal : ((context.state.fleetWarn ?? 0) > 0 || context.state.focusShieldMode == "screen_share_shielded" || context.state.focusShieldMode == "focus_shielded") ? Tone.lilac : Tone.sky)
        }
        // The small one is what a paired watch shows in its Smart Stack.
        .supplementalActivityFamilies([.small])
    }
}

/// The lock screen's row, or two tight lines on a watch.
private struct Banner: View {
    @Environment(\.activityFamily) private var family
    let state: HandsAttributes.ContentState
    let stale: Bool

    var body: some View {
        if family == .small || state.phase == .holding || state.commitGatePending == true {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Cat(size: 22)
                    Words(state: state, stale: stale)
                }
                Act(state: state, stale: stale).controlSize(.small)
            }
            .padding(8)
        } else {
            HStack(spacing: 12) {
                Cat(size: 40)
                Words(state: state, stale: stale)
                Spacer(minLength: 8)
                Act(state: state, stale: stale)
            }
            .padding(16)
        }
    }
}

private struct Cat: View {
    let size: CGFloat
    var body: some View {
        Image("Pip").resizable().interpolation(.none).scaledToFit()
            .frame(width: size, height: size).accessibilityLabel("Pilot is here")
    }
}

private struct Words: View {
    let state: HandsAttributes.ContentState
    let stale: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.headline).foregroundStyle(.white)
            if state.commitGatePending == true, !stale {
                if let who = state.commitGateWho, !who.isEmpty {
                    Text("\(who): \(state.commitGateWhat ?? "")")
                        .font(.subheadline)
                        .foregroundStyle(Tone.muted)
                        .lineLimit(2)
                }
                HStack(spacing: 6) {
                    Text("Open Duo to hold or cancel")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Tone.petal)
                    if let until = state.until {
                        Text(timerInterval: Date()...max(until, Date()), countsDown: true)
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .foregroundStyle(Tone.lilac)
                    }
                }
            } else if let until = state.until, state.phase == .holding, !stale {
                HStack(spacing: 4) {
                    Text(state.line.isEmpty ? "Going on in" : "\(state.line) in")
                    Text(timerInterval: Date()...max(until, Date()), countsDown: true)
                        .monospacedDigit().frame(maxWidth: 40, alignment: .leading)
                }.font(.subheadline).foregroundStyle(Tone.muted)
            } else {
                Text(detail).font(.subheadline).foregroundStyle(Tone.muted).lineLimit(1)
            }
            if !stale, state.commitGatePending != true, let meta = metadataLine {
                let quietAccent = (state.privacyRedactions ?? 0) > 0
                    || (state.fleetWarn ?? 0) > 0
                    || state.focusShieldMode == "screen_share_shielded"
                    || state.focusShieldMode == "focus_shielded"
                    || (state.goalDigestBadge?.hasPrefix("Quiet:") == true)
                Text(meta)
                    .font(.caption2.monospacedDigit().weight(.medium))
                    .foregroundStyle(quietAccent ? Tone.lilac : Tone.sky)
                    .lineLimit(1)
            }
        }
    }

    private var metadataLine: String? {
        var parts: [String] = []
        if let duplex = state.duplexRailBadge, !duplex.isEmpty {
            parts.append(duplex)
        }
        if let digest = state.goalDigestBadge, !digest.isEmpty {
            parts.append(digest)
        }
        if let diff = state.changeDiffBadge, !diff.isEmpty {
            parts.append(diff)
        }
        if let voice = state.voicePartialBadge, !voice.isEmpty {
            parts.append(voice)
        }
        if let speed = state.localSpeedBadge, !speed.isEmpty {
            parts.append(speed)
        }
        if let growth = state.growthBadge, !growth.isEmpty {
            parts.append(growth)
        }
        if let game = state.gameShieldBadge, !game.isEmpty {
            parts.append(game)
        }
        if state.focusShieldMode == "screen_share_shielded" {
            parts.append("Share Shield")
        } else if state.focusShieldMode == "focus_shielded" {
            parts.append("Focus Quiet")
        }
        if let privacyBadge = state.privacyDrawerBadge, !privacyBadge.isEmpty {
            parts.append(privacyBadge)
        } else if let redactions = state.privacyRedactions, redactions > 0 {
            parts.append("Shield \(redactions)")
        }
        if let modelBadge = state.modelSwitcherBadge, !modelBadge.isEmpty {
            parts.append(modelBadge)
        }
        if let streamBadge = state.streamHealthBadge, !streamBadge.isEmpty {
            parts.append(streamBadge)
        }
        if let timelineBadge = state.actionTimelineBadge, !timelineBadge.isEmpty {
            parts.append(timelineBadge)
        }
        if let cgBadge = state.commitGateBadge, !cgBadge.isEmpty {
            parts.append(cgBadge)
        }
        if let cmpBadge = state.localVsCloudBadge, !cmpBadge.isEmpty {
            parts.append(cmpBadge)
        }
        let ok = state.fleetOk ?? 0
        let warn = state.fleetWarn ?? 0
        if ok + warn > 0 {
            parts.append(warn > 0 ? "\(ok) ok | \(warn) warn" : "\(ok) ok")
        }
        return parts.isEmpty ? nil : parts.joined(separator: "  ")
    }

    private var title: String {
        if stale { return "Agent not connected" }
        if state.commitGatePending == true {
            return state.commitGateBadge ?? "Can't undo"
        }
        let prefix = state.source.map { !$0.isEmpty ? "\($0): " : "" } ?? ""
        switch state.phase {
        case .ready:
            if let src = state.source, !src.isEmpty { return "Pilot on \(src)" }
            return "An agent can use this iPhone"
        case .working:
            if let s = state.step, let t = state.total, t > 0 { return "\(prefix)Step \(s)/\(t)" }
            return state.source.map { !$0.isEmpty ? "\($0) working" : "Agent is working" } ?? "Agent is working"
        case .holding: return "About to do it"
        case .paused: return "Paused for you"
        case .stopped: return "Stopped"
        }
    }

    private var detail: String {
        if stale { return "Nothing has happened for a while" }
        switch state.phase {
        case .ready: return "Waiting for the next step"
        case .working, .holding: return state.line
        case .paused: return state.pauseReason ?? (state.line.isEmpty ? "Say resume when ready" : state.line)
        case .stopped: return "Waiting for you"
        }
    }
}

private struct Act: View {
    let state: HandsAttributes.ContentState
    let stale: Bool

    var body: some View {
        if stale {
            EmptyView()
        } else if state.commitGatePending == true {
            HStack(spacing: 6) {
                Text("Hold in Duo")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(Tone.lilac)
                Button(intent: StopHands()) { Text("Cancel").font(.subheadline.bold()) }
                    .buttonStyle(.borderedProminent).tint(Tone.petal).foregroundStyle(Tone.paper)
            }
            .lineLimit(1).fixedSize()
        } else if state.phase == .stopped || state.phase == .paused {
            HStack(spacing: 6) {
                Button(intent: ResumeHands()) { Text("Resume").font(.headline).padding(.horizontal, 6) }
                    .buttonStyle(.borderedProminent).tint(Tone.sky).foregroundStyle(Tone.paper)
                if state.canUndo == true {
                    Button(intent: UndoHands()) { Text("Undo").font(.subheadline.bold()) }
                        .buttonStyle(.bordered).tint(Tone.lilac)
                }
            }
            .lineLimit(1).fixedSize()
        } else if state.phase == .holding {
            // The same three answers as on the Mac, in its words.
            HStack(spacing: 6) {
                Button(intent: AnswerHold(go: true)) { Text(state.line == "Sending" ? "Send now" : "Go").font(.subheadline.bold()) }
                    .buttonStyle(.borderedProminent).tint(Tone.sky).foregroundStyle(Tone.paper)
                Button(intent: AnswerHold(go: false)) { Text("Wait").font(.subheadline.bold()) }
                    .buttonStyle(.bordered).tint(.white)
                Button(intent: StopHands()) { Text("Stop").font(.subheadline.bold()) }
                    .buttonStyle(.borderedProminent).tint(Tone.petal).foregroundStyle(Tone.paper)
            }
            .lineLimit(1).fixedSize()
        } else if state.phase == .working {
            HStack(spacing: 6) {
                Button(intent: PauseHands()) { Text("Pause").font(.subheadline.bold()) }
                    .buttonStyle(.bordered).tint(Tone.lilac)
                Button(intent: StopHands()) { Text("Stop").font(.headline).padding(.horizontal, 10) }
                    .buttonStyle(.borderedProminent).tint(Tone.petal).foregroundStyle(Tone.paper)
            }
            .lineLimit(1).fixedSize()
        } else {
            Button(intent: StopHands()) { Text("Stop").font(.headline).padding(.horizontal, 12) }
                .buttonStyle(.borderedProminent).tint(Tone.petal).foregroundStyle(Tone.paper)
        }
    }
}

/// The right side of the closed island: a countdown, or a dot that says which state it is.
private struct Short: View {
    let state: HandsAttributes.ContentState

    var body: some View {
        if state.commitGatePending == true {
            if let until = state.until {
                Text(timerInterval: Date()...max(until, Date()), countsDown: true)
                    .monospacedDigit().lineLimit(1).minimumScaleFactor(0.5).multilineTextAlignment(.center)
                    .frame(maxWidth: 40).foregroundStyle(Tone.petal)
            } else {
                Text("Check")
                    .font(.caption2.weight(.bold))
                    .foregroundStyle(Tone.petal)
                    .lineLimit(1)
            }
        } else if let until = state.until, state.phase == .holding {
            Text(timerInterval: Date()...max(until, Date()), countsDown: true)
                .monospacedDigit().lineLimit(1).minimumScaleFactor(0.5).multilineTextAlignment(.center)
                .frame(maxWidth: 40).foregroundStyle(Tone.petal)
        } else if let s = state.step, let t = state.total, t > 0, state.phase == .working {
            Text("\(s)/\(t)")
                .font(.caption2.monospacedDigit().weight(.semibold))
                .foregroundStyle((state.fleetWarn ?? 0) > 0 ? Tone.lilac : Tone.sky)
                .accessibilityLabel("Step \(s) of \(t)")
        } else {
            Image(systemName: state.phase == .stopped ? "stop.fill" : state.phase == .paused ? "pause.fill" : state.phase == .working ? "circle.fill" : "circle")
                .font(.caption2)
                .foregroundStyle(state.phase == .stopped || state.phase == .paused ? Tone.petal : Tone.sky)
                .accessibilityLabel(state.phase == .stopped ? "Pilot is stopped" : state.phase == .paused ? "Pilot is paused" : state.phase == .working ? "Pilot is working" : "Pilot is ready")
        }
    }
}
