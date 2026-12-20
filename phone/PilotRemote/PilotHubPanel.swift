import SwiftUI
import UIKit

/// Inline Liquid Glass countdown card (`UF-17`) shown above the input bar while the Mac
/// holds a committing action. Zero modal popups; strict Pip trans palette.
struct CountdownBanner: View {
    @ObservedObject var session: RemoteSession

    var body: some View {
        if let holdID = session.status?.activeHoldID, holdID > 0 {
            let until: Date? = session.status?.holdUntilMs.map { Date(timeIntervalSince1970: Double($0) / 1000.0) }
            let summary = session.status?.holdSummary ?? session.status?.note ?? "Confirming action"
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 8) {
                    Image(systemName: "timer")
                        .foregroundStyle(Ink.petal)
                    Text(summary)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(Color.white)
                        .lineLimit(2)
                    Spacer(minLength: 4)
                    if let until, until > Date() {
                        Text(timerInterval: Date()...until, countsDown: true)
                            .font(.subheadline.monospacedDigit().weight(.bold))
                            .foregroundStyle(Ink.petal)
                    }
                }
                HStack(spacing: 8) {
                    Button {
                        session.confirmActiveCountdown(holdID: holdID)
                    } label: {
                        Text("Send now")
                            .font(.subheadline.weight(.semibold))
                            .frame(maxWidth: .infinity, minHeight: 38)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.sky, in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.countdown.confirm")
                    Button {
                        session.sendQuickCommand(.pause)
                    } label: {
                        Text("Wait")
                            .font(.subheadline.weight(.semibold))
                            .frame(maxWidth: .infinity, minHeight: 38)
                            .foregroundStyle(Ink.lilac)
                            .background(Ink.lilac.opacity(0.16), in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.countdown.wait")
                    Button {
                        session.stop()
                    } label: {
                        Text("Stop")
                            .font(.subheadline.weight(.bold))
                            .frame(minWidth: 68, minHeight: 38)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.petal, in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.countdown.stop")
                }
            }
            .padding(12)
            .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
            .overlay(
                RoundedRectangle(cornerRadius: 18)
                    .stroke(Ink.petal.opacity(0.55), lineWidth: 1)
            )
            .accessibilityIdentifier("pilot.countdown.banner")
        }
    }
}

/// Compact Liquid Glass Plain-English Failure Autopsy & 1-Tap Safe Recovery card (`UF-23`).
/// Uses strict Pip trans palette (`Ink.sky`, `Ink.lilac`, `Ink.petal`) and never auto-retries committing steps.
struct FailureAutopsyCardView: View {
    @ObservedObject var session: RemoteSession
    let card: RemoteFailureAutopsy

    private var accentColor: Color {
        switch card.accent {
        case "pilotSky": return Ink.sky
        case "pilotRose": return Ink.petal
        default: return Ink.lilac
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: card.category == "committing_safety_pause" ? "hand.raised.fill" : "exclamationmark.triangle.fill")
                    .foregroundStyle(accentColor)
                Text(card.headline)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.white)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 4)
            }
            HStack(spacing: 8) {
                Button {
                    session.performAutopsyRecovery(card)
                } label: {
                    Text(card.actionLabel)
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 12).frame(minHeight: 34)
                        .foregroundStyle(Ink.paper)
                        .background(accentColor, in: Capsule())
                }
                .accessibilityIdentifier("pilot.autopsy.action")
                if card.action != "copy_redacted_debug" && !card.redactedDebug.isEmpty {
                    Button {
                        UIPasteboard.general.string = card.redactedDebug
                        session.flash("Copied safe debug note")
                    } label: {
                        Text("Copy debug")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 10).frame(minHeight: 34)
                            .foregroundStyle(Ink.muted)
                            .background(Ink.paper.opacity(0.7), in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.autopsy.copy")
                }
            }
        }
        .padding(12)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .stroke(accentColor.opacity(0.55), lineWidth: 1)
        )
        .accessibilityIdentifier("pilot.autopsy.card")
    }
}

/// Calm 2-line Goal-Completion Digest card (`UF-29`) with 1-tap Receipt, Undo, and Replay (0 tok).
/// Auto-mutes chimes and inline popups during Focus, Screen-Share, or Gaming-Safe Shield
/// while keeping the quiet card available inside Pilot Status. Strict Pip trans palette only.
struct GoalDigestCardView: View {
    @ObservedObject var session: RemoteSession
    let digest: RemoteGoalDigest
    var inline: Bool = true
    var onReplayDismiss: (() -> Void)? = nil

    private var accent: Color {
        if digest.isFailedOutcome || digest.palette == "pilotRose" {
            return Ink.petal
        }
        return (digest.mutedByShield || digest.palette == "pilotViolet") ? Ink.lilac : Ink.sky
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: digest.isFailedOutcome ? "exclamationmark.circle.fill" : (digest.mutedByShield ? "moon.zzz.fill" : "checkmark.seal.fill"))
                    .foregroundStyle(accent)
                Text(digest.headline)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.white)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if digest.mutedByShield {
                    Text("Quiet")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .foregroundStyle(Ink.lilac)
                        .background(Ink.lilac.opacity(0.16), in: Capsule())
                } else if digest.stepsCompleted > 0 {
                    Text("\(digest.stepsCompleted) steps")
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .foregroundStyle(accent)
                }
            }
            Text(digest.summaryLine)
                .font(.caption)
                .foregroundStyle(Ink.muted)
                .lineLimit(1)
            HStack(spacing: 8) {
                if inline {
                    Button {
                        session.hubSheet = true
                    } label: {
                        Label("Receipt", systemImage: "doc.text")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 32)
                            .foregroundStyle(accent)
                            .background(accent.opacity(0.16), in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.digest.receipt")
                }
                if digest.canUndo {
                    Button {
                        session.sendQuickCommand(.undo)
                    } label: {
                        Label("Undo", systemImage: "arrow.uturn.backward")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 32)
                            .foregroundStyle(Ink.lilac)
                            .background(Ink.lilac.opacity(0.16), in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.digest.undo")
                }
                if session.canDirect && !digest.isFailedOutcome {
                    let replayLabel = digest.replayNeedsCountdown
                        ? "Replay (hold)"
                        : (digest.canZeroTokenReplay ? "Replay (0 tok)" : "Replay")
                    let replayTint = digest.replayNeedsCountdown ? Ink.lilac : accent
                    Button {
                        session.replayGoalDigest(digest)
                        onReplayDismiss?()
                    } label: {
                        Label(replayLabel, systemImage: digest.replayNeedsCountdown ? "timer" : "arrow.clockwise")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 32)
                            .foregroundStyle(Ink.paper)
                            .background(replayTint, in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.digest.replay")
                }
            }
        }
        .padding(12)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .stroke(accent.opacity(0.5), lineWidth: 1)
        )
        .accessibilityIdentifier("pilot.digest.card")
    }
}

