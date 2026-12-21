import Foundation
import WatchConnectivity

/// The iPhone end of the Apple Watch app (`UF-09` + `UF-17`).
/// Mirrors live state from both local `PilotHands` and Mac `RemoteSession`, and routes
/// wrist actions (`stop`, `pause`, `resume`, `undo`, `confirm`, `say`) immediately to the active target.
final class WatchBridge: NSObject, WCSessionDelegate {
    private var macHeard = Date.distantPast
    private var localHandsActive = false
    private var remoteSession: RemoteSession?

    override init() {
        super.init()
        guard WCSession.isSupported() else { return }
        NotificationCenter.default.addObserver(forName: .handsVoice, object: nil, queue: .main) { [weak self] _ in
            self?.macHeard = Date()
        }
        NotificationCenter.default.addObserver(forName: .handsSays, object: nil, queue: .main) { [weak self] note in
            guard let self else { return }
            let phase = note.userInfo?["phase"] as? String ?? ""
            self.localHandsActive = !phase.isEmpty && phase != "gone"
            self.pushContext(note.userInfo ?? [:])
        }
        NotificationCenter.default.addObserver(forName: .remoteMirror, object: nil, queue: .main) { [weak self] note in
            guard let self, !self.localHandsActive else { return }
            self.pushContext(note.userInfo ?? [:])
        }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    @MainActor func attach(_ session: RemoteSession) {
        remoteSession = session
    }

    private func pushContext(_ info: [AnyHashable: Any]) {
        guard WCSession.default.activationState == .activated, WCSession.default.isWatchAppInstalled else { return }
        var ctx: [String: Any] = [
            "phase": info["phase"] as? String ?? "",
            "line": info["line"] as? String ?? "",
            "can_undo": info["can_undo"] as? Bool ?? false,
        ]
        if let src = info["source"] as? String, !src.isEmpty { ctx["source"] = src }
        if let step = info["step"] as? Int { ctx["step"] = step }
        if let total = info["total"] as? Int { ctx["total"] = total }
        if let pause = info["pause_reason"] as? String, !pause.isEmpty { ctx["pause_reason"] = pause }
        if let ok = info["fleet_ok"] as? Int { ctx["fleet_ok"] = ok }
        if let warn = info["fleet_warn"] as? Int { ctx["fleet_warn"] = warn }
        if let shield = info["privacy_redactions"] as? Int { ctx["privacy_redactions"] = shield }
        if let holdID = info["hold_id"] as? UInt64 { ctx["hold_id"] = Int64(bitPattern: holdID) }
        if let autopsy = info["autopsy_headline"] as? String, !autopsy.isEmpty { ctx["autopsy_headline"] = autopsy }
        if let accent = info["autopsy_accent"] as? String, !accent.isEmpty { ctx["autopsy_accent"] = accent }
        if let shieldBadge = info["focus_shield_badge"] as? String, !shieldBadge.isEmpty { ctx["focus_shield_badge"] = shieldBadge }
        if let rid = info["top_recipe_id"] as? String, !rid.isEmpty { ctx["top_recipe_id"] = rid }
        if let rtitle = info["top_recipe_title"] as? String, !rtitle.isEmpty { ctx["top_recipe_title"] = rtitle }
        if let cont = info["continuity_badge"] as? String, !cont.isEmpty { ctx["continuity_badge"] = cont }
        if let fNode = info["fleet_heal_node"] as? String, !fNode.isEmpty { ctx["fleet_heal_node"] = fNode }
        if let fHead = info["fleet_heal_headline"] as? String, !fHead.isEmpty { ctx["fleet_heal_headline"] = fHead }
        if let fCta = info["fleet_heal_cta"] as? String, !fCta.isEmpty { ctx["fleet_heal_cta"] = fCta }
        if let fPal = info["fleet_heal_palette"] as? String, !fPal.isEmpty { ctx["fleet_heal_palette"] = fPal }
        if let vBadge = info["voice_partial_badge"] as? String, !vBadge.isEmpty { ctx["voice_partial_badge"] = vBadge }
        if let vPal = info["voice_partial_palette"] as? String, !vPal.isEmpty { ctx["voice_partial_palette"] = vPal }
        if let sBadge = info["local_speed_badge"] as? String, !sBadge.isEmpty { ctx["local_speed_badge"] = sBadge }
        if let sPal = info["local_speed_palette"] as? String, !sPal.isEmpty { ctx["local_speed_palette"] = sPal }
        if let gBadge = info["game_shield_badge"] as? String, !gBadge.isEmpty { ctx["game_shield_badge"] = gBadge }
        if let dID = info["goal_digest_id"] as? String, !dID.isEmpty { ctx["goal_digest_id"] = dID }
        if let dHead = info["goal_digest_headline"] as? String, !dHead.isEmpty { ctx["goal_digest_headline"] = dHead }
        if let dSum = info["goal_digest_summary"] as? String, !dSum.isEmpty { ctx["goal_digest_summary"] = dSum }
        if let dMuted = info["goal_digest_muted"] as? Bool { ctx["goal_digest_muted"] = dMuted }
        if let dUndo = info["goal_digest_can_undo"] as? Bool { ctx["goal_digest_can_undo"] = dUndo }
        if let dZero = info["goal_digest_zero_tok"] as? Bool { ctx["goal_digest_zero_tok"] = dZero }
        if let dPal = info["goal_digest_palette"] as? String, !dPal.isEmpty { ctx["goal_digest_palette"] = dPal }
        if let cdBadge = info["change_diff_badge"] as? String, !cdBadge.isEmpty { ctx["change_diff_badge"] = cdBadge }
        if let cdRev = info["change_diff_reversible"] as? Int { ctx["change_diff_reversible"] = cdRev }
        if let drState = info["duplex_rail_state"] as? String, !drState.isEmpty { ctx["duplex_rail_state"] = drState }
        if let drLabel = info["duplex_rail_label"] as? String, !drLabel.isEmpty { ctx["duplex_rail_label"] = drLabel }
        if let drPal = info["duplex_rail_palette"] as? String, !drPal.isEmpty { ctx["duplex_rail_palette"] = drPal }
        if let drHeld = info["duplex_rail_held"] as? Bool { ctx["duplex_rail_held"] = drHeld }
        if let gBadge = info["growth_badge"] as? String, !gBadge.isEmpty { ctx["growth_badge"] = gBadge }
        if let gPct = info["growth_savings_pct"] as? Int { ctx["growth_savings_pct"] = gPct }
        if let gPal = info["growth_palette"] as? String, !gPal.isEmpty { ctx["growth_palette"] = gPal }
        if let pBadge = info["privacy_drawer_badge"] as? String, !pBadge.isEmpty { ctx["privacy_drawer_badge"] = pBadge }
        if let pZero = info["privacy_zero_retention"] as? Bool { ctx["privacy_zero_retention"] = pZero }
        if let pPal = info["privacy_palette"] as? String, !pPal.isEmpty { ctx["privacy_palette"] = pPal }
        if let mBadge = info["model_switcher_badge"] as? String, !mBadge.isEmpty { ctx["model_switcher_badge"] = mBadge }
        if let mEffort = info["model_effort_tier"] as? String, !mEffort.isEmpty { ctx["model_effort_tier"] = mEffort }
        if let mPal = info["model_switcher_palette"] as? String, !mPal.isEmpty { ctx["model_switcher_palette"] = mPal }
        if let sBadge = info["stream_health_badge"] as? String, !sBadge.isEmpty { ctx["stream_health_badge"] = sBadge }
        if let sQual = info["stream_quality_tier"] as? String, !sQual.isEmpty { ctx["stream_quality_tier"] = sQual }
        if let sPaused = info["stream_paused"] as? Bool { ctx["stream_paused"] = sPaused }
        if let sPal = info["stream_palette"] as? String, !sPal.isEmpty { ctx["stream_palette"] = sPal }
        if let tBadge = info["timeline_badge"] as? String, !tBadge.isEmpty { ctx["timeline_badge"] = tBadge }
        if let tBlock = info["timeline_blocked_id"] as? String { ctx["timeline_blocked_id"] = tBlock }
        if let tCommit = info["timeline_blocked_committing"] as? Bool { ctx["timeline_blocked_committing"] = tCommit }
        if let tPal = info["timeline_palette"] as? String, !tPal.isEmpty { ctx["timeline_palette"] = tPal }
        try? WCSession.default.updateApplicationContext(ctx)
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any], replyHandler: @escaping ([String: Any]) -> Void) {
        DispatchQueue.main.async {
            if message["stop"] != nil {
                NotificationCenter.default.post(name: .handsStop, object: nil)
                Task { @MainActor in self.remoteSession?.stop() }
                replyHandler(["phase": "stopped", "note": "Stopped"])
            } else if message["pause"] != nil {
                NotificationCenter.default.post(name: .handsPause, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.pause) }
                replyHandler(["phase": "paused", "note": "Paused"])
            } else if message["resume"] != nil {
                NotificationCenter.default.post(name: .handsResume, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.resume) }
                replyHandler(["phase": "ready", "note": "Resumed"])
            } else if message["undo"] != nil {
                NotificationCenter.default.post(name: .handsUndo, object: nil)
                Task { @MainActor in self.remoteSession?.sendQuickCommand(.undo) }
                replyHandler(["note": "Undo requested"])
            } else if let rawHold = message["confirm"] as? NSNumber {
                let holdID = rawHold.uint64Value
                NotificationCenter.default.post(name: .handsAnswer, object: nil, userInfo: ["go": true, "hold_id": holdID])
                Task { @MainActor in self.remoteSession?.confirmActiveCountdown(holdID: holdID > 0 ? holdID : nil) }
                replyHandler(["phase": "working", "note": "Confirmed"])
            } else if let nodeID = message["reconnect_peer"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.reconnectFleetPeer(nodeID)
                        replyHandler(["note": "Reconnecting \(nodeID)..."])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if message["privacy_wipe"] != nil {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.wipePrivacySession()
                        replyHandler(["note": "Session wiped"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let zr = message["toggle_zero_retention"] as? Bool {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.toggleZeroRetention(zr)
                        replyHandler(["note": zr ? "Zero-Retention on" : "Zero-Retention off"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let routeID = message["select_model_route"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.selectModelRoute(routeID)
                        replyHandler(["note": "Model switched"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let tier = message["set_effort_tier"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.setEffortTier(tier)
                        replyHandler(["note": "Effort: \(tier)"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let qual = message["set_stream_quality"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.setStreamQuality(qual)
                        replyHandler(["note": "Quality: \(qual)"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let pauseScreen = message["pause_screen_stream"] as? Bool {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.toggleScreenStreamPaused(pauseScreen)
                        replyHandler(["note": pauseScreen ? "Screen paused" : "Screen resumed"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let stepID = message["retry_last_step"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.retryBlockedStepByID(stepID)
                        replyHandler(["note": "Retry sent"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let stepID = message["skip_blocked_step"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.skipBlockedStep(stepID)
                        replyHandler(["note": "Skipped step"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let approve = message["approve_commit_gate"] as? [String: Any],
                      let gateID = approve["gate_id"] as? String,
                      let holdMs = (approve["hold_ms"] as? NSNumber)?.intValue {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        if holdMs >= CommitGatePreviewArbiter.minHoldMs {
                            remote.approveCommitGate(gateID: gateID, heldMs: holdMs)
                            replyHandler(["note": "Confirmed step"])
                        } else {
                            replyHandler(["note": "Hold longer to confirm"])
                        }
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let gateID = message["deny_commit_gate"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.denyCommitGate(gateID: gateID)
                        replyHandler(["note": "Canceled step"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let localFirst = message["set_local_first_mode"] as? Bool {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.toggleLocalFirstMode(localFirst)
                        replyHandler(["note": localFirst ? "Local First on" : "Cloud helper on"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if message["barge_in"] != nil {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.triggerBargeIn()
                        replyHandler(["note": "Interrupted step"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if message["hold_commit"] != nil {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        remote.holdCommittingStep()
                        replyHandler(["note": "Holding Send/Buy"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if message["undo_all"] != nil {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online, remote.status?.changeDiff?.canUndoAll == true {
                        remote.undoAllChanges()
                        replyHandler(["note": "Undoing reversible changes"])
                    } else {
                        replyHandler(["note": "Nothing reversible to undo"])
                    }
                }
            } else if let digestGoalID = message["replay_digest"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online,
                       let digest = remote.status?.goalDigest,
                       digestGoalID.isEmpty || digest.goalID == digestGoalID {
                        remote.replayGoalDigest(digest)
                        replyHandler(["phase": "working", "note": "Replaying goal"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let recipeID = message["run_recipe"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online,
                       let recipe = remote.status?.pinnedRecipes?.first(where: { $0.recipeID == recipeID }) {
                        remote.launchPinnedRecipe(recipe)
                        replyHandler(["phase": "working", "note": "Running \(recipe.title)"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let goalText = message["launch_goal"] as? String {
                Task { @MainActor in
                    if let remote = self.remoteSession, remote.online {
                        let launched = remote.launchMacGoal(goalText, origin: .appleWatch)
                        replyHandler(launched
                            ? ["phase": "working", "note": "Mac goal started"]
                            : ["note": "Say a full goal to start"])
                    } else {
                        replyHandler(["note": "Open Pilot Remote on your iPhone"])
                    }
                }
            } else if let words = message["say"] as? String {
                let localListening = -self.macHeard.timeIntervalSinceNow < 4
                if self.localHandsActive || localListening {
                    NotificationCenter.default.post(name: .handsHeard, object: nil, userInfo: [
                        "id": Int(Date().timeIntervalSince1970), "text": words, "final": true,
                    ])
                    replyHandler(["note": "Sent to phone"])
                } else {
                    Task { @MainActor in
                        if let remote = self.remoteSession, remote.online {
                            remote.sendQuickCommand(.quickSteer(words))
                            replyHandler(["note": "Sent to Mac"])
                        } else {
                            replyHandler(["note": "Open Pilot Remote on your iPhone"])
                        }
                    }
                }
            }
        }
    }

    func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {}
    func sessionDidBecomeInactive(_ session: WCSession) {}
    func sessionDidDeactivate(_ session: WCSession) { session.activate() }
}
