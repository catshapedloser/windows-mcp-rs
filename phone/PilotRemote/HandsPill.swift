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
            self?.show(phase.map {
                HandsAttributes.ContentState(phase: $0, line: said["line"] as? String ?? "", until: said["until"] as? Date)
            })
        }
    }

    /// `nil` takes the pill away.
    private func show(_ state: HandsAttributes.ContentState?) {
        lock.lock()
        defer { lock.unlock() }
        wanted = state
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
                await pill.update(content, alertConfiguration: alert)
            } else {
                // Only allowed while the app is in front, which it is when control starts.
                do { _ = try Activity.request(attributes: HandsAttributes(), content: content) } catch { NSLog("Pilot pill: %@", "\(error)") }
            }
        }
    }
}