/// Full-Duplex Live Voice + Screen Barge-In Rail (`UF-31`).
/// Shows live state (`Listening`, `Working while talking`, `Superseded`, `Holding risky step`, `Quiet`),
/// visibly guarantees committing actions (`Send`/`Delete`/`Buy`/`Publish`) stay held until speech ends,
/// and provides 1-tap `Interrupt` (`barge_in`) and `Hold Send/Buy` (`hold_commit`) in Pip trans palette.
struct DuplexVoiceRailView: View {
    @ObservedObject var session: RemoteSession
    let rail: RemoteDuplexVoiceRail

    private var accent: Color {
        switch rail.palette {
        case "pilotRose": return Ink.petal
        case "pilotViolet": return Ink.lilac
        default: return Ink.sky
        }
    }

    private var iconName: String {
        switch rail.state {
        case "holding_risky_step": return "hand.raised.fill"
        case "working_while_talking": return "waveform.and.magnifyingglass"
        case "superseded": return "arrow.triangle.branch"
        case "quiet": return "moon.fill"
        default: return "waveform"
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: iconName)
                    .foregroundStyle(accent)
                Text(rail.stateLabel)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.white)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if rail.committingHeldUntilSpeechEnd {
                    Text("Send/Buy held")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .foregroundStyle(rail.isHoldingRiskyStep ? Ink.petal : Ink.lilac)
                        .background((rail.isHoldingRiskyStep ? Ink.petal : Ink.lilac).opacity(0.16), in: Capsule())
                        .accessibilityIdentifier("pilot.duplex.holdbadge")
                }
            }
            if !rail.liveTranscript.isEmpty {
                Text("\"\(rail.liveTranscript)\"")
                    .font(.caption)
                    .foregroundStyle(Color.white.opacity(0.9))
                    .lineLimit(1)
            }
            if !rail.activeStep.isEmpty {
                Text(rail.activeStep)
                    .font(.caption2)
                    .foregroundStyle(Ink.muted)
                    .lineLimit(1)
            }
            Text(rail.safetyGuaranteeLine)
                .font(.caption2.weight(.medium))
                .foregroundStyle(rail.isHoldingRiskyStep ? Ink.petal : Ink.lilac)
                .lineLimit(2)
            HStack(spacing: 8) {
                if rail.canInterrupt && session.online {
                    Button {
                        session.triggerBargeIn()
                    } label: {
                        Label("Interrupt", systemImage: "hand.point.up.left.fill")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 32)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.sky, in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.duplex.interrupt")
                }
                if rail.canHoldCommit && session.online {
                    Button {
                        session.holdCommittingStep()
                    } label: {
                        Label("Hold Send/Buy", systemImage: "lock.shield.fill")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 32)
                            .foregroundStyle(Ink.lilac)
                            .background(Ink.lilac.opacity(0.16), in: Capsule())
                    }
                    .accessibilityIdentifier("pilot.duplex.holdcommit")
                }
            }
        }
        .padding(12)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .stroke(accent.opacity(0.55), lineWidth: 1)
        )
        .accessibilityIdentifier("pilot.duplex.rail")
    }
}

/// Compact one-thumb quick-control strip (`UF-17`) shown during active/paused Mac runs or when Undo is ready.
struct QuickActionStrip: View {
    @ObservedObject var session: RemoteSession

