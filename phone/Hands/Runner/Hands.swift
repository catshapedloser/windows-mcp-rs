import XCTest
import UIKit

/// The "test" that never ends until told to: it serves the act verbs to the Mac.
final class Hands: XCTestCase {
    private let acts = Acts()
    /// Set by /stop, so a running list of lines ends early.
    private var stopAsked = false
    /// Set by the pill's Stop and cleared by its Resume. Nothing is done on the phone meanwhile.
    private var halted = false
    private static let stopped = "the owner pressed Stop. Tell them; nothing runs until they press Resume where they pressed it."

    /// A failed lookup or activation is an answer to the caller, not the end of the server.
    override func record(_ issue: XCTIssue) {
        // A note from iOS about thread speed, not something that went wrong for the caller.
        if ["quality-of-service", "UI unresponsiveness"].contains(where: issue.compactDescription.contains) { return }
        acts.issues.append(issue.compactDescription)
        NSLog("Hands issue: %@", issue.compactDescription)
    }

    func testServe() throws {
        let environment = ProcessInfo.processInfo.environment
        let token = environment["HANDS_TOKEN"] ?? ""
        guard token.count >= 16 else {
            return XCTFail_("Hands needs HANDS_TOKEN (16 characters or more) from the Mac that starts it.")
        }
        continueAfterFailure = true
        if !HandsPrivate.skipIdleWaits() { NSLog("Hands: XCTest's idle wait is still on, so opening apps is slow") }
        let port = UInt16(environment["HANDS_PORT"] ?? "") ?? 8789
        let server = Server(port: port, token: token)
        let started = Date()
        acts.stopRequested = { [weak self] in self?.stopAsked == true || self?.halted == true || server.stopped }
        for (name, halt) in [("pilot.hands.stop", true), ("pilot.hands.resume", false)] {
            NotificationCenter.default.addObserver(forName: Notification.Name(name), object: nil, queue: nil) { [weak self] _ in
                NSLog("Hands: the owner pressed %@", halt ? "Stop" : "Resume")
                self?.halted = halt
                Pill.say(halt ? "stopped" : "ready")
            }
        }
        // Words spoken into Pilot Remote, for `hands voice` on the Mac to pick up.
        NotificationCenter.default.addObserver(forName: Notification.Name("pilot.hands.heard"), object: nil, queue: nil) { note in
            Trace.shared.add("heard", note.userInfo as? [String: Any] ?? [:])
        }
        // The pill's own buttons: an answer to a countdown, not words for the agent.
        NotificationCenter.default.addObserver(forName: Notification.Name("pilot.hands.answer"), object: nil, queue: nil) { note in
            Trace.shared.add("answer", note.userInfo as? [String: Any] ?? [:])
        }
        acts.later = { server.later($0) }
        server.handle = { [unowned self] request in
            switch (request.method, request.path) {
            case ("GET", "/health"):
                // Answered off the main thread, so a long action does not look like a dead server.
                return .json(["ok": true, "name": "hands", "uptime_s": Int(Date().timeIntervalSince(started))])
            // The watch page's Stop and Resume. Off the main thread, so they reach a run under way.
            case ("POST", "/halt"), ("POST", "/resume"):
                halted = request.path == "/halt"
                Pill.say(halted ? "stopped" : "ready")
                return .json(["ok": true, "halted": halted])
            // `hands voice` saying it is there, so the phone only offers its mic when someone listens.
            case ("POST", "/voice"):
                NotificationCenter.default.post(name: Notification.Name("pilot.hands.voice"), object: nil)
                return .json(["ok": true])
            // The same words, sent by the Mac: a test of everything but the microphone.
            case ("POST", "/heard"):
                guard let said = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"id\": 0, \"text\": \"..\", \"final\": false}"], status: 400)
                }
                Trace.shared.add("heard", said)
                return .json(["ok": true])
            // Ends the list that is running and leaves control on. The next list starts afresh.
            case ("POST", "/cut"):
                stopAsked = true
                return .json(["ok": true])
            case ("POST", "/stop"):
                stopAsked = true
                server.stop()
                return .json(["ok": true])
            case ("GET", "/outline"):
                return server.onMain { self.guarded { ["ok": true, "outline": try self.acts.outline()] } }
            // For a search: every name further down, not just the ones a reply has room for.
            case ("GET", "/outline?all"):
                return server.onMain { self.guarded { ["ok": true, "outline": try self.acts.outline(further: .max)] } }
            case ("GET", "/device"):
                return server.onMain { self.guarded { ["ok": true, "device": OnDevice.profile(on: acts.screen.litScreen())] } }
            case ("GET", "/screenshot"):
                return server.onMain { acts.withoutCard { self.screenshot() } }
            // A part of the screen, in tap coordinates, filled out to a closer picture.
            case ("GET", let path) where path.hasPrefix("/screenshot?region="):
                let n = path.dropFirst("/screenshot?region=".count).split(separator: ",").compactMap { Double($0) }
                guard n.count == 4, n[2] > 0, n[3] > 0 else { return .json(["ok": false, "error": "region is x,y,width,height in points"]) }
                return server.onMain { acts.withoutCard { self.screenshot(region: CGRect(x: n[0], y: n[1], width: n[2], height: n[3])) } }            // Also off the main thread: a watcher asks for this several times a second.
            case ("GET", let path) where path.hasPrefix("/events"):
                return .json(Trace.shared.after(Int(path.split(separator: "=").last ?? "") ?? 0))
            // Both answer off the main thread, so they work while an action is running.
            case ("GET", let path) where path.hasPrefix("/strip"):
                let seconds = Double(path.split(separator: "=").dropFirst().first ?? "") ?? 0
                if seconds > 0 { acts.reel.watch(for: min(seconds, 30)) }
                // Two frames are only before and after: no picture is worth sending for that.
                if seconds > 0 ? acts.reel.quiet : acts.reel.count == 1 || acts.reel.count == 2 {
                    return .json(["ok": true, "still": seconds > 0 ? "nothing changed while watching" : "nothing showed in between"])
                }
                guard let sheet = acts.reel.sheet() else { return .json(["ok": false, "error": "nothing has been filmed yet: act first"]) }
                return Server.Reply(type: "image/jpeg", body: sheet)
            case ("GET", "/stream"):
                var reply = Server.Reply(type: "multipart/x-mixed-replace; boundary=frame")
                reply.live = { send in acts.reel.live(until: { server.stopped }, send: send) }
                return reply
            case ("POST", "/act"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let lines = body["lines"] as? [String], !lines.isEmpty else {
                    return .json(["ok": false, "error": "send {\"lines\": [..]}"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.run(lines)
                        if body["see"] as? Bool ?? Acts.drawn(lines), let picture = self.acts.seen() { reply["see"] = picture }
                        // Said on the reply, so an agent cannot take a cut short batch for a fault to retry.
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            default:
                return .json(["ok": false, "error": "unknown route"], status: 404)
            }
        }
        acts.reel.watch(HandsPrivate.display(of: acts.screen.litScreen()))
        // Inside Pilot Remote, XCTest starts the app behind the screen. Bringing it forward once
        // shows that control has begun, and it is the only time iOS lets the pill be started.
        if let own = Bundle.main.bundleIdentifier, !own.hasSuffix(".xctrunner") {
            XCUIApplication(bundleIdentifier: own).activate()
            let soon = Date(timeIntervalSinceNow: 3)
            while UIApplication.shared.applicationState != .active, soon.timeIntervalSinceNow > 0 {
                RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
            }
        }
        try server.start()
        NSLog("Hands serving on port %d (loopback and tunnels only)", Int(port))
        NSLog("Hands: Apple on-device model is %@", OnDevice.model)
        Pill.say("ready")
        server.run()
        Pill.gone()
        // Long enough for the pill to be taken away before this process ends.
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.5))
    }

    /// XCTFail goes through `record`, which only collects, so fail through super.
    private func XCTFail_(_ message: String) {
        super.record(XCTIssue(type: .assertionFailure, compactDescription: message))
    }

    private func guarded(_ work: () throws -> [String: Any]) -> Server.Reply {
        var reply: [String: Any] = [:]
        acts.issues = []
        // The owner may have changed apps since the last request.
        acts.screen.acted()
        let raised = HandsPrivate.catching {
            do {
                reply = try work()
            } catch {
                reply = ["ok": false, "error": (error as? ActError)?.why ?? error.localizedDescription]
            }
        }
        if let raised { reply = ["ok": false, "error": String(raised.prefix(300))] }
        return .json(reply)
    }

    /// JPEG at one pixel per point, so picture coordinates are tap coordinates.
    private func screenshot(region: CGRect? = nil) -> Server.Reply {
        let image = acts.screen.litScreen().screenshot().image
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        // A region is cut out and scaled up so its longer side is about 900 points: a zoom, not a thumbnail.
        let cut = region.map { $0.intersection(CGRect(origin: .zero, size: image.size)) }.flatMap { $0.isEmpty ? nil : $0 }
        let zoom = cut.map { min(4, max(1, 900 / max($0.width, $0.height))) } ?? 1
        let size = cut.map { CGSize(width: $0.width * zoom, height: $0.height * zoom) } ?? image.size
        let data = UIGraphicsImageRenderer(size: size, format: format).jpegData(withCompressionQuality: 0.8) { _ in
            let origin = cut.map { CGPoint(x: -$0.minX * zoom, y: -$0.minY * zoom) } ?? .zero
            image.draw(in: CGRect(origin: origin, size: CGSize(width: image.size.width * zoom, height: image.size.height * zoom)))
        }
        return Server.Reply(type: "image/jpeg", body: data)
    }
}
