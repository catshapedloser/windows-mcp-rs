import AppKit
import Foundation

/// Parsed wire snapshot for `phase == "goal_progress"` (`UF-01`).
struct GoalProgressState: Equatable {
    var goalId: String = ""
    var title: String = "Current session"
    var step: Int = 0
    var total: Int = 0
    var elapsedSeconds: Int = 0
    var state: String = "idle"
    var stepLabel: String = "Ready"
    var pauseReason: String? = nil
    var recent: [String] = []
    var privacyRedactions: Int = 0
    var canUndo: Bool = false
    var undoResult: String? = nil

    var hasActiveGoal: Bool {
        !goalId.isEmpty && total > 0 && ["running", "paused"].contains(state)
    }

    var pillSummary: String? {
        if let reason = pauseReason, !reason.isEmpty {
            return reason.hasPrefix("Paused") ? reason : "Paused: \(reason)"
        }
        guard hasActiveGoal else { return nil }
        let clock = Self.formatElapsed(elapsedSeconds)
        return "Step \(step)/\(total) | \(clock) | \(stepLabel)"
    }

    static func formatElapsed(_ sec: Int) -> String {
        let s = max(0, sec)
        if s < 60 { return "\(s)s" }
        let m = s / 60
        let rem = s % 60
        return String(format: "%dm%02ds", m, rem)
    }

    static func parse(_ packet: [String: Any]) -> GoalProgressState {
        var st = GoalProgressState()
        st.goalId = packet["goal_id"] as? String ?? ""
        st.title = packet["title"] as? String ?? "Current session"
        st.step = (packet["step"] as? NSNumber)?.intValue ?? 0
        st.total = (packet["total"] as? NSNumber)?.intValue ?? 0
        st.elapsedSeconds = (packet["elapsed_s"] as? NSNumber)?.intValue ?? 0
        st.state = packet["state"] as? String ?? "idle"
        st.stepLabel = packet["step_label"] as? String ?? "Ready"
        let rawReason = packet["pause_reason"] as? String
        st.pauseReason = rawReason?.isEmpty == false ? rawReason : nil
        st.recent = (packet["recent"] as? [String] ?? []).prefix(4).map { $0 }
        st.privacyRedactions = (packet["privacy_redactions"] as? NSNumber)?.intValue ?? 0
        st.canUndo = packet["can_undo"] as? Bool ?? false
        st.undoResult = packet["undo_result"] as? String
        return st
    }
}

/// Non-activating Liquid Glass Goal Timeline & TimeScrub Proof Drawer (`UF-01`).
/// Strictly uses Pip's trans Liquid Glass palette (`pilotSky`, `pilotRose`,
/// `pilotViolet`, `pilotInk`, `pilotText`, `pilotSecondary`): zero yellow/amber
/// and zero blocking approval popups.
@MainActor final class GoalTimelinePanel: Glass {
    private static let panelWidth: CGFloat = 336
    private static let panelHeight: CGFloat = 236

    var onUndo: (() -> Void)?
    var onPauseResume: (() -> Void)?

    private(set) var current = GoalProgressState()

    private final class FlippedView: NSView { override var isFlipped: Bool { true } }
    private let root = FlippedView(frame: CGRect(x: 0, y: 0, width: panelWidth, height: panelHeight))
    private let frost = Frost(radius: 16, tint: NSColor.pilotInk.withAlphaComponent(0.72))
    private let titleLabel = NSTextField(labelWithString: "Goal Timeline")
    private let metaLabel = NSTextField(labelWithString: "Ready")
    private let shieldBadge = NSTextField(labelWithString: "")
    private let pauseBanner = NSTextField(labelWithString: "")
    private var proofRows: [NSTextField] = []
    private let undoButton = NSButton(title: "Undo", target: nil, action: nil)
    private let pauseButton = NSButton(title: "Pause", target: nil, action: nil)
    private let closeButton = PilotButton("xmark", "Close timeline")