    var body: some View {
        let st = session.status
        let working = st?.processing == true || st?.goalState == "running"
        let paused = st?.canResume == true || st?.goalState == "paused" || (st?.pauseReason?.isEmpty == false)
        let canUndo = st?.canUndo == true
        let hasGoal = (st?.goalTotal ?? 0) > 0
        let savingsPill = Self.compactSavingsPill(st)
        let focusShield = st?.quietFocusShield
        let focusShieldBadge = focusShield?.isShielded == true ? focusShield?.compactBadge : nil
        let voiceLive = st?.voiceLiveTelemetry
        let localSpeed = st?.localSpeedometer
        let gameShield = st?.gameShield
        let gameShieldActive = gameShield?.active == true
        let activeDigest = st?.goalDigest.map {
            GoalDigestArbiter.evaluate(digest: $0, focusShield: focusShield, gameShield: gameShield)
        }
        let changeDiff = st?.changeDiff
        let duplexRail = st?.duplexVoiceRail
        VStack(alignment: .leading, spacing: 8) {
            if session.online, let autopsy = st?.failureAutopsy {
                FailureAutopsyCardView(session: session, card: autopsy)
            }
            if session.online, let rail = duplexRail, rail.state != "quiet" {
                DuplexVoiceRailView(session: session, rail: rail)
            }
            if session.online, let digest = activeDigest, !digest.mutedByShield {
                GoalDigestCardView(session: session, digest: digest, inline: true)
            }
            if session.online && (working || paused || canUndo || hasGoal || savingsPill != nil || focusShieldBadge != nil || voiceLive != nil || localSpeed != nil || gameShieldActive || changeDiff != nil) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        if let diff = changeDiff {
                            let dTint: Color = diff.canUndoAll ? Ink.sky : Ink.lilac
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(diff.compactBadge, systemImage: "list.bullet.rectangle")
                                    .font(.caption.weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(dTint)
                                    .background(dTint.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.changediff")
                        }
                        if let gs = gameShield, gs.active {
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(gs.compactBadge, systemImage: "gamecontroller.fill")
                                    .font(.caption.weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.sky)
                                    .background(Ink.sky.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.gameshield")
                        }
                        if let vl = voiceLive {
                            let vAccent: Color = vl.palette == "pilotViolet" ? Ink.lilac : Ink.sky
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(vl.compactBadge, systemImage: vl.bargeInActive ? "waveform.badge.exclamationmark" : "waveform")
                                    .font(.caption.weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(vAccent)
                                    .background(vAccent.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.voicebind")
                        }
                        if let sp = localSpeed {
                            let sAccent: Color = sp.palette == "pilotRose" ? Ink.petal : (sp.palette == "pilotViolet" ? Ink.lilac : Ink.sky)
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(sp.compactBadge, systemImage: "gauge.with.needle")
                                    .font(.caption.monospacedDigit().weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(sAccent)
                                    .background(sAccent.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.speedometer")
                        }
                        if let shieldLabel = focusShieldBadge {
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(shieldLabel, systemImage: focusShield?.isScreenShare == true ? "rectangle.inset.filled.badge.record" : "moon.fill")
                                    .font(.caption.weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.lilac)
                                    .background(Ink.lilac.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.focusshield")
                        }
                        if working && !paused {
                            Button {
                                session.sendQuickCommand(.pause)
                            } label: {
                                Label("Pause", systemImage: "pause.fill")
                                    .font(.caption.weight(.semibold))
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.lilac)
                                    .background(Ink.lilac.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.pause")
                        }
                        if paused {
                            Button {
                                session.sendQuickCommand(.resume)
                            } label: {
                                Label("Resume", systemImage: "play.fill")
                                    .font(.caption.weight(.semibold))
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.paper)
                                    .background(Ink.sky, in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.resume")
                        }
                        if canUndo {
                            Button {
                                session.sendQuickCommand(.undo)
                            } label: {
                                Label("Undo", systemImage: "arrow.uturn.backward")
                                    .font(.caption.weight(.semibold))
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.lilac)
                                    .background(Ink.lilac.opacity(0.16), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.undo")
                        }
                        if hasGoal {
                            Button {
                                session.hubSheet = true
                            } label: {
                                let step = st?.goalStep ?? 0
                                let total = st?.goalTotal ?? 0
                                Label("Goal \(step)/\(total)", systemImage: "checklist")
                                    .font(.caption.monospacedDigit().weight(.semibold))
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.sky)
                                    .background(Ink.sky.opacity(0.14), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.goal")
                        }
                        if let pill = savingsPill {
                            Button {
                                session.hubSheet = true
                            } label: {
                                Label(pill, systemImage: "cpu")
                                    .font(.caption.monospacedDigit().weight(.semibold))
                                    .lineLimit(1)
                                    .padding(.horizontal, 12).frame(minHeight: 34)
                                    .foregroundStyle(Ink.lilac)
                                    .background(Ink.lilac.opacity(0.14), in: Capsule())
                            }
                            .accessibilityIdentifier("pilot.quick.savings")
                        }
                    }
                }
            }
        }
    }

    private static func compactSavingsPill(_ st: RemoteStatus?) -> String? {
        let candidates = [
            st?.efficiencySummary?.weeklyBadge,
            st?.localSavingsPill,
            st?.efficiencyBadge,
        ]
        for item in candidates {
            if let text = item?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty {
                return text
            }
        }
        return nil
    }
}

/// Non-blocking Liquid Glass sheet combining Goal Progress & Constraints (`UF-13`/`UF-22`),
/// Privacy Shield (`UF-20`), and Fleet Health Cards (`UF-18`).
struct PilotHubSheet: View {
    @ObservedObject var session: RemoteSession
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            PilotStatusContent(session: session, onReplayDismiss: { dismiss() })
                .background(Ink.paper)
                .navigationTitle("Pilot Status")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { dismiss() }
                    }
                }
        }
        .preferredColorScheme(.dark)
        .presentationDetents([.medium, .large])
    }
}

/// Reusable Liquid Glass status body rendered inside both `PilotHubSheet` (portrait/folded)
/// and the side-by-side unfolded iPhone Duo deck (landscape/wide).
struct PilotStatusContent: View {
    @ObservedObject var session: RemoteSession
    var onReplayDismiss: (() -> Void)? = nil
    @State private var constraintDraft = ""
    @State private var goalDraft = ""
    @State private var recipeSlotDrafts: [String: [String]] = [:]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let autopsy = session.status?.failureAutopsy {
                    FailureAutopsyCardView(session: session, card: autopsy)
                }
                if let rail = session.status?.duplexVoiceRail {
                    DuplexVoiceRailView(session: session, rail: rail)
                }
                if let rawDigest = session.status?.goalDigest {
                    let digest = GoalDigestArbiter.evaluate(
                        digest: rawDigest,
                        focusShield: session.status?.quietFocusShield,
                        gameShield: session.status?.gameShield
                    )
                    GoalDigestCardView(
                        session: session,
                        digest: digest,
                        inline: false,
                        onReplayDismiss: onReplayDismiss
                    )
                }
                goalSection
                whatChangedSection
                continuitySection
                recipesSection
                handoffSection
                localAISection
                privacySection
                fleetSection
                recentGoalsSection
            }
            .padding(16)
            .frame(maxWidth: 640)
        }
    }

    @ViewBuilder
    private var goalSection: some View {
        let st = session.status
        let total = st?.goalTotal ?? 0
        let step = min(st?.goalStep ?? 0, max(total, 1))
        let ratio = total > 0 ? Double(step) / Double(total) : 0
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label("Goal Progress", systemImage: "flag.checkered")
                    .font(.headline)
                    .foregroundStyle(Ink.sky)
                Spacer()
                if total > 0 {
                    Text("Step \(step)/\(total)")
                        .font(.caption.monospacedDigit().weight(.semibold))
                        .foregroundStyle(Ink.sky)
                }
            }
            if let title = st?.goalTitle, !title.isEmpty {
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.white)
            } else {
                Text("No active multi-step goal right now.")
                    .font(.subheadline)
                    .foregroundStyle(Ink.muted)
            }
            if total > 0 {
                GeometryReader { bar in
                    ZStack(alignment: .leading) {
                        Capsule().fill(Ink.line)
                        Capsule()
                            .fill(LinearGradient(colors: [Ink.sky, Ink.lilac], startPoint: .leading, endPoint: .trailing))
                            .frame(width: max(8, bar.size.width * ratio))
                    }
                }
                .frame(height: 7)
            }
            if let pause = st?.pauseReason, !pause.isEmpty {
                Text(pause)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Ink.petal)
            } else if let label = st?.goalStepLabel, !label.isEmpty {
                Text(label)
                    .font(.caption)
                    .foregroundStyle(Ink.muted)
            }
            if let recent = st?.goalRecent, !recent.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(recent.prefix(4).enumerated()), id: \.offset) { _, line in
                        HStack(spacing: 6) {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.caption2)
                                .foregroundStyle(Ink.sky)
                            Text(line)
                                .font(.caption)
                                .foregroundStyle(Ink.muted)
                                .lineLimit(1)
                        }
                    }
                }
            }
            if let constraints = st?.goalConstraints, !constraints.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Active constraints")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Ink.lilac)
                    ForEach(Array(constraints.prefix(4).enumerated()), id: \.offset) { _, rule in
                        Text("- \(rule)")
                            .font(.caption)
                            .foregroundStyle(Color.white.opacity(0.9))
                    }
                }
            }
            if session.canDirect {
                HStack(spacing: 8) {
                    TextField("Add a mid-run constraint...", text: $constraintDraft)
                        .font(.subheadline)
                        .padding(.horizontal, 12)
                        .frame(minHeight: 38)
                        .background(Ink.paper, in: Capsule())
                        .overlay(Capsule().stroke(Ink.line, lineWidth: 1))
                        .accessibilityIdentifier("pilot.goal.constraint.input")
                    Button {
                        let clean = constraintDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !clean.isEmpty else { return }
                        session.injectConstraint(clean)
                        constraintDraft = ""
                    } label: {
                        Text("Apply")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 14)
                            .frame(minHeight: 38)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.lilac, in: Capsule())
                    }
                    .disabled(constraintDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityIdentifier("pilot.goal.constraint.apply")
                }
            }
            if let badge = st?.efficiencyBadge, !badge.isEmpty {
                Text(badge)
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(Ink.muted)
            }
        }
        .padding(14)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
    }

    @ViewBuilder
    private var whatChangedSection: some View {
        if let diff = session.status?.changeDiff, !diff.items.isEmpty {
            let accent: Color = diff.canUndoAll ? Ink.sky : Ink.lilac
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Label(diff.headline, systemImage: "list.bullet.rectangle")
                        .font(.headline)
                        .foregroundStyle(accent)
                    Spacer(minLength: 4)
                    if session.online && diff.canUndoAll {
                        Button("Undo All") {
                            session.undoAllChanges()
                        }
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 11).frame(minHeight: 30)
                        .foregroundStyle(Ink.paper)
                        .background(Ink.sky, in: Capsule())
                        .accessibilityIdentifier("pilot.changediff.undoall")
                    }
                }
                ForEach(diff.items) { item in
                    let iconName: String = {
                        switch item.category {
                        case "file": return "doc.text"
                        case "setting": return "slider.horizontal.3"
                        case "tab": return "safari"
                        case "app": return "app.badge"
                        default: return "sparkles"
                        }
                    }()
                    HStack(alignment: .center, spacing: 10) {
                        Image(systemName: iconName)
                            .foregroundStyle(item.canUndoNow ? Ink.sky : Ink.lilac)
                            .frame(width: 20)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(item.title)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(item.undone ? Ink.muted : Color.white)
                                .lineLimit(1)
                            if !item.detail.isEmpty {
                                Text(item.detail)
                                    .font(.caption)
                                    .foregroundStyle(Ink.muted)
                                    .lineLimit(2)
                            } else if let reason = item.committingReason, !item.reversible {
                                Text(reason)
                                    .font(.caption2)
                                    .foregroundStyle(Ink.lilac)
                                    .lineLimit(1)
                            }
                        }
                        Spacer(minLength: 4)
                        if item.undone {
                            Text("Undone")
                                .font(.caption2.weight(.semibold))
                                .padding(.horizontal, 9).padding(.vertical, 4)
                                .foregroundStyle(Ink.lilac)
                                .background(Ink.lilac.opacity(0.14), in: Capsule())
                        } else if item.reversible && session.online {
                            Button("Undo") {
                                session.undoChangeItem(item)
                            }
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 11).frame(minHeight: 30)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.sky, in: Capsule())
                            .accessibilityIdentifier("pilot.changediff.undo.\(item.itemID)")
                        } else {
                            Text("Can't undo")
                                .font(.caption2.weight(.semibold))
                                .padding(.horizontal, 9).padding(.vertical, 4)
                                .foregroundStyle(Ink.lilac)
                                .background(Ink.lilac.opacity(0.16), in: Capsule())
                                .accessibilityIdentifier("pilot.changediff.locked.\(item.itemID)")
                        }
                    }
                    .padding(10)
                    .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                }
            }
            .padding(14)
            .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
            .overlay(RoundedRectangle(cornerRadius: 18).stroke(accent.opacity(0.45), lineWidth: 1))
            .accessibilityIdentifier("pilot.changediff.card")
        }
    }

    @ViewBuilder
    private var continuitySection: some View {
        if let cont = session.status?.sessionContinuity {
            let accent: Color = cont.hasCommittingPending ? Ink.lilac : Ink.sky
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Label("Session Continuity", systemImage: "arrow.triangle.2.circlepath")
                        .font(.headline)
                        .foregroundStyle(accent)
                    Spacer()
                    Text("Epoch \(cont.leaseEpoch)")
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .foregroundStyle(accent)
                        .background(accent.opacity(0.16), in: Capsule())
                }
                Text("Owned by \(cont.ownerNode) (\(cont.ownerOS)) | \(cont.completedCount) done, \(cont.pendingCount) left")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(Color.white.opacity(0.9))
                if let pendingTarget = cont.pendingTransferTarget, !pendingTarget.isEmpty {
                    Text("Transfer pending to \(pendingTarget)... waiting for ACK (5s rollback shield).")
                        .font(.caption2)
                        .foregroundStyle(Ink.lilac)
                }
                if !cont.stepsNeedingReground.isEmpty {
                    Text("OS-specific steps (\(cont.stepsNeedingReground.count)) will re-ground on the target device.")
                        .font(.caption2)
                        .foregroundStyle(Ink.muted)
                }
                if cont.hasCommittingPending {
                    Text("Committing countdown barriers stay active after handoff.")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(Ink.lilac)
                }
                if session.canDirect, !cont.availableTargets.isEmpty, cont.pendingTransferTarget == nil {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 8) {
                            ForEach(cont.availableTargets, id: \.self) { target in
                                Button {
                                    session.continueSessionOn(targetNode: target)
                                } label: {
                                    Label("Continue on \(target)", systemImage: "laptopcomputer.and.iphone")
                                        .font(.caption.weight(.semibold))
                                        .padding(.horizontal, 12).frame(minHeight: 34)
                                        .foregroundStyle(Ink.paper)
                                        .background(accent, in: Capsule())
                                }
                                .accessibilityIdentifier("pilot.continuity.target.\(target)")
                            }
                        }
                    }
                }
            }
            .padding(14)
            .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
            .overlay(RoundedRectangle(cornerRadius: 18).stroke(accent.opacity(0.4), lineWidth: 1))
            .accessibilityIdentifier("pilot.continuity.card")
        }
    }

    @ViewBuilder
    private var recipesSection: some View {
        if let recipes = session.status?.pinnedRecipes, !recipes.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    Label("Pinned Recipes", systemImage: "bolt.fill")
                        .font(.headline)
                        .foregroundStyle(Ink.sky)
                    Spacer()
                    Text("\(recipes.count)/\(GoalRecipeGuard.maxPinnedRecipes)")
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .foregroundStyle(Ink.muted)
                }
                ForEach(recipes) { recipe in
                    let accent: Color = recipe.quarantined ? Ink.petal : (recipe.requiresConfirmAt != nil ? Ink.lilac : Ink.sky)
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            Image(systemName: recipe.quarantined ? "lock.fill" : (recipe.requiresConfirmAt != nil ? "timer" : "bolt.circle.fill"))
                                .foregroundStyle(accent)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(recipe.title)
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(recipe.quarantined ? Ink.muted : Color.white)
                                    .lineLimit(1)
                                HStack(spacing: 6) {
                                    Text(recipe.quarantined ? "Quarantined (layout drifted)" : (recipe.requiresConfirmAt != nil ? "1-tap with countdown" : "0-tok replay"))
                                        .font(.caption2)
                                        .foregroundStyle(accent)
                                    if recipe.scheduleEnabled, let secs = recipe.scheduleIntervalSecs {
                                        Text("Every \(secs >= 3600 ? "\(secs / 3600)h" : "\(secs / 60)m")")
                                            .font(.caption2.monospacedDigit())
                                            .foregroundStyle(Ink.muted)
                                    }
                                }
                            }
                            Spacer(minLength: 4)
                            if session.canDirect && !recipe.quarantined {
                                Button("Run") {
                                    let existing = recipeSlotDrafts[recipe.recipeID] ?? []
                                    let slots = recipe.slotKinds.indices.map { idx in
                                        idx < existing.count ? existing[idx] : ""
                                    }
                                    session.launchPinnedRecipe(recipe, slots: slots)
                                    onReplayDismiss?()
                                }
                                .font(.caption.weight(.semibold))
                                .padding(.horizontal, 12).frame(minHeight: 32)
                                .foregroundStyle(Ink.paper)
                                .background(accent, in: Capsule())
                                .accessibilityIdentifier("pilot.recipe.run.\(recipe.recipeID)")
                            }
                        }
                        if !recipe.quarantined && !recipe.slotKinds.isEmpty && session.canDirect {
                            ForEach(Array(recipe.slotKinds.enumerated()), id: \.offset) { idx, kind in
                                TextField(kind.placeholder, text: slotBinding(recipeID: recipe.recipeID, count: recipe.slotKinds.count, index: idx))
                                    .font(.caption)
                                    .padding(.horizontal, 10).frame(minHeight: 34)
                                    .background(Ink.paper, in: RoundedRectangle(cornerRadius: 10))
                                    .overlay(RoundedRectangle(cornerRadius: 10).stroke(Ink.line, lineWidth: 1))
                                    .accessibilityIdentifier("pilot.recipe.slot.\(recipe.recipeID).\(idx)")
                            }
                        }
                    }
                    .padding(10)
                    .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                }
            }
            .padding(14)
            .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
            .accessibilityIdentifier("pilot.recipes.card")
        }
    }

    private func slotBinding(recipeID: String, count: Int, index: Int) -> Binding<String> {
        Binding(
            get: {
                guard let arr = recipeSlotDrafts[recipeID], index < arr.count else { return "" }
                return arr[index]
            },
            set: { newValue in
                var arr = recipeSlotDrafts[recipeID] ?? Array(repeating: "", count: count)
                if arr.count < count { arr.append(contentsOf: Array(repeating: "", count: count - arr.count)) }
                arr[index] = newValue
                recipeSlotDrafts[recipeID] = arr
            }
        )
    }

    @ViewBuilder
    private var handoffSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Label("Handoff", systemImage: "arrow.left.arrow.right")
                    .font(.headline)
                    .foregroundStyle(Ink.sky)
                Spacer()
                if let ack = session.lastHandoffAck {
                    Text(ack.ok ? ack.status.capitalized : "Blocked")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .foregroundStyle(ack.ok ? Ink.sky : Ink.petal)
                        .background((ack.ok ? Ink.sky : Ink.petal).opacity(0.16), in: Capsule())
                        .accessibilityIdentifier("pilot.handoff.badge")
                }
            }
            HStack(spacing: 8) {
                Button {
                    session.sendClipboardHandoff()
                } label: {
                    Label("Send Clipboard / Link", systemImage: "doc.on.clipboard")
                        .font(.caption.weight(.semibold))
                        .frame(maxWidth: .infinity, minHeight: 38)
                        .foregroundStyle(Ink.paper)
                        .background(Ink.sky, in: Capsule())
                }
                .disabled(!session.online)
                .accessibilityIdentifier("pilot.handoff.clipboard")
            }
            if session.canDirect {
                HStack(spacing: 8) {
                    TextField("Start a Mac goal from iPhone...", text: $goalDraft)
                        .font(.subheadline)
                        .padding(.horizontal, 12)
                        .frame(minHeight: 38)
                        .background(Ink.paper, in: Capsule())
                        .overlay(Capsule().stroke(Ink.line, lineWidth: 1))
                        .accessibilityIdentifier("pilot.handoff.goal.input")
                    Button {
                        let clean = goalDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !clean.isEmpty else { return }
                        if session.launchMacGoal(clean, origin: .iphoneDuo) {
                            goalDraft = ""
                            onReplayDismiss?()
                        }
                    } label: {
                        Text("Start")
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 14)
                            .frame(minHeight: 38)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.lilac, in: Capsule())
                    }
                    .disabled(goalDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityIdentifier("pilot.handoff.goal.launch")
                }
            }
            Text("Links, snippets, and images (up to 2 MB) sync with SSRF, secret, and echo-loop shields. Committing steps still count down.")
                .font(.caption2)
                .foregroundStyle(Ink.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(14)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
        .accessibilityIdentifier("pilot.handoff.card")
    }

    @ViewBuilder
    private var localAISection: some View {
        let st = session.status
        let cards = st?.localModels ?? []
        let eff = st?.efficiencySummary
        let savingsText = Self.resolvedSavingsPill(st)
        let activeKey = st?.activeLocalModelKey ?? cards.first(where: \.isActive)?.key
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Label("Local AI", systemImage: "cpu")
                    .font(.headline)
                    .foregroundStyle(Ink.sky)
                Spacer()
                if let pill = savingsText {
                    Text(pill)
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .lineLimit(1)
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .foregroundStyle(Ink.lilac)
                        .background(Ink.lilac.opacity(0.16), in: Capsule())
                        .accessibilityIdentifier("pilot.local.savings.pill")
                }
            }
            if let sp = st?.localSpeedometer {
                let spAccent: Color = sp.palette == "pilotRose" ? Ink.petal : (sp.palette == "pilotViolet" ? Ink.lilac : Ink.sky)
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Label(sp.modelName, systemImage: "gauge.with.needle")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(Color.white)
                            .lineLimit(1)
                        Spacer()
                        Text(sp.isZeroHarm ? "0 harm" : "\(sp.harmCount) harm")
                            .font(.caption2.monospacedDigit().weight(.semibold))
                            .padding(.horizontal, 8).padding(.vertical, 3)
                            .foregroundStyle(sp.isZeroHarm ? Ink.sky : Ink.petal)
                            .background((sp.isZeroHarm ? Ink.sky : Ink.petal).opacity(0.16), in: Capsule())
                            .accessibilityIdentifier("pilot.local.speedometer.harm")
                    }
                    if !sp.detailLine.isEmpty {
                        Text(sp.detailLine)
                            .font(.caption2.monospacedDigit())
                            .foregroundStyle(spAccent)
                            .lineLimit(2)
                    }
                    if sp.thermalState == "quiet_throttled" {
                        Text("Thermal quiet throttle active to keep Mac cool and quiet.")
                            .font(.caption2)
                            .foregroundStyle(Ink.lilac)
                    }
                }
                .padding(10)
                .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).stroke(spAccent.opacity(0.45), lineWidth: 1))
                .accessibilityIdentifier("pilot.local.speedometer.card")
            }
            if let vl = st?.voiceLiveTelemetry {
                let vlAccent: Color = vl.palette == "pilotViolet" ? Ink.lilac : Ink.sky
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        Image(systemName: vl.bargeInActive ? "waveform.badge.exclamationmark" : "waveform")
                            .font(.caption)
                            .foregroundStyle(vlAccent)
                        Text(vl.compactBadge)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(vlAccent)
                        Spacer()
                        Text("gen \(vl.generation)")
                            .font(.caption2.monospacedDigit())
                            .foregroundStyle(Ink.muted)
                    }
                    if !vl.transcriptPreview.isEmpty {
                        Text(vl.transcriptPreview)
                            .font(.caption2)
                            .foregroundStyle(Color.white.opacity(0.9))
                            .lineLimit(2)
                    }
                    if vl.isCommittingHold {
                        Text("Committing word detected: waits for countdown at finish.")
                            .font(.caption2)
                            .foregroundStyle(Ink.lilac)
                    }
                }
                .padding(10)
                .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).stroke(vlAccent.opacity(0.45), lineWidth: 1))
                .accessibilityIdentifier("pilot.local.voicebind.card")
            }
            if let eff, eff.totalTurns > 0 || eff.totalTokensSaved > 0 || eff.zeroTokenReplays > 0 {
                HStack(spacing: 12) {
                    if eff.totalTurns > 0 {
                        Text("\(eff.localFreePct)% local (\(eff.localFreeTurns)/\(eff.totalTurns))")
                            .font(.caption.monospacedDigit().weight(.medium))
                            .foregroundStyle(Ink.sky)
                    }
                    if eff.totalTokensSaved > 0 {
                        Text("\(Self.formatCompactTokens(eff.totalTokensSaved)) tok saved")
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(Ink.muted)
                    }
                    if eff.zeroTokenReplays > 0 {
                        Text("\(eff.zeroTokenReplays) 0-tok replays")
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(Ink.lilac)
                    }
                }
            }
            if st?.localFellBackFromPin == true {
                Text("Pinned local model was unavailable; using best verified local model.")
                    .font(.caption2)
                    .foregroundStyle(Ink.petal)
            }
            if cards.isEmpty {
                Text(eff?.activeModelDisplay.map { "Active: \($0) on this Mac." }
                     ?? "Local Holo-Pilot models appear here once the Mac reports inventory.")
                    .font(.caption)
                    .foregroundStyle(Ink.muted)
            } else {
                if session.canDirect, cards.filter(\.selectable).count > 1 {
                    HStack {
                        Text("Tap a verified model to pin it on your Mac")
                            .font(.caption2)
                            .foregroundStyle(Ink.muted)
                        Spacer()
                        Button("Auto") {
                            session.selectLocalModel("")
                        }
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 10).padding(.vertical, 4)
                        .foregroundStyle(Ink.sky)
                        .background(Ink.sky.opacity(0.14), in: Capsule())
                        .accessibilityIdentifier("pilot.local.auto")
                    }
                }
                ForEach(cards) { card in
                    let isSelected = card.isActive || (activeKey == card.key)
                    Button {
                        if card.selectable, !isSelected {
                            session.selectLocalModel(card.key)
                        }
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: isSelected ? "checkmark.circle.fill" : (card.selectable ? "circle" : "lock.fill"))
                                .font(.subheadline)
                                .foregroundStyle(isSelected ? Ink.sky : (card.selectable ? Ink.muted : Ink.petal))
                            VStack(alignment: .leading, spacing: 3) {
                                Text(card.badgeLine)
                                    .font(.caption.weight(isSelected ? .semibold : .medium))
                                    .foregroundStyle(card.selectable ? Color.white : Ink.muted)
                                    .multilineTextAlignment(.leading)
                                    .lineLimit(2)
                                HStack(spacing: 6) {
                                    if card.integrityVerified || card.provenanceStatus == "verified_sha256" {
                                        Text("SHA-256 verified")
                                            .font(.caption2.weight(.semibold))
                                            .foregroundStyle(Ink.sky)
                                    }
                                    if let reason = card.blockReason, !reason.isEmpty {
                                        Text(reason)
                                            .font(.caption2)
                                            .foregroundStyle(Ink.petal)
                                            .lineLimit(1)
                                    }
                                }
                            }
                            Spacer(minLength: 4)
                        }
                        .padding(10)
                        .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                        .overlay(
                            RoundedRectangle(cornerRadius: 12)
                                .stroke(isSelected ? Ink.sky.opacity(0.65) : Ink.line.opacity(0.5), lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)
                    .disabled(!card.selectable || !session.canDirect)
                    .accessibilityIdentifier("pilot.local.card.\(card.key)")
                }
            }
        }
        .padding(14)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
        .accessibilityIdentifier("pilot.local.card")
    }

    private static func resolvedSavingsPill(_ st: RemoteStatus?) -> String? {
        for candidate in [st?.efficiencySummary?.weeklyBadge, st?.localSavingsPill, st?.efficiencySummary?.savingsPill, st?.efficiencyBadge] {
            if let text = candidate?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty {
                return text
            }
        }
        return nil
    }

    private static func formatCompactTokens(_ count: UInt64) -> String {
        if count >= 1_000_000 {
            return String(format: "%.1fM", Double(count) / 1_000_000.0)
        }
        if count >= 1_000 {
            return String(format: "%.1fk", Double(count) / 1_000.0)
        }
        return "\(count)"
    }

    @ViewBuilder
    private var privacySection: some View {
        let redactions = session.status?.privacyRedactions ?? 0
        let zeroRetention = session.status?.privacyZeroRetention ?? false
        let shield = session.status?.quietFocusShield
        let shieldActive = shield?.isShielded == true
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("Privacy Shield", systemImage: "shield.lefthalf.filled")
                    .font(.headline)
                    .foregroundStyle(Ink.lilac)
                Spacer()
                if let shield, shieldActive {
                    Text(shield.compactBadge)
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .foregroundStyle(Ink.lilac)
                        .background(Ink.lilac.opacity(0.20), in: Capsule())
                        .accessibilityIdentifier("pilot.focusshield.badge")
                } else {
                    Text(zeroRetention ? "Zero Retention" : "Active")
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 9).padding(.vertical, 4)
                        .foregroundStyle(Ink.sky)
                        .background(Ink.sky.opacity(0.16), in: Capsule())
                }
            }
            if let shield, shieldActive {
                let suppressedNote = shield.suppressedOverlaysTotal > 0
                    ? " (\(shield.suppressedOverlaysTotal) overlays silenced)"
                    : ""
                Text("\(shield.isScreenShare ? "Screen-share shield is on" : "Quiet Focus shield is on")\(suppressedNote). Overlays and chatter stay quiet; committing countdowns and instant Stop stay active.")
                    .font(.caption)
                    .foregroundStyle(Color.white.opacity(0.9))
                    .fixedSize(horizontal: false, vertical: true)
            }
            Text(redactions > 0
                 ? "Protected \(redactions) sensitive screen \(redactions == 1 ? "frame" : "frames"). Secrets and password fields stay blanked locally."
                 : "Sensitive windows, password fields, and private clipboard items stay masked before any vision or cloud call.")
                .font(.caption)
                .foregroundStyle(Ink.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(14)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
        .accessibilityIdentifier("pilot.privacy.card")
    }

    @ViewBuilder
    private var fleetSection: some View {
        let healCards = session.status?.fleetHealCards ?? []
        let nodes = session.status?.fleetNodes ?? []
        let okCount = session.status?.fleetOk ?? (!healCards.isEmpty ? healCards.filter(\.isHealthy).count : nodes.filter { $0.grade == "healthy" }.count)
        let warnCount = session.status?.fleetWarn ?? (!healCards.isEmpty ? healCards.filter { !$0.isHealthy }.count : nodes.filter { $0.grade != "healthy" }.count)
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label("Fleet Health", systemImage: "desktopcomputer.and.iphone")
                    .font(.headline)
                    .foregroundStyle(Ink.sky)
                Spacer()
                if okCount + warnCount > 0 {
                    Text(warnCount > 0 ? "\(okCount) ok | \(warnCount) warn" : "\(okCount) ok")
                        .font(.caption.monospacedDigit().weight(.semibold))
                        .foregroundStyle(warnCount > 0 ? Ink.lilac : Ink.sky)
                }
            }
            if let gs = session.status?.gameShield, gs.active {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Label(gs.peerDisplayName, systemImage: "gamecontroller.fill")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(Color.white)
                        Spacer()
                        Text(gs.compactBadge)
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 8).padding(.vertical, 3)
                            .foregroundStyle(Ink.sky)
                            .background(Ink.sky.opacity(0.16), in: Capsule())
                            .accessibilityIdentifier("pilot.fleet.gameshield.badge")
                    }
                    Text(gs.detailLine)
                        .font(.caption2)
                        .foregroundStyle(Ink.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(10)
                .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).stroke(Ink.sky.opacity(0.45), lineWidth: 1))
                .accessibilityIdentifier("pilot.fleet.gameshield.card")
            }
            if !healCards.isEmpty {
                ForEach(healCards) { card in
                    let accent: Color = card.palette == "pilotSky" ? Ink.sky : (card.palette == "pilotRose" ? Ink.petal : Ink.lilac)
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 8) {
                            Circle().fill(accent).frame(width: 8, height: 8)
                            Text(card.nodeID)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(Color.white)
                            Spacer()
                            if !card.isHealthy {
                                let probeSecs = max(30, card.nextAutoProbeInMs / 1000)
                                let probeText = probeSecs >= 60 ? "Probe \(probeSecs / 60)m" : "Probe \(probeSecs)s"
                                Text(probeText)
                                    .font(.caption2.monospacedDigit().weight(.semibold))
                                    .padding(.horizontal, 8).padding(.vertical, 3)
                                    .foregroundStyle(accent)
                                    .background(accent.opacity(0.16), in: Capsule())
                            } else {
                                Text(card.ctaLabel)
                                    .font(.caption2.weight(.semibold))
                                    .foregroundStyle(Ink.sky)
                            }
                        }
                        Text(card.headline)
                            .font(.caption)
                            .foregroundStyle(card.isHealthy ? Ink.muted : Color.white.opacity(0.92))
                            .fixedSize(horizontal: false, vertical: true)
                        if !card.isHealthy {
                            HStack(spacing: 8) {
                                if card.action == .reconnectNow {
                                    Button {
                                        session.reconnectFleetPeer(card.nodeID)
                                    } label: {
                                        Label(card.ctaLabel, systemImage: "arrow.clockwise")
                                            .font(.caption.weight(.semibold))
                                            .padding(.horizontal, 12).frame(minHeight: 32)
                                            .foregroundStyle(Ink.paper)
                                            .background(accent, in: Capsule())
                                    }
                                    .disabled(!session.online)
                                    .accessibilityIdentifier("pilot.fleet.heal.reconnect.\(card.nodeID)")
                                } else {
                                    if let cmd = card.copyCommand, !cmd.isEmpty {
                                        Button {
                                            UIPasteboard.general.string = cmd
                                            session.flash("Copied safe repair command")
                                        } label: {
                                            Label(card.ctaLabel, systemImage: "doc.on.doc")
                                                .font(.caption.weight(.semibold))
                                                .padding(.horizontal, 12).frame(minHeight: 32)
                                                .foregroundStyle(Ink.paper)
                                                .background(accent, in: Capsule())
                                        }
                                        .accessibilityIdentifier("pilot.fleet.heal.copy.\(card.nodeID)")
                                    }
                                    Button {
                                        session.reconnectFleetPeer(card.nodeID)
                                    } label: {
                                        Text("Reconnect")
                                            .font(.caption.weight(.semibold))
                                            .padding(.horizontal, 10).frame(minHeight: 32)
                                            .foregroundStyle(Ink.sky)
                                            .background(Ink.sky.opacity(0.15), in: Capsule())
                                    }
                                    .disabled(!session.online)
                                    .accessibilityIdentifier("pilot.fleet.heal.retry.\(card.nodeID)")
                                }
                                Spacer(minLength: 4)
                            }
                        }
                    }
                    .padding(10)
                    .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                    .overlay(RoundedRectangle(cornerRadius: 12).stroke(card.isHealthy ? Ink.line.opacity(0.35) : accent.opacity(0.45), lineWidth: 1))
                }
            } else if nodes.isEmpty {
                Text(session.current.map { "\($0.name) connected over Tailscale TLS-PSK." } ?? "Connect a Mac to inspect fleet devices.")
                    .font(.caption)
                    .foregroundStyle(Ink.muted)
            } else {
                ForEach(nodes) { node in
                    let dotColor: Color = node.grade == "healthy" ? Ink.sky : node.grade == "degraded" ? Ink.lilac : Ink.petal
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 8) {
                            Circle().fill(dotColor).frame(width: 8, height: 8)
                            Text(node.name).font(.subheadline.weight(.semibold))
                            Text(node.os).font(.caption).foregroundStyle(Ink.muted)
                            Spacer()
                            if let ver = node.version, !ver.isEmpty {
                                Text("v\(ver)").font(.caption2.monospacedDigit()).foregroundStyle(Ink.muted)
                            }
                            if let ms = node.latencyMs, ms >= 0 {
                                Text("\(ms) ms").font(.caption2.monospacedDigit()).foregroundStyle(dotColor)
                            }
                        }
                        if let fix = node.fixHint, !fix.isEmpty {
                            HStack {
                                Text(fix)
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(Ink.muted)
                                    .lineLimit(2)
                                Spacer()
                                Button("Copy fix") {
                                    UIPasteboard.general.string = fix
                                    session.flash("Copied fix command")
                                }
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(Ink.sky)
                            }
                        }
                    }
                    .padding(10)
                    .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                }
            }
        }
        .padding(14)
        .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
        .accessibilityIdentifier("pilot.fleet.card")
    }

    @ViewBuilder
    private var recentGoalsSection: some View {
        if let receipts = session.status?.recentGoals, !receipts.isEmpty {
            VStack(alignment: .leading, spacing: 10) {
                Label("Recent Completed Goals", systemImage: "clock.arrow.trianglehead.counterclockwise.rotate.90")
                    .font(.headline)
                    .foregroundStyle(Ink.sky)
                ForEach(receipts) { receipt in
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(receipt.label)
                                .font(.subheadline.weight(.medium))
                                .lineLimit(2)
                            Text(receipt.badge)
                                .font(.caption2)
                                .foregroundStyle(Ink.muted)
                        }
                        Spacer()
                        if session.canDirect {
                            Button(receipt.canZeroTokenReplay ? "Replay 0-tok" : "Replay") {
                                session.replayRecentGoal(receipt)
                                onReplayDismiss?()
                            }
                            .font(.caption.weight(.semibold))
                            .padding(.horizontal, 10).frame(minHeight: 32)
                            .foregroundStyle(Ink.paper)
                            .background(Ink.sky, in: Capsule())
                        }
                    }
                    .padding(10)
                    .background(Ink.paper.opacity(0.65), in: RoundedRectangle(cornerRadius: 12))
                }
            }
            .padding(14)
            .background(Ink.raised, in: RoundedRectangle(cornerRadius: 18))
        }
    }
}
