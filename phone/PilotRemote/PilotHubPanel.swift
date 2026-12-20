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
        VStack(alignment: .leading, spacing: 8) {
            if session.online, let autopsy = st?.failureAutopsy {
                FailureAutopsyCardView(session: session, card: autopsy)
            }
            if session.online && (working || paused || canUndo || hasGoal || savingsPill != nil || focusShieldBadge != nil) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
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

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let autopsy = session.status?.failureAutopsy {
                    FailureAutopsyCardView(session: session, card: autopsy)
                }
                goalSection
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
        let nodes = session.status?.fleetNodes ?? []
        let okCount = session.status?.fleetOk ?? nodes.filter { $0.grade == "healthy" }.count
        let warnCount = session.status?.fleetWarn ?? nodes.filter { $0.grade != "healthy" }.count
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
            if nodes.isEmpty {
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
