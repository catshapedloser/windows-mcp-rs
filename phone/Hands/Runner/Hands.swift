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
        for (name, halt, pillPhase, pillLine) in [
            ("pilot.hands.stop", true, "stopped", ""),
            ("pilot.hands.pause", true, "paused", "Paused by you"),
            ("pilot.hands.resume", false, "ready", ""),
        ] {
            NotificationCenter.default.addObserver(forName: Notification.Name(name), object: nil, queue: nil) { [weak self] _ in
                NSLog("Hands: the owner pressed %@", pillPhase)
                self?.halted = halt
                Pill.say(pillPhase, pillLine)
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
                let state = (try? JSONSerialization.jsonObject(with: request.body) as? [String: Any])?["state"] as? String
                NotificationCenter.default.post(name: Notification.Name("pilot.hands.voice"), object: nil,
                                                userInfo: state.map { ["state": $0] as [AnyHashable: Any] })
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
                return server.onMain { self.guarded { ["ok": true, "device": OnDevice.profile(on: self.acts.screen.litScreen())] } }
            case ("GET", "/screenshot"):
                return server.onMain { self.acts.withoutCard { self.screenshot() } }
            // A part of the screen, in tap coordinates, filled out to a closer picture.
            case ("GET", let path) where path.hasPrefix("/screenshot?region="):
                let n = path.dropFirst("/screenshot?region=".count).split(separator: ",").compactMap { Double($0) }
                guard n.count == 4, n[2] > 0, n[3] > 0 else { return .json(["ok": false, "error": "region is x,y,width,height in points"]) }
                return server.onMain { self.acts.withoutCard { self.screenshot(region: CGRect(x: n[0], y: n[1], width: n[2], height: n[3])) } }            // Also off the main thread: a watcher asks for this several times a second.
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
            case ("GET", "/reelframes"):
                return Server.Reply(type: "multipart/x-mixed-replace; boundary=frame", body: acts.reel.parts())
            case ("GET", "/stream"):
                var reply = Server.Reply(type: "multipart/x-mixed-replace; boundary=frame")
                reply.live = { send in self.acts.reel.live(until: { server.stopped }, send: send) }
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
                        let recordReel = body["record_reel"] as? Bool ?? false
                        var reply = try self.acts.run(lines, frame: body["frame"] as? String, recordReel: recordReel)
                        if body["see"] as? Bool ?? Acts.drawn(lines), let picture = self.acts.seen() { reply["see"] = picture }
                        // Said on the reply, so an agent cannot take a cut short batch for a fault to retry.
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/batch"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let steps = body["steps"] as? [[String: Any]], !steps.isEmpty, steps.count <= 16 else {
                    return .json(["ok": false, "error": "send {\"steps\": [{...}]} (1..16 steps)"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "completed_steps": 0,
                            "total_steps": steps.count,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        let stopOnDrift = body["stop_on_drift"] as? Bool ?? true
                        let recordReel = body["record_reel"] as? Bool ?? false
                        var reply = try self.acts.runBatch(steps: steps, frame: body["frame"] as? String, stopOnDrift: stopOnDrift, recordReel: recordReel)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/wait_for"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"mode\": \"appear\"|\"disappear\"|\"text_contains\"|\"settle\", \"text\": \"...\", \"timeout_ms\": 5000, \"interval_ms\": 250}"], status: 400)
                }
                let mode = (body["mode"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                let text = (body["text"] as? String) ?? (body["appear"] as? String) ?? (body["text_contains"] as? String)
                let gone = (body["gone"] as? String) ?? (body["disappear"] as? String)
                let hasText = !(text?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                let hasGone = !(gone?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                let isSettle = mode == "settle"
                guard hasText || hasGone || isSettle else {
                    return .json(["ok": false, "error": "wait_for needs non-empty text, gone, or mode=settle"], status: 400)
                }
                let timeout = (body["timeout"] as? NSNumber)?.doubleValue
                let timeoutMs = (body["timeout_ms"] as? NSNumber)?.intValue
                let intervalMs = (body["interval_ms"] as? NSNumber)?.intValue
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "matched": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Pill.say("working", isSettle ? "Waiting to settle" : (hasText ? "Waiting for text" : "Waiting to clear"))
                        var reply = try self.acts.waitFor(
                            text: text,
                            gone: gone,
                            mode: mode,
                            timeout: timeout,
                            timeoutMs: timeoutMs,
                            intervalMs: intervalMs
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/scroll_to"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let text = body["text"] as? String,
                      !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "error": "send {\"text\": \"...\", \"direction\": \"down\"|\"up\", \"max_flicks\": 8}"], status: 400)
                }
                let dir = (body["direction"] as? String ?? "down").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                let maxFlicks = (body["max_flicks"] as? NSNumber)?.intValue ?? 8
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "found": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Pill.say("working", "Scrolling to text")
                        var reply = try self.acts.scrollTo(text: text, direction: dir, maxFlicks: maxFlicks)
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/find"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let query = body["query"] as? String,
                      !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "error": "send {\"query\": \"...\", \"word_boundary\": false, \"limit\": 20}"], status: 400)
                }
                let wordBoundary = body["word_boundary"] as? Bool ?? false
                let limit = (body["limit"] as? NSNumber)?.intValue ?? 20
                return server.onMain {
                    self.guarded {
                        var reply = try self.acts.findControls(query: query, wordBoundary: wordBoundary, limit: limit)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/double_tap"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"target\": \"#12\" | \"x\": 100, \"y\": 200, \"frame\": \"...\"}"], status: 400)
                }
                let target = body["target"] as? String
                let x = (body["x"] as? NSNumber)?.intValue
                let y = (body["y"] as? NSNumber)?.intValue
                guard !(target?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) || (x != nil && y != nil) else {
                    return .json(["ok": false, "error": "double_tap needs target or x/y"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.doubleTapAction(target: target, x: x, y: y, frame: body["frame"] as? String)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/long_press"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"target\": \"#12\" | \"x\": 100, \"y\": 200, \"seconds\": 0.9, \"frame\": \"...\"}"], status: 400)
                }
                let target = body["target"] as? String
                let x = (body["x"] as? NSNumber)?.intValue
                let y = (body["y"] as? NSNumber)?.intValue
                let seconds = (body["seconds"] as? NSNumber)?.doubleValue
                guard !(target?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) || (x != nil && y != nil) else {
                    return .json(["ok": false, "error": "long_press needs target or x/y"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.longPressAction(target: target, x: x, y: y, seconds: seconds, frame: body["frame"] as? String)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/drag"), ("POST", "/swipe"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"from\": \"#12\" | \"from_x\": 100, \"from_y\": 200, \"to\": \"#20\" | \"to_x\": 100, \"to_y\": 400 | \"direction\": \"left\", \"duration\": 0.4, \"frame\": \"...\"}"], status: 400)
                }
                let isSwipe = request.path == "/swipe" || (body["swipe"] as? Bool == true)
                let fromTarget = (body["from"] as? String) ?? (body["target"] as? String)
                let fromX = (body["from_x"] as? NSNumber)?.intValue ?? (body["x"] as? NSNumber)?.intValue
                let fromY = (body["from_y"] as? NSNumber)?.intValue ?? (body["y"] as? NSNumber)?.intValue
                let toTarget = body["to"] as? String
                let toX = (body["to_x"] as? NSNumber)?.intValue
                let toY = (body["to_y"] as? NSNumber)?.intValue
                let dir = body["direction"] as? String
                let duration = (body["duration"] as? NSNumber)?.doubleValue ?? (body["seconds"] as? NSNumber)?.doubleValue
                let hasFrom = !(fromTarget?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) || (fromX != nil && fromY != nil)
                let hasTo = !(toTarget?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) || (toX != nil && toY != nil)
                let hasDir = !(dir?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                guard (isSwipe && hasDir) || (hasFrom && (hasTo || hasDir)) else {
                    return .json(["ok": false, "error": "\(isSwipe ? "swipe" : "drag") needs from + to (or direction for swipe)"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.dragAction(
                            from: fromTarget,
                            fromX: fromX,
                            fromY: fromY,
                            to: toTarget,
                            toX: toX,
                            toY: toY,
                            direction: dir,
                            duration: duration,
                            swipe: isSwipe,
                            frame: body["frame"] as? String
                        )
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/read_value"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"target\": \"#12\" | \"x\": 100, \"y\": 200, \"max_chars\": 16384}"], status: 400)
                }
                let target = body["target"] as? String
                let x = (body["x"] as? NSNumber)?.intValue
                let y = (body["y"] as? NSNumber)?.intValue
                let maxChars = (body["max_chars"] as? NSNumber)?.intValue
                return server.onMain {
                    self.guarded {
                        var reply = try self.acts.readValueAction(target: target, x: x, y: y, maxChars: maxChars)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/home"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.homeAction(frame: body["frame"] as? String)
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/edge_back"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.edgeBackAction(frame: body["frame"] as? String)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/open_app"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let bundleID = body["bundle_id"] as? String else {
                    return .json(["ok": false, "stopped_reason": "invalid_bundle_id", "error": "send {\"bundle_id\": \"com.example.App\"}"], status: 400)
                }
                guard Acts.isValidReverseDNSBundleID(bundleID) else {
                    return .json(["ok": false, "stopped_reason": "invalid_bundle_id", "error": "open_app rejected invalid reverse-DNS bundle_id"], status: 400)
                }
                return server.onMain {
                    if self.halted { return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"]) }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.openAppAction(bundleID: bundleID, frame: body["frame"] as? String)
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/form_fill"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let fields = body["fields"] as? [[String: Any]], !fields.isEmpty, fields.count <= 12 else {
                    return .json(["ok": false, "error": "send {\"fields\": [{\"label\": \"...\", \"value\": \"...\"}], \"frame\": \"...\"} (1..12 fields)"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "filled_count": 0,
                            "total_fields": fields.count,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.formFillAction(fields: fields, frame: body["frame"] as? String)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/screen_delta"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let sinceFrame = body["since_frame"] as? String,
                      !sinceFrame.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "error": "send {\"since_frame\": \"...\", \"max_lines\": 80}"], status: 400)
                }
                let maxLines = (body["max_lines"] as? NSNumber)?.intValue
                return server.onMain {
                    self.guarded {
                        var reply = try self.acts.screenDeltaAction(sinceFrame: sinceFrame, maxLines: maxLines)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/crop_png"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"target\": \"#12\" | \"region\": [x,y,w,h], \"padding\": 8, \"frame\": \"...\"}"], status: 400)
                }
                let target = body["target"] as? String
                let regionArr = (body["region"] as? [NSNumber])?.map(\.intValue)
                let x = (body["x"] as? NSNumber)?.intValue ?? (regionArr?.count == 4 ? regionArr?[0] : nil)
                let y = (body["y"] as? NSNumber)?.intValue ?? (regionArr?.count == 4 ? regionArr?[1] : nil)
                let width = (body["width"] as? NSNumber)?.intValue ?? (regionArr?.count == 4 ? regionArr?[2] : nil)
                let height = (body["height"] as? NSNumber)?.intValue ?? (regionArr?.count == 4 ? regionArr?[3] : nil)
                let padding = (body["padding"] as? NSNumber)?.intValue
                let hasTarget = !(target?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                let hasRect = x != nil && y != nil && (width ?? 0) > 0 && (height ?? 0) > 0
                guard hasTarget || hasRect else {
                    return .json(["ok": false, "error": "crop_png needs target or positive region [x, y, width, height]"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.cropPngAction(
                            target: target,
                            x: x,
                            y: y,
                            width: width,
                            height: height,
                            padding: padding,
                            frame: body["frame"] as? String
                        )
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/collect_list"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"direction\": \"down\"|\"up\", \"max_flicks\": 5, \"max_items\": 80, \"frame\": \"...\"}"], status: 400)
                }
                let dir = (body["direction"] as? String ?? "down").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                guard dir == "down" || dir == "up" else {
                    return .json(["ok": false, "error": "collect_list direction must be down or up"], status: 400)
                }
                let maxFlicks = (body["max_flicks"] as? NSNumber)?.intValue ?? 5
                let maxItems = (body["max_items"] as? NSNumber)?.intValue ?? 80
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "items": [[String: Any]](),
                            "count": 0,
                            "flicks": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Pill.say("working", "Collecting list items")
                        var reply = try self.acts.collectListAction(
                            direction: dir,
                            maxFlicks: maxFlicks,
                            maxItems: maxItems,
                            frame: body["frame"] as? String
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/clipboard_get"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"max_chars\": 4096, \"frame\": \"...\"}"], status: 400)
                }
                let maxChars = (body["max_chars"] as? NSNumber)?.intValue
                return server.onMain {
                    if self.halted {
                        return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.clipboardGetAction(maxChars: maxChars, frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/clipboard_set"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let text = body["text"] as? String, !text.isEmpty, text.count <= 16_384 else {
                    return .json(["ok": false, "error": "send {\"text\": \"...\", \"frame\": \"...\"} (1..16384 chars)"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.clipboardSetAction(text: text, frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/press_keys"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"keys\": [\"select_all\", \"copy\"], \"frame\": \"...\"}"], status: 400)
                }
                let keys: [String]
                if let arr = body["keys"] as? [String], !arr.isEmpty {
                    keys = arr
                } else if let single = body["key"] as? String, !single.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    keys = [single]
                } else {
                    return .json(["ok": false, "error": "press_keys needs keys (1..8 actions) or key"], status: 400)
                }
                guard keys.count <= 8 else {
                    return .json(["ok": false, "error": "press_keys accepts at most 8 key actions"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "executed": [String](),
                            "count": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.pressKeysAction(keys: keys, frame: body["frame"] as? String)
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/assert_screen"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"must_contain\": [...], \"must_not_contain\": [...], \"expected_app\": \"...\"}"], status: 400)
                }
                let mustContain = body["must_contain"] as? [String] ?? []
                let mustNotContain = body["must_not_contain"] as? [String] ?? []
                let expectedApp = body["expected_app"] as? String
                let hasAny = !mustContain.isEmpty || !mustNotContain.isEmpty || !(expectedApp?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                guard hasAny else {
                    return .json(["ok": false, "error": "assert_screen needs must_contain, must_not_contain, or expected_app"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "passed": false,
                            "failed_checks": ["stopped"],
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.assertScreenAction(
                            mustContain: mustContain,
                            mustNotContain: mustNotContain,
                            expectedApp: expectedApp
                        )
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/open_url"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let rawURL = body["url"] as? String,
                      !rawURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "stopped_reason": "unsafe_url", "error": "send {\"url\": \"https://...\", \"frame\": \"...\"}"], status: 400)
                }
                guard Acts.validateSafeOpenURL(rawURL) != nil else {
                    return .json(["ok": false, "stopped_reason": "unsafe_url", "error": "open_url rejected unsafe scheme or private/loopback/metadata host"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json(["ok": false, "stopped_reason": "stopped", "error": "Nothing ran: \(Self.stopped)"])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.openUrlAction(url: rawURL, frame: body["frame"] as? String)
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/read_table"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"max_rows\": 50, \"frame\": \"...\"}"], status: 400)
                }
                let maxRows = (body["max_rows"] as? NSNumber)?.intValue
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "rows": [[String: Any]](),
                            "count": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.readTableAction(maxRows: maxRows, frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/focused_input"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "has_focus": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.focusedInputAction(frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/find_element"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "error": "send {\"query\": \"...\", \"role\": \"...\", \"identifier\": \"...\", \"auto_scroll\": 0..5}"], status: 400)
                }
                let query = body["query"] as? String
                let role = body["role"] as? String
                let identifier = body["identifier"] as? String
                let hasSelector = !(query?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                    || !(role?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                    || !(identifier?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
                guard hasSelector else {
                    return .json(["ok": false, "error": "find_element needs query, role, or identifier"], status: 400)
                }
                let autoScroll = (body["auto_scroll"] as? NSNumber)?.intValue
                if let a = autoScroll, a < 0 || a > 5 {
                    return .json(["ok": false, "error": "find_element auto_scroll must be 0..5"], status: 400)
                }
                let maxMatches = (body["max_matches"] as? NSNumber)?.intValue
                let dir = body["direction"] as? String
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "found": false,
                            "matches": [[String: Any]](),
                            "count": 0,
                            "scrolls_performed": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        var reply = try self.acts.findElementAction(
                            query: query,
                            role: role,
                            identifier: identifier,
                            autoScroll: autoScroll,
                            direction: dir,
                            maxMatches: maxMatches,
                            frame: body["frame"] as? String
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/gesture"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let gesture = body["gesture"] as? String else {
                    return .json(["ok": false, "stopped_reason": "invalid_gesture", "error": "send {\"gesture\": \"double_tap\"|\"long_press\"|\"pinch\", \"element_id\": 12 | \"x\": 100, \"y\": 200}"], status: 400)
                }
                let norm = gesture.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                guard ["double_tap", "long_press", "pinch"].contains(norm) else {
                    return .json(["ok": false, "stopped_reason": "invalid_gesture", "error": "gesture must be double_tap, long_press, or pinch"], status: 400)
                }
                let durationMs = (body["duration_ms"] as? NSNumber)?.intValue
                if norm == "long_press", let d = durationMs, (d < 200 || d > 3_000) {
                    return .json(["ok": false, "stopped_reason": "invalid_params", "error": "long_press duration_ms must be 200..3000"], status: 400)
                }
                let scale = (body["scale"] as? NSNumber)?.doubleValue
                if norm == "pinch", let s = scale, (!s.isFinite || s < 0.25 || s > 4.0) {
                    return .json(["ok": false, "stopped_reason": "invalid_params", "error": "pinch scale must be 0.25..4.0"], status: 400)
                }
                let elementID = (body["element_id"] as? NSNumber)?.intValue
                let target = body["target"] as? String
                let x = (body["x"] as? NSNumber)?.intValue
                let y = (body["y"] as? NSNumber)?.intValue
                let hasTarget = elementID != nil || !(target?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) || (x != nil && y != nil)
                guard norm == "pinch" || hasTarget else {
                    return .json(["ok": false, "stopped_reason": "invalid_params", "error": "\(norm) needs element_id, target, or x/y"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "gesture": norm,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.gestureAction(
                            gesture: norm,
                            elementID: elementID,
                            target: target,
                            x: x,
                            y: y,
                            durationMs: durationMs,
                            scale: scale,
                            frame: body["frame"] as? String
                        )
                        if body["see"] as? Bool == true, let picture = self.acts.seen() { reply["see"] = picture }
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/app_state"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let rawBundleID = body["bundle_id"] as? String,
                      !rawBundleID.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "stopped_reason": "invalid_bundle_id", "error": "send {\"bundle_id\": \"com.example.App\"}"], status: 400)
                }
                let cleanBundle = rawBundleID.trimmingCharacters(in: .whitespacesAndNewlines)
                guard Acts.isValidReverseDNSBundleID(cleanBundle) else {
                    return .json(["ok": false, "stopped_reason": "invalid_bundle_id", "error": "app_state rejected invalid reverse-DNS bundle_id"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "bundle_id": cleanBundle,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.appStateAction(bundleID: cleanBundle)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/read_alerts"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "has_alert": false,
                            "buttons": [[String: Any]](),
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.readAlertsAction(frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/dismiss_alert"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let rawButton = (body["button"] as? String) ?? (body["label"] as? String),
                      !rawButton.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json(["ok": false, "dismissed": false, "stopped_reason": "invalid_params", "error": "send {\"button\": \"Keep Draft\", \"frame\": \"...\"}"], status: 400)
                }
                let button = rawButton.trimmingCharacters(in: .whitespacesAndNewlines)
                if Acts.isDestructiveAlertButton(button) {
                    return .json([
                        "ok": false,
                        "dismissed": false,
                        "button": String(button.prefix(80)),
                        "stopped_reason": "destructive_alert_blocked",
                        "error": "dismiss_alert refused destructive button",
                    ], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "dismissed": false,
                            "button": String(button.prefix(80)),
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.dismissAlertAction(button: button, frame: body["frame"] as? String)
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/read_controls"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "controls": [[String: Any]](),
                            "count": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.readControlsAction(frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/set_control"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] else {
                    return .json(["ok": false, "stopped_reason": "invalid_params", "error": "send {\"element_id\": 5 | \"target\": \"Dark Mode\", \"value\": \"on\" | 0.5 | \"Crisp\" | \"action\": \"increment\"}"], status: 400)
                }
                let elementID = (body["element_id"] as? NSNumber)?.intValue
                let target = body["target"] as? String
                guard elementID != nil || !(target?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true) else {
                    return .json(["ok": false, "stopped_reason": "invalid_params", "error": "set_control needs element_id or target"], status: 400)
                }
                if let t = target, Acts.isSensitiveControlLabel(t) {
                    return .json([
                        "ok": false,
                        "stopped_reason": "sensitive_control_blocked",
                        "error": "set_control refused sensitive control",
                    ], status: 400)
                }
                if let num = body["value"] as? NSNumber,
                   CFGetTypeID(num) != CFBooleanGetTypeID() {
                    let d = num.doubleValue
                    if !d.isFinite || d < 0.0 || d > 1.0 {
                        return .json(["ok": false, "stopped_reason": "invalid_params", "error": "slider value must be in 0.0..1.0"], status: 400)
                    }
                }
                let rawVal = body["value"]
                let stepAct = body["control_action"] as? String ?? body["stepper_action"] as? String
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.setControlAction(
                            elementID: elementID,
                            target: target,
                            rawValue: rawVal,
                            stepperAction: stepAct,
                            frame: body["frame"] as? String
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/device_metrics"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"frame\": \"...\"}"], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.deviceMetricsAction(frame: body["frame"] as? String)
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/press_hardware"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let rawButton = (body["button"] as? String) ?? (body["hardware_button"] as? String),
                      !rawButton.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json([
                        "ok": false,
                        "stopped_reason": "unsafe_hardware_blocked",
                        "error": "send {\"button\": \"volume_up\"|\"volume_down\"|\"home\"|\"app_switcher\", \"frame\": \"...\"}",
                    ], status: 400)
                }
                guard let allowedButton = Acts.normalizeAllowedHardwareButton(rawButton) else {
                    return .json([
                        "ok": false,
                        "button": String(rawButton.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().prefix(40)),
                        "stopped_reason": "unsafe_hardware_blocked",
                        "error": "press_hardware refused unsafe or disallowed hardware button",
                    ], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "button": allowedButton,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.pressHardwareAction(
                            button: allowedButton,
                            frame: body["frame"] as? String
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/set_picker"):
                guard let body = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any],
                      let rawVal = body["value"] as? String,
                      !rawVal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    return .json([
                        "ok": false,
                        "stopped_reason": "invalid_params",
                        "error": "send {\"value\": \"Crisp\", \"wheel_index\": 0, \"target\": \"...\", \"frame\": \"...\"}",
                    ], status: 400)
                }
                let target = body["target"] as? String
                if let t = target, Acts.isSensitivePickerLabel(t) {
                    return .json([
                        "ok": false,
                        "stopped_reason": "sensitive_control_blocked",
                        "error": "set_picker refused sensitive picker target",
                    ], status: 400)
                }
                let wheelIndex = (body["wheel_index"] as? NSNumber)?.intValue
                if let idx = wheelIndex, (idx < 0 || idx > 8) {
                    return .json([
                        "ok": false,
                        "stopped_reason": "invalid_params",
                        "error": "set_picker wheel_index must be 0..8",
                    ], status: 400)
                }
                let elementID = (body["element_id"] as? NSNumber)?.intValue
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    defer { Pill.say(self.halted ? "stopped" : "ready") }
                    return self.guarded {
                        Trace.shared.forget()
                        var reply = try self.acts.setPickerAction(
                            value: rawVal,
                            wheelIndex: wheelIndex,
                            elementID: elementID,
                            target: target,
                            frame: body["frame"] as? String
                        )
                        if self.halted { reply["notes"] = (reply["notes"] as? [String] ?? []) + [Self.stopped] }
                        if let id = body["id"] { reply["id"] = id }
                        return reply
                    }
                }
            case ("POST", "/list_links"):
                let body: [String: Any]
                if request.body.isEmpty {
                    body = [:]
                } else if let parsed = try? JSONSerialization.jsonObject(with: request.body) as? [String: Any] {
                    body = parsed
                } else {
                    return .json(["ok": false, "error": "send {\"max_items\": 50, \"frame\": \"...\"}"], status: 400)
                }
                let maxItems = (body["max_items"] as? NSNumber)?.intValue
                if let m = maxItems, (m < 1 || m > 100) {
                    return .json([
                        "ok": false,
                        "stopped_reason": "invalid_params",
                        "error": "list_links max_items must be 1..100",
                    ], status: 400)
                }
                return server.onMain {
                    if self.halted {
                        return .json([
                            "ok": false,
                            "items": [[String: Any]](),
                            "count": 0,
                            "stopped_reason": "stopped",
                            "error": "Nothing ran: \(Self.stopped)",
                        ])
                    }
                    self.stopAsked = false
                    return self.guarded {
                        var reply = try self.acts.listLinksAction(
                            maxItems: maxItems,
                            frame: body["frame"] as? String
                        )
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
