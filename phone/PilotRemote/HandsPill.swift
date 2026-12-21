import ActivityKit
import UIKit

/// The app's end of the pill. Runs for both local `PilotHands` control (highest priority)
/// and mirrored Mac Companion sessions (`UF-09` + `UF-17`), with a 1 Hz ActivityKit coalescer
/// and 0 ms urgent bypass for `.holding`, `.paused`, and `.stopped`.
final class HandsPill: @unchecked Sendable {
    static let shared = HandsPill()
    private var last: Task<Void, Never>?
    private let lock = NSLock()
    /// Local PilotHands owns the pill while active so remote status cannot overwrite it.
    private var localOwned = false
    /// What was last said, for the next time the app is in front and may start the pill.
    private var wanted: HandsAttributes.ContentState?
    private var lastPushTime: TimeInterval = 0
    private var lastPushedPhase: HandsAttributes.Phase?
    private var lastPushedState: HandsAttributes.ContentState?

    private static func clamp(_ raw: String, maxChars: Int) -> String {
        let collapsed = raw.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard collapsed.count > maxChars else { return collapsed }
        return String(collapsed.prefix(max(0, maxChars - 3))) + "..."
    }

    func listen() {
        // A pill left by a run that was killed has nothing behind it.
        show(nil)
        NotificationCenter.default.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: nil) { [weak self] _ in
            guard let self, let wanted = self.lock.withLock({ self.wanted }) else { return }
            self.show(wanted)
        }
        NotificationCenter.default.addObserver(forName: .handsSays, object: nil, queue: nil) { [weak self] note in
            guard let self, let said = note.userInfo, let word = said["phase"] as? String else { return }
            let phase = HandsAttributes.Phase(rawValue: word)
            self.lock.withLock { self.localOwned = (phase != nil) }
            let line = Self.clamp(said["line"] as? String ?? "", maxChars: 72)
            let pause = (said["pause_reason"] as? String).map { Self.clamp($0, maxChars: 64) }
            self.show(phase.map {
                HandsAttributes.ContentState(
                    phase: $0,
                    line: line,
                    until: said["until"] as? Date,
                    step: said["step"] as? Int,
                    total: said["total"] as? Int,
                    pauseReason: pause,
                    canUndo: said["can_undo"] as? Bool,
                    fleetOk: said["fleet_ok"] as? Int,
                    fleetWarn: said["fleet_warn"] as? Int,
                    source: nil,
                    privacyRedactions: said["privacy_redactions"] as? Int,
                    holdID: said["hold_id"] as? UInt64
                )
            })
        }
    }

    /// Mirrors Mac Companion goal/hold/fleet/privacy status onto Dynamic Island (`UF-09`).
    /// Yields to local on-device `PilotHands` whenever local control is active.
    func updateFromRemote(_ state: HandsAttributes.ContentState?) {
        let ownedLocally = lock.withLock { localOwned }
        guard !ownedLocally else { return }
        if let state {
            let clamped = HandsAttributes.ContentState(
                phase: state.phase,
                line: Self.clamp(state.line, maxChars: 72),
                until: state.until,
                step: state.step,
                total: state.total,
                pauseReason: state.pauseReason.map { Self.clamp($0, maxChars: 64) },
                canUndo: state.canUndo,
                fleetOk: state.fleetOk,
                fleetWarn: state.fleetWarn,
                source: state.source.map { Self.clamp($0, maxChars: 24) },
                privacyRedactions: state.privacyRedactions,
                holdID: state.holdID,
                focusShieldMode: state.focusShieldMode,
                voicePartialBadge: state.voicePartialBadge.map { Self.clamp($0, maxChars: 32) },
                localSpeedBadge: state.localSpeedBadge.map { Self.clamp($0, maxChars: 32) },
                gameShieldBadge: state.gameShieldBadge.map { Self.clamp($0, maxChars: 32) },
                goalDigestBadge: state.goalDigestBadge.map { Self.clamp($0, maxChars: 32) },
                changeDiffBadge: state.changeDiffBadge.map { Self.clamp($0, maxChars: 32) },
                duplexRailBadge: state.duplexRailBadge.map { Self.clamp($0, maxChars: 32) },
                growthBadge: state.growthBadge.map { Self.clamp($0, maxChars: 32) },
                privacyDrawerBadge: state.privacyDrawerBadge.map { Self.clamp($0, maxChars: 32) },
                modelSwitcherBadge: state.modelSwitcherBadge.map { Self.clamp($0, maxChars: 32) },
                streamHealthBadge: state.streamHealthBadge.map { Self.clamp($0, maxChars: 32) },
                actionTimelineBadge: state.actionTimelineBadge.map { Self.clamp($0, maxChars: 32) }
            )
            show(clamped)
        } else {
            show(nil)
        }
    }

    /// `nil` takes the pill away.
    private func show(_ state: HandsAttributes.ContentState?) {
        lock.lock()
        defer { lock.unlock() }
        wanted = state
        if let state {
            if lastPushedState == state { return }
            let now = Date().timeIntervalSinceReferenceDate
            let phaseChanged = lastPushedPhase != state.phase
            let urgent = phaseChanged && (state.phase == .holding || state.phase == .paused || state.phase == .stopped)
            let due = (now - lastPushTime) >= 1.0
            if !(urgent || due || (phaseChanged && state.phase == .ready)) {
                return
            }
            lastPushTime = now
            lastPushedPhase = state.phase
            lastPushedState = state
        } else {
            lastPushedPhase = nil
            lastPushedState = nil
        }
        let before = last
        last = Task.detached {
            await before?.value
            guard let state else {
                for pill in Activity<HandsAttributes>.activities { await pill.end(nil, dismissalPolicy: .immediate) }
                return
            }
            let content = ActivityContent(state: state, staleDate: Date(timeIntervalSinceNow: 900))
            if let pill = Activity<HandsAttributes>.activities.first(where: { $0.activityState == .active || $0.activityState == .stale }) {
                let alert = state.phase == .holding
                    ? AlertConfiguration(title: "Pilot", body: "\(state.line). Send now, Wait or Stop.", sound: .default) : nil
                NSLog("Pilot pill: update %@ until %@ state %@", state.phase.rawValue, state.until.map { "\($0.timeIntervalSinceNow)" } ?? "-", "\(pill.activityState)")
                await pill.update(content, alertConfiguration: alert)
            } else {
                do {
                    let pill = try Activity.request(attributes: HandsAttributes(), content: content)
                    NSLog("Pilot pill: started %@", state.phase.rawValue)
                    Task.detached { for await now in pill.activityStateUpdates { NSLog("Pilot pill: now %@", "\(now)") } }
                } catch { NSLog("Pilot pill: %@", "\(error)") }
            }
        }
    }
}
