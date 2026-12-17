import XCTest
import UIKit

/// The "test" that never ends until told to: it serves the act verbs to the Mac.
final class Hands: XCTestCase {
    private let acts = Acts()
    /// Set by /stop, so a running list of lines ends early.
    private var stopAsked = false

    /// A failed lookup or activation is an answer to the caller, not the end of the server.
    override func record(_ issue: XCTIssue) {
        // A note from iOS about thread speed, not something that went wrong for the caller.
        if issue.compactDescription.contains("quality-of-service") { return }
        acts.issues.append(issue.compactDescription)
    }

    func testServe() throws {
        let environment = ProcessInfo.processInfo.environment
        let token = environment["HANDS_TOKEN"] ?? ""
        guard token.count >= 16 else {
            return XCTFail_("Hands needs HANDS_TOKEN (16 characters or more) from the Mac that starts it.")
        }
        continueAfterFailure = true
        let port = UInt16(environment["HANDS_PORT"] ?? "") ?? 8789
        let server = Server(port: port, token: token)
        let started = Date()
        acts.stopRequested = { [weak self] in self?.stopAsked == true || server.stopped }
        acts.later = { server.later($0) }
        server.handle = { [unowned self] request in
            switch (request.method, request.path) {
            case ("GET", "/health"):
                // Answered off the main thread, so a long action does not look like a dead server.
                return .json(["ok": true, "name": "hands", "uptime_s": Int(Date().timeIntervalSince(started))])
            case ("POST", "/stop"):
                stopAsked = true
                server.stop()
                return .json(["ok": true])
            case ("GET", "/outline"):
                return server.onMain { self.guarded { ["ok": true, "outline": try self.acts.outline()] } }
            case ("GET", "/screenshot"):
                return server.onMain { self.screenshot() }
            // Both answer off the main thread, so they work while an action is running.
            case ("GET", "/strip"):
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
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.run(lines)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            default:
                return .json(["ok": false, "error": "unknown route"], status: 404)
            }
        }
        acts.reel.watch(HandsPrivate.display(of: acts.screen.litScreen()))
        try server.start()
        NSLog("Hands serving on port %d (loopback and tunnels only)", Int(port))
        server.run()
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
    private func screenshot() -> Server.Reply {
        let image = acts.screen.litScreen().screenshot().image
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        let data = UIGraphicsImageRenderer(size: image.size, format: format).jpegData(withCompressionQuality: 0.7) { _ in
            image.draw(in: CGRect(origin: .zero, size: image.size))
        }
        return Server.Reply(type: "image/jpeg", body: data)
    }
}
