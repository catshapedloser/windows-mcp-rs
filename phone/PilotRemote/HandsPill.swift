import ActivityKit
import UIKit

/// The app's end of the pill. The control bundle, when it runs inside this app, says what it
/// is doing; the ordinary build has no control bundle and so never shows anything.
final class HandsPill {
    static let shared = HandsPill()
    /// Updates are applied in the order they were said.
    private var last: Task<Void, Never>?
    private let lock = NSLock()
    /// What was last said, for the next time the app is in front and may start the pill.
    private var wanted: HandsAttributes.ContentState?
    /// ActivityKit 1 Hz coalescer state (`UF-09`): throttles noisy `.working` updates while
    /// delivering urgent `.paused`/`.holding`/`.stopped` transitions in 0 ms.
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
            guard let said = note.userInfo, let word = said["phase"] as? String else { return }
            let phase = HandsAttributes.Phase(rawValue: word)
            let line = Self.clamp(said["line"] as? String ?? "", maxChars: 72)
            let pause = (said["pause_reason"] as? String).map { Self.clamp($0, maxChars: 64) }
            self?.show(phase.map {
                HandsAttributes.ContentState(
                    phase: $0,
                    line: line,
                    until: said["until"] as? Date,
                    step: said["step"] as? Int,
                    total: said["total"] as? Int,
                    pauseReason: pause,
                    canUndo: said["can_undo"] as? Bool,
                    fleetOk: said["fleet_ok"] as? Int,
                    fleetWarn: said["fleet_warn"] as? Int
                )
            })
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
                // A countdown pops the island open, so Send now and Wait are there to press.
                let alert = state.phase == .holding
                    ? AlertConfiguration(title: "Pilot", body: "\(state.line). Send now, Wait or Stop.", sound: .default) : nil
                NSLog("Pilot pill: update %@ until %@ state %@", state.phase.rawValue, state.until.map { "\($0.timeIntervalSinceNow)" } ?? "-", "\(pill.activityState)")
                await pill.update(content, alertConfiguration: alert)
            } else {
                // Only allowed while the app is in front, which it is when control starts.
                do {
                    let pill = try Activity.request(attributes: HandsAttributes(), content: content)
                    NSLog("Pilot pill: started %@", state.phase.rawValue)
                    // Why it went, if it does: the system ended it, the owner swiped it, or we did.
                    Task.detached { for await now in pill.activityStateUpdates { NSLog("Pilot pill: now %@", "\(now)") } }
                } catch { NSLog("Pilot pill: %@", "\(error)") }
            }
        }
    }
}