    init() {
        super.init(clickThrough: false)
        setContentSize(CGSize(width: Self.panelWidth, height: Self.panelHeight))
        contentView = root
        frost.frame = root.bounds
        root.addSubview(frost)

        titleLabel.frame = CGRect(x: 14, y: 12, width: 205, height: 18)
        titleLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        titleLabel.textColor = .pilotText
        titleLabel.lineBreakMode = .byTruncatingTail
        frost.face.addSubview(titleLabel)

        shieldBadge.frame = CGRect(x: 222, y: 13, width: 82, height: 16)
        shieldBadge.font = .systemFont(ofSize: 11, weight: .medium)
        shieldBadge.textColor = .pilotViolet
        shieldBadge.alignment = .right
        frost.face.addSubview(shieldBadge)

        closeButton.frame = CGRect(x: Self.panelWidth - 28, y: 10, width: 20, height: 20)
        closeButton.symbol("xmark", "Close timeline", .pilotSecondary)
        closeButton.fire = { [weak self] in self?.orderOut(nil) }
        frost.face.addSubview(closeButton)

        metaLabel.frame = CGRect(x: 14, y: 32, width: Self.panelWidth - 28, height: 16)
        metaLabel.font = .monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
        metaLabel.textColor = .pilotSky
        metaLabel.lineBreakMode = .byTruncatingTail
        frost.face.addSubview(metaLabel)

        pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 28, height: 20)
        pauseBanner.font = .systemFont(ofSize: 12, weight: .semibold)
        pauseBanner.textColor = .pilotRose
        pauseBanner.lineBreakMode = .byTruncatingTail
        frost.face.addSubview(pauseBanner)

        for i in 0..<4 {
            let row = NSTextField(labelWithString: "")
            row.frame = CGRect(x: 14, y: CGFloat(80 + i * 26), width: Self.panelWidth - 28, height: 20)
            row.font = .systemFont(ofSize: 11.5, weight: .regular)
            row.textColor = .pilotPale
            row.lineBreakMode = .byTruncatingTail
            frost.face.addSubview(row)
            proofRows.append(row)
        }

        undoButton.frame = CGRect(x: 14, y: Self.panelHeight - 38, width: 84, height: 24)
        undoButton.bezelStyle = .rounded
        undoButton.contentTintColor = .pilotSky
        undoButton.target = self
        undoButton.action = #selector(hitUndo)
        frost.face.addSubview(undoButton)

        pauseButton.frame = CGRect(x: 106, y: Self.panelHeight - 38, width: 92, height: 24)
        pauseButton.bezelStyle = .rounded
        pauseButton.contentTintColor = .pilotRose
        pauseButton.target = self
        pauseButton.action = #selector(hitPauseResume)
        frost.face.addSubview(pauseButton)
    }

    @objc private func hitUndo() { onUndo?() }
    @objc private func hitPauseResume() { onPauseResume?() }

    func apply(_ packet: [String: Any]) {
        current = GoalProgressState.parse(packet)
        render()
    }

    func toggle(near anchorFrame: CGRect, on screen: NSScreen?) {
        if isVisible {
            orderOut(nil)
            return
        }
        let visible = (screen ?? NSScreen.main)?.visibleFrame ?? CGRect(x: 0, y: 0, width: 1280, height: 800)
        let preferred = CGPoint(
            x: anchorFrame.midX - Self.panelWidth / 2,
            y: anchorFrame.minY - Self.panelHeight - 10
        )
        let origin = Placement.clamp(preferred, size: CGSize(width: Self.panelWidth, height: Self.panelHeight), in: visible)
        setFrameOrigin(origin)
        render()
        orderFrontRegardless()
    }

    private func render() {
        titleLabel.stringValue = current.title
        let clock = GoalProgressState.formatElapsed(current.elapsedSeconds)
        metaLabel.stringValue = current.total > 0
            ? "Step \(current.step)/\(current.total) | \(clock) | \(current.stepLabel)"
            : current.stepLabel
        shieldBadge.stringValue = current.privacyRedactions > 0
            ? "Shielded \(current.privacyRedactions)"
            : ""
        if let reason = current.pauseReason {
            pauseBanner.stringValue = reason.hasPrefix("Paused") ? reason : "Paused: \(reason)"
            pauseBanner.textColor = .pilotRose
            pauseBanner.isHidden = false
        } else if let undo = current.undoResult, !undo.isEmpty {
            pauseBanner.stringValue = undo
            pauseBanner.textColor = .pilotSky
            pauseBanner.isHidden = false
        } else {
            pauseBanner.stringValue = ""
            pauseBanner.textColor = .pilotRose
            pauseBanner.isHidden = true
        }
        for (idx, row) in proofRows.enumerated() {
            if idx < current.recent.count {
                row.stringValue = "\(idx + 1). \(current.recent[idx])"
            } else if idx == 0 && current.recent.isEmpty {
                row.stringValue = "No recent actions yet."
            } else {
                row.stringValue = ""
            }
        }
        undoButton.isEnabled = current.canUndo
        pauseButton.title = current.state == "paused" ? "Resume" : "Pause"
        frost.face.needsDisplay = true
    }
}
