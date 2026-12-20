import AppKit
import Foundation

/// Idle-only recent completed goal receipt row (`UF-13`).
struct RecentGoalReceipt: Equatable {
    let goalId: String
    let label: String
    let badge: String
    let canReveal: Bool
    let canZeroTokenReplay: Bool
    let replayNeedsCountdown: Bool

    static func parseList(_ raw: Any?) -> [RecentGoalReceipt] {
        guard let arr = raw as? [[String: Any]] else { return [] }
        return arr.prefix(5).compactMap { item in
            guard let id = item["goal_id"] as? String, !id.isEmpty,
                  let label = item["label"] as? String, !label.isEmpty else { return nil }
            return RecentGoalReceipt(
                goalId: id,
                label: String(label.prefix(56)),
                badge: item["badge"] as? String ?? "Done",
                canReveal: item["can_reveal"] as? Bool ?? false,
                canZeroTokenReplay: item["can_zero_token_replay"] as? Bool ?? false,
                replayNeedsCountdown: item["replay_needs_countdown"] as? Bool ?? false
            )
        }
    }
}

/// Parsed plain-English Failure Autopsy & One-Click Self-Repair Card (`UF-23`).
/// Matches `src/pilot/failure_autopsy.rs` and `phone/Shared/RemoteQuickControl.swift`.
struct FailureAutopsyViewModel: Equatable {
    let category: String
    let headline: String
    let action: String
    let actionLabel: String
    let accent: String
    let autoRepairAllowed: Bool
    let redactedDebug: String

    var paletteColor: NSColor {
        switch accent {
        case "pilotRose": return .pilotRose
        case "pilotSky": return .pilotSky
        default: return .pilotViolet
        }
    }

    static func parse(_ raw: Any?) -> FailureAutopsyViewModel? {
        guard let dict = raw as? [String: Any],
              let category = dict["category"] as? String, !category.isEmpty,
              let headline = dict["headline"] as? String, !headline.isEmpty,
              let action = dict["action"] as? String, !action.isEmpty,
              let actionLabel = dict["action_label"] as? String, !actionLabel.isEmpty else {
            return nil
        }
        let rawAccent = dict["accent"] as? String ?? "pilotViolet"
        let safeAccent = ["pilotSky", "pilotViolet", "pilotRose"].contains(rawAccent) ? rawAccent : "pilotViolet"
        let committing = category == "committing_safety_pause"
        let allowed = committing ? false : (dict["auto_repair_allowed"] as? Bool ?? false)
        let debug = dict["redacted_debug"] as? String ?? ""
        return FailureAutopsyViewModel(
            category: category,
            headline: String(headline.prefix(68)),
            action: action,
            actionLabel: String(actionLabel.prefix(28)),
            accent: safeAccent,
            autoRepairAllowed: allowed,
            redactedDebug: String(debug.prefix(220))
        )
    }
}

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
    var recentGoals: [RecentGoalReceipt] = []
    var privacyRedactions: Int = 0
    var canUndo: Bool = false
    var undoResult: String? = nil
    var fleet: [FleetNodeHealth] = []
    var efficiencyFooter: String = ""
    var weeklyBadge: String = ""
    var receiptMarkdown: String = ""
    var midRunConstraints: [String] = []
    var failureAutopsy: FailureAutopsyViewModel? = nil
    var pinnedRecipes: [RemotePinnedRecipe] = []
    var sessionContinuity: RemoteSessionContinuity? = nil
    var gameShield: RemoteGameShieldStatus? = nil
    var fleetHealCards: [RemoteFleetHealCard] = []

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
        st.fleet = FleetNodeHealth.parseList(packet["fleet"])
        if let eff = packet["efficiency"] as? [String: Any] {
            if let footer = eff["footer"] as? String {
                st.efficiencyFooter = String(footer.prefix(68))
            }
            if let badge = eff["weekly_badge"] as? String {
                st.weeklyBadge = String(badge.prefix(68))
            }
        }
        if let md = packet["receipt_md"] as? String {
            st.receiptMarkdown = md
        }
        if let ge = packet["goal_editor"] as? [String: Any],
           let rules = ge["mid_run_constraints"] as? [String] {
            st.midRunConstraints = Array(rules.prefix(6))
        }
        st.failureAutopsy = FailureAutopsyViewModel.parse(packet["failure_autopsy"])
        st.pinnedRecipes = GoalRecipeGuard.parseRecipes(packet["pinned_recipes"] ?? packet["goal_recipes"])
        if let rawCont = packet["session_continuity"] as? [String: Any] {
            st.sessionContinuity = SessionContinuityBroker.parseCard(rawCont)
        }
        st.gameShield = GameShieldParser.parse(packet)
        st.fleetHealCards = FleetAutoHealManager.parseHealCards(packet["fleet_auto_heal"])
        st.recentGoals = st.hasActiveGoal ? [] : RecentGoalReceipt.parseList(packet["recent_goals"])
        return st
    }
}

/// Non-activating Liquid Glass Goal Timeline & TimeScrub Proof Drawer (`UF-01`).
/// Strictly uses Pip's trans Liquid Glass palette (`pilotSky`, `pilotRose`,
/// `pilotViolet`, `pilotInk`, `pilotText`, `pilotSecondary`): zero yellow/amber
/// and zero blocking approval popups.
@MainActor final class GoalTimelinePanel: Glass {
    private static let panelWidth: CGFloat = 336
    private static let panelHeight: CGFloat = 282

    var onUndo: (() -> Void)?
    var onPauseResume: (() -> Void)?
    var onSelectFleetNode: ((String) -> Void)?
    var onReplayGoal: ((String) -> Void)?
    var onInjectConstraint: ((String) -> Void)?
    var onAutopsyRepair: ((FailureAutopsyViewModel) -> Void)?
    var onLaunchRecipe: ((RemotePinnedRecipe) -> Void)?
    var onHandoffSession: ((String) -> Void)?
    var onReconnectFleetPeer: ((String) -> Void)?

    private(set) var current = GoalProgressState()
    private var recentDrawerExpanded = false
    private var recipesDrawerExpanded = false
    private var ruleEditorVisible = false

    private final class FlippedView: NSView { override var isFlipped: Bool { true } }
    private let root = FlippedView(frame: CGRect(x: 0, y: 0, width: panelWidth, height: panelHeight))
    private let frost = Frost(radius: 16, tint: NSColor.pilotInk.withAlphaComponent(0.72))
    private let titleLabel = NSTextField(labelWithString: "Goal Timeline")
    private let metaLabel = NSTextField(labelWithString: "Ready")
    private let shieldBadge = NSTextField(labelWithString: "")
    private let pauseBanner = NSTextField(labelWithString: "")
    private let autopsyActionButton = NSButton(title: "Review Step", target: nil, action: nil)
    private var proofRows: [NSTextField] = []
    private var recentGoalRows: [NSTextField] = []
    private var recentReplayButtons: [NSButton] = []
    private var recipeRows: [NSTextField] = []
    private var recipeLaunchButtons: [NSButton] = []
    private let fleetStrip = NSTextField(labelWithString: "")
    private let fleetActionButton = NSButton(title: "Copy Fix", target: nil, action: nil)
    private let efficiencyLabel = NSTextField(labelWithString: "")
    private let undoButton = NSButton(title: "Undo", target: nil, action: nil)
    private let pauseButton = NSButton(title: "Pause", target: nil, action: nil)
    private let recipesDrawerButton = NSButton(title: "Recipes", target: nil, action: nil)
    private let receiptButton = NSButton(title: "Receipt", target: nil, action: nil)
    private let recentDrawerButton = NSButton(title: "Recent", target: nil, action: nil)
    private let addRuleButton = NSButton(title: "+ Rule", target: nil, action: nil)
    private let ruleInputField = NSTextField(string: "")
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

        pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 134, height: 20)
        pauseBanner.font = .systemFont(ofSize: 12, weight: .semibold)
        pauseBanner.textColor = .pilotRose
        pauseBanner.lineBreakMode = .byTruncatingTail
        frost.face.addSubview(pauseBanner)

        autopsyActionButton.frame = CGRect(x: Self.panelWidth - 116, y: 52, width: 102, height: 22)
        autopsyActionButton.bezelStyle = .rounded
        autopsyActionButton.font = .systemFont(ofSize: 10, weight: .medium)
        autopsyActionButton.contentTintColor = .pilotViolet
        autopsyActionButton.target = self
        autopsyActionButton.action = #selector(hitAutopsyRepair)
        autopsyActionButton.isHidden = true
        frost.face.addSubview(autopsyActionButton)

        for i in 0..<4 {
            let row = NSTextField(labelWithString: "")
            row.frame = CGRect(x: 14, y: CGFloat(80 + i * 26), width: Self.panelWidth - 28, height: 20)
            row.font = .systemFont(ofSize: 11.5, weight: .regular)
            row.textColor = .pilotPale
            row.lineBreakMode = .byTruncatingTail
            frost.face.addSubview(row)
            proofRows.append(row)
        }

        for i in 0..<5 {
            let row = NSTextField(labelWithString: "")
            row.frame = CGRect(x: 14, y: CGFloat(78 + i * 22), width: 214, height: 18)
            row.font = .systemFont(ofSize: 11, weight: .regular)
            row.textColor = .pilotPale
            row.lineBreakMode = .byTruncatingTail
            row.isHidden = true
            frost.face.addSubview(row)
            recentGoalRows.append(row)

            let btn = NSButton(title: "Replay (0 tok)", target: self, action: #selector(hitReplayGoal(_:)))
            btn.frame = CGRect(x: 232, y: CGFloat(76 + i * 22), width: 90, height: 20)
            btn.bezelStyle = .rounded
            btn.font = .systemFont(ofSize: 10, weight: .medium)
            btn.contentTintColor = .pilotSky
            btn.tag = i
            btn.isHidden = true
            frost.face.addSubview(btn)
            recentReplayButtons.append(btn)

            let rRow = NSTextField(labelWithString: "")
            rRow.frame = CGRect(x: 14, y: CGFloat(78 + i * 22), width: 214, height: 18)
            rRow.font = .systemFont(ofSize: 11, weight: .regular)
            rRow.textColor = .pilotPale
            rRow.lineBreakMode = .byTruncatingTail
            rRow.isHidden = true
            frost.face.addSubview(rRow)
            recipeRows.append(rRow)

            let rBtn = NSButton(title: "Run (0 tok)", target: self, action: #selector(hitLaunchRecipe(_:)))
            rBtn.frame = CGRect(x: 232, y: CGFloat(76 + i * 22), width: 90, height: 20)
            rBtn.bezelStyle = .rounded
            rBtn.font = .systemFont(ofSize: 10, weight: .medium)
            rBtn.contentTintColor = .pilotSky
            rBtn.tag = i
            rBtn.isHidden = true
            frost.face.addSubview(rBtn)
            recipeLaunchButtons.append(rBtn)
        }

        fleetStrip.frame = CGRect(x: 14, y: Self.panelHeight - 84, width: Self.panelWidth - 112, height: 18)
        fleetStrip.font = .systemFont(ofSize: 11, weight: .medium)
        fleetStrip.textColor = .pilotSky
        fleetStrip.lineBreakMode = .byTruncatingTail
        frost.face.addSubview(fleetStrip)

        fleetActionButton.frame = CGRect(x: Self.panelWidth - 94, y: Self.panelHeight - 86, width: 80, height: 22)
        fleetActionButton.bezelStyle = .rounded
        fleetActionButton.font = .systemFont(ofSize: 10.5, weight: .medium)
        fleetActionButton.contentTintColor = .pilotViolet
        fleetActionButton.target = self
        fleetActionButton.action = #selector(hitFleetAction)
        fleetActionButton.isHidden = true
        frost.face.addSubview(fleetActionButton)

        efficiencyLabel.frame = CGRect(x: 14, y: Self.panelHeight - 62, width: Self.panelWidth - 28, height: 16)
        efficiencyLabel.font = .monospacedDigitSystemFont(ofSize: 10.5, weight: .medium)
        efficiencyLabel.textColor = .pilotSecondary
        efficiencyLabel.lineBreakMode = .byTruncatingTail
        efficiencyLabel.isHidden = true
        frost.face.addSubview(efficiencyLabel)

        undoButton.frame = CGRect(x: 14, y: Self.panelHeight - 38, width: 66, height: 24)
        undoButton.bezelStyle = .rounded
        undoButton.font = .systemFont(ofSize: 11, weight: .medium)
        undoButton.contentTintColor = .pilotSky
        undoButton.target = self
        undoButton.action = #selector(hitUndo)
        frost.face.addSubview(undoButton)

        pauseButton.frame = CGRect(x: 86, y: Self.panelHeight - 38, width: 72, height: 24)
        pauseButton.bezelStyle = .rounded
        pauseButton.font = .systemFont(ofSize: 11, weight: .medium)
        pauseButton.contentTintColor = .pilotRose
        pauseButton.target = self
        pauseButton.action = #selector(hitPauseResume)
        frost.face.addSubview(pauseButton)

        recipesDrawerButton.frame = CGRect(x: 86, y: Self.panelHeight - 38, width: 72, height: 24)
        recipesDrawerButton.bezelStyle = .rounded
        recipesDrawerButton.font = .systemFont(ofSize: 11, weight: .medium)
        recipesDrawerButton.contentTintColor = .pilotSky
        recipesDrawerButton.toolTip = "Pinned 1-tap zero-token goal recipes and local schedules"
        recipesDrawerButton.target = self
        recipesDrawerButton.action = #selector(hitToggleRecipesDrawer)
        recipesDrawerButton.isHidden = true
        frost.face.addSubview(recipesDrawerButton)

        receiptButton.frame = CGRect(x: 164, y: Self.panelHeight - 38, width: 74, height: 24)
        receiptButton.bezelStyle = .rounded
        receiptButton.font = .systemFont(ofSize: 11, weight: .medium)
        receiptButton.contentTintColor = .pilotViolet
        receiptButton.toolTip = "Copy redacted pure-ASCII Markdown run receipt"
        receiptButton.target = self
        receiptButton.action = #selector(hitCopyReceipt)
        frost.face.addSubview(receiptButton)

        recentDrawerButton.frame = CGRect(x: 244, y: Self.panelHeight - 38, width: 78, height: 24)
        recentDrawerButton.bezelStyle = .rounded
        recentDrawerButton.font = .systemFont(ofSize: 11, weight: .medium)
        recentDrawerButton.contentTintColor = .pilotViolet
        recentDrawerButton.target = self
        recentDrawerButton.action = #selector(hitToggleRecentDrawer)
        recentDrawerButton.isHidden = true
        frost.face.addSubview(recentDrawerButton)

        addRuleButton.frame = CGRect(x: 244, y: Self.panelHeight - 38, width: 78, height: 24)
        addRuleButton.bezelStyle = .rounded
        addRuleButton.font = .systemFont(ofSize: 11, weight: .medium)
        addRuleButton.contentTintColor = .pilotSky
        addRuleButton.toolTip = "Inject a mid-run constraint without canceling the goal"
        addRuleButton.target = self
        addRuleButton.action = #selector(hitToggleRuleEditor)
        addRuleButton.isHidden = true
        frost.face.addSubview(addRuleButton)

        ruleInputField.frame = CGRect(x: 14, y: 52, width: Self.panelWidth - 28, height: 22)
        ruleInputField.font = .systemFont(ofSize: 11.5, weight: .regular)
        ruleInputField.placeholderString = "Add mid-run rule (Enter to apply)"
        ruleInputField.textColor = .pilotText
        ruleInputField.drawsBackground = true
        ruleInputField.backgroundColor = NSColor.pilotInk.withAlphaComponent(0.9)
        ruleInputField.isBezeled = true
        ruleInputField.bezelStyle = .roundedBezel
        ruleInputField.target = self
        ruleInputField.action = #selector(submitRuleInput)
        ruleInputField.isHidden = true
        frost.face.addSubview(ruleInputField)
    }

    @objc private func hitUndo() { onUndo?() }
    @objc private func hitPauseResume() { onPauseResume?() }
    @objc private func hitAutopsyRepair() {
        guard let card = current.failureAutopsy else { return }
        if card.action == "copy_redacted_debug" {
            let note = card.redactedDebug.isEmpty ? card.headline : card.redactedDebug
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(note, forType: .string)
            pauseBanner.stringValue = "Copied safe debug note"
            pauseBanner.textColor = .pilotSky
            pauseBanner.isHidden = false
            return
        }
        onAutopsyRepair?(card)
    }
    @objc private func hitToggleRuleEditor() {
        guard current.hasActiveGoal else {
            ruleEditorVisible = false
            ruleInputField.isHidden = true
            return
        }
        ruleEditorVisible.toggle()
        ruleInputField.isHidden = !ruleEditorVisible
        if ruleEditorVisible {
            makeFirstResponder(ruleInputField)
        }
        render()
    }
    @objc private func submitRuleInput() {
        let trimmed = ruleInputField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        ruleInputField.stringValue = ""
        ruleEditorVisible = false
        ruleInputField.isHidden = true
        guard !trimmed.isEmpty else {
            render()
            return
        }
        onInjectConstraint?(trimmed)
        pauseBanner.stringValue = "Rule added: \(String(trimmed.prefix(38)))"
        pauseBanner.textColor = .pilotSky
        pauseBanner.isHidden = false
    }

    private static func containsSkSecret(_ tok: String) -> Bool {
        let bytes = Array(tok.utf8)
        guard bytes.count >= 3 else { return false }
        for i in 0...(bytes.count - 3) {
            if bytes[i] == 115 && bytes[i + 1] == 107 && bytes[i + 2] == 45 {
                if i == 0 { return true }
                let prev = bytes[i - 1]
                let isAlnum = (prev >= 48 && prev <= 57) || (prev >= 65 && prev <= 90) || (prev >= 97 && prev <= 122)
                if !isAlnum { return true }
            }
        }
        return false
    }

    private static func isFallbackSecret(_ tok: String) -> Bool {
        let low = tok.lowercased()
        return containsSkSecret(tok)
            || tok.contains("AIza")
            || tok.contains("ghp_")
            || tok.contains("gho_")
            || tok.contains("xoxb-")
            || tok.contains("xoxp-")
            || low.contains("token=")
            || low.contains("secret=")
            || low.contains("api_key=")
            || low.contains("apikey=")
            || low.contains("password=")
            || low.contains(".ts.net")
    }

    private static func isFallbackEmail(_ tok: String) -> Bool {
        let trimChars = CharacterSet(charactersIn: "<>\"',.;)()")
        var t = tok.trimmingCharacters(in: trimChars)
        if t.lowercased().hasPrefix("mailto:") {
            t = String(t.dropFirst(7))
        }
        let parts = t.split(separator: "@", omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[0].isEmpty else { return false }
        let dom = parts[1]
        return dom.contains(".") && !dom.hasPrefix(".") && !dom.hasSuffix(".")
    }

    private static func isFallbackIPv4(_ tok: String) -> Bool {
        let trimChars = CharacterSet(charactersIn: "\"',;)(:<>")
        var t = tok.trimmingCharacters(in: trimChars)
        let low = t.lowercased()
        if low.hasPrefix("https://") {
            t = String(t.dropFirst(8))
        } else if low.hasPrefix("http://") {
            t = String(t.dropFirst(7))
        }
        let hostPort = t.split(whereSeparator: { $0 == "/" || $0 == "?" || $0 == "#" }).first.map(String.init) ?? t
        let base = hostPort.split(separator: ":").first.map(String.init) ?? hostPort
        let parts = base.split(separator: ".", omittingEmptySubsequences: false)
        return parts.count == 4 && parts.allSatisfy { UInt8($0) != nil }
    }

    private static func redactFallbackHomePaths(_ tok: String) -> String {
        var cur = tok
        for _ in 0..<16 {
            var changed = false
            for marker in ["/Users/", "/home/"] {
                if let range = cur.range(of: marker) {
                    let prefix = cur[..<range.lowerBound]
                    let after = cur[range.upperBound...]
                    if let delim = after.firstIndex(where: { "/:;,\"')]".contains($0) }) {
                        cur = "\(prefix)~\(after[delim...])"
                    } else {
                        cur = "\(prefix)~"
                    }
                    changed = true
                    break
                }
            }
            if changed { continue }
            if let range = cur.range(of: "c:\\users\\", options: .caseInsensitive) {
                let prefix = cur[..<range.lowerBound]
                let after = cur[range.upperBound...]
                if let delim = after.firstIndex(where: { "\\/;,\"')]".contains($0) }) {
                    cur = "\(prefix)~\(after[delim...])"
                } else {
                    cur = "\(prefix)~"
                }
                continue
            }
            break
        }
        return cur
    }

    static func redactFallbackReceipt(_ raw: String) -> String {
        let words = raw.split(whereSeparator: { $0.isWhitespace }).map(String.init)
        var out: [String] = []
        var redactNext = false
        for w in words {
            if redactNext {
                out.append("<redacted>")
                redactNext = false
                continue
            }
            let stripped = w.trimmingCharacters(in: CharacterSet(charactersIn: "\"'(["))
            if stripped.caseInsensitiveCompare("bearer") == .orderedSame {
                out.append("Bearer")
                redactNext = true
                continue
            }
            let cleaned: String
            if isFallbackSecret(w) {
                cleaned = "<redacted>"
            } else if isFallbackEmail(w) {
                cleaned = "<email>"
            } else if isFallbackIPv4(w) {
                cleaned = "<ip>"
            } else {
                let homeScrubbed = redactFallbackHomePaths(w)
                cleaned = String(homeScrubbed.unicodeScalars.filter { $0.isASCII && $0.value >= 32 })
            }
            out.append(cleaned)
        }
        return out.joined(separator: " ")
    }

    @objc private func hitCopyReceipt() {
        let md: String
        if !current.receiptMarkdown.isEmpty {
            md = current.receiptMarkdown
        } else {
            let cleanTitle = Self.redactFallbackReceipt(current.title)
            let cleanState = Self.redactFallbackReceipt(current.state)
            let savings = current.weeklyBadge.isEmpty
                ? "7d: 0 tok saved | 0% free | 0s saved"
                : Self.redactFallbackReceipt(current.weeklyBadge)
            md = "# CircuitPaw Pilot Receipt: \(cleanTitle)\n\n- Status: \(cleanState) (\(current.step)/\(current.total) steps in \(current.elapsedSeconds)s)\n- 7-Day Savings: \(savings)\n"
        }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(md, forType: .string)
        pauseBanner.stringValue = "Copied redacted receipt"
        pauseBanner.textColor = .pilotSky
        pauseBanner.isHidden = false
    }
    @objc private func hitToggleRecentDrawer() {
        guard !current.hasActiveGoal && !current.recentGoals.isEmpty else {
            recentDrawerExpanded = false
            render()
            return
        }
        recentDrawerExpanded.toggle()
        if recentDrawerExpanded {
            recipesDrawerExpanded = false
        }
        render()
    }
    @objc private func hitToggleRecipesDrawer() {
        guard !current.hasActiveGoal && !current.pinnedRecipes.isEmpty else {
            recipesDrawerExpanded = false
            render()
            return
        }
        recipesDrawerExpanded.toggle()
        if recipesDrawerExpanded {
            recentDrawerExpanded = false
        }
        render()
    }
    @objc private func hitLaunchRecipe(_ sender: NSButton) {
        let idx = sender.tag
        guard idx >= 0 && idx < current.pinnedRecipes.count else { return }
        let card = current.pinnedRecipes[idx]
        guard !card.quarantined else { return }
        onLaunchRecipe?(card)
        pauseBanner.stringValue = card.requiresConfirmAt != nil
            ? "Countdown required: \(card.title)"
            : "Running recipe: \(card.title)"
        pauseBanner.textColor = card.requiresConfirmAt != nil ? .pilotViolet : .pilotSky
        pauseBanner.isHidden = false
    }
    @objc private func hitReplayGoal(_ sender: NSButton) {
        let idx = sender.tag
        guard idx >= 0 && idx < current.recentGoals.count else { return }
        let receipt = current.recentGoals[idx]
        guard receipt.canZeroTokenReplay else { return }
        onReplayGoal?(receipt.goalId)
    }
    private func hitFleetActionTarget() -> String? {
        if let cont = current.sessionContinuity, let firstTarget = cont.availableTargets.first {
            return firstTarget
        }
        return nil
    }

    @objc private func hitFleetAction() {
        if let heal = current.fleetHealCards.first(where: { !$0.isHealthy }) {
            if heal.action == .reconnectNow {
                onReconnectFleetPeer?(heal.nodeID)
                pauseBanner.stringValue = "Reconnecting \(heal.nodeID)"
                pauseBanner.textColor = .pilotViolet
                pauseBanner.isHidden = false
                return
            }
            if let cmd = heal.copyCommand, FleetAutoHealManager.isSafeRepairCommand(cmd) {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(cmd, forType: .string)
                pauseBanner.stringValue = "Copied repair command for \(heal.nodeID)"
                pauseBanner.textColor = heal.palette == "pilotRose" ? .pilotRose : (heal.palette == "pilotViolet" ? .pilotViolet : .pilotSky)
                pauseBanner.isHidden = false
                return
            }
        }
        if let flagged = current.fleet.first(where: { $0.fixHint != nil }), let cmd = flagged.fixHint {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(cmd, forType: .string)
            pauseBanner.stringValue = "Copied fix command for \(flagged.name)"
            pauseBanner.textColor = .pilotSky
            pauseBanner.isHidden = false
        } else if let target = hitFleetActionTarget() {
            onHandoffSession?(target)
            pauseBanner.stringValue = "Handing off to \(target)"
            pauseBanner.textColor = (current.sessionContinuity?.hasCommittingPending == true) ? .pilotViolet : .pilotSky
            pauseBanner.isHidden = false
        } else if let healthy = current.fleet.first(where: { $0.guiReady }) {
            onSelectFleetNode?(healthy.name)
        }
    }

    func apply(_ packet: [String: Any]) {
        current = GoalProgressState.parse(packet)
        render()
    }

    func applyAutopsyPacket(_ packet: [String: Any]) {
        current.failureAutopsy = FailureAutopsyViewModel.parse(packet["failure_autopsy"])
        render()
    }

    func applyRecipesPacket(_ packet: [String: Any]) {
        current.pinnedRecipes = GoalRecipeGuard.parseRecipes(packet["pinned_recipes"] ?? packet["goal_recipes"])
        render()
    }

    func applyContinuityPacket(_ packet: [String: Any]) {
        let raw = (packet["session_continuity"] as? [String: Any]) ?? packet
        current.sessionContinuity = SessionContinuityBroker.parseCard(raw)
        render()
    }

    func applyGameShieldPacket(_ packet: [String: Any]) {
        current.gameShield = GameShieldParser.parse(packet)
        render()
    }

    func applyFleetHealPacket(_ packet: [String: Any]) {
        current.fleetHealCards = FleetAutoHealManager.parseHealCards(packet["fleet_auto_heal"] ?? packet["cards"])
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
        if let gs = current.gameShield, gs.active {
            shieldBadge.stringValue = gs.compactBadge
            shieldBadge.textColor = .pilotSky
        } else {
            shieldBadge.stringValue = current.privacyRedactions > 0
                ? "Shielded \(current.privacyRedactions)"
                : ""
            shieldBadge.textColor = .pilotViolet
        }
        if let card = current.failureAutopsy {
            pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 134, height: 20)
            pauseBanner.stringValue = card.headline
            pauseBanner.textColor = card.paletteColor
            pauseBanner.isHidden = false
            autopsyActionButton.title = card.actionLabel
            autopsyActionButton.contentTintColor = card.paletteColor
            autopsyActionButton.toolTip = card.redactedDebug.isEmpty ? card.headline : card.redactedDebug
            autopsyActionButton.isHidden = false
        } else if let reason = current.pauseReason {
            pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 28, height: 20)
            pauseBanner.stringValue = reason.hasPrefix("Paused") ? reason : "Paused: \(reason)"
            pauseBanner.textColor = .pilotRose
            pauseBanner.isHidden = false
            autopsyActionButton.isHidden = true
        } else if let undo = current.undoResult, !undo.isEmpty {
            pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 28, height: 20)
            pauseBanner.stringValue = undo
            pauseBanner.textColor = .pilotSky
            pauseBanner.isHidden = false
            autopsyActionButton.isHidden = true
        } else {
            pauseBanner.frame = CGRect(x: 14, y: 54, width: Self.panelWidth - 28, height: 20)
            pauseBanner.stringValue = ""
            pauseBanner.textColor = .pilotRose
            pauseBanner.isHidden = true
            autopsyActionButton.isHidden = true
        }
        if current.hasActiveGoal || current.recentGoals.isEmpty {
            recentDrawerExpanded = false
            recentDrawerButton.isHidden = true
        } else {
            recentDrawerButton.title = recentDrawerExpanded
                ? "Hide Recent"
                : "Recent (\(current.recentGoals.count))"
            recentDrawerButton.isHidden = false
        }
        if current.hasActiveGoal || current.pinnedRecipes.isEmpty {
            recipesDrawerExpanded = false
            recipesDrawerButton.isHidden = true
            pauseButton.isHidden = false
        } else {
            recipesDrawerButton.title = recipesDrawerExpanded
                ? "Hide Pins"
                : "Pins (\(current.pinnedRecipes.count))"
            recipesDrawerButton.isHidden = false
            pauseButton.isHidden = current.state == "idle"
        }
        if current.hasActiveGoal {
            addRuleButton.title = ruleEditorVisible ? "Cancel" : (current.midRunConstraints.isEmpty ? "+ Rule" : "Rules (\(current.midRunConstraints.count))")
            addRuleButton.isHidden = false
            ruleInputField.isHidden = !ruleEditorVisible
        } else {
            ruleEditorVisible = false
            addRuleButton.isHidden = true
            ruleInputField.isHidden = true
        }
        let showRecentDrawer = recentDrawerExpanded && !current.hasActiveGoal && !current.recentGoals.isEmpty
        let showRecipesDrawer = !showRecentDrawer && recipesDrawerExpanded && !current.hasActiveGoal && !current.pinnedRecipes.isEmpty
        for (idx, row) in proofRows.enumerated() {
            row.isHidden = showRecentDrawer || showRecipesDrawer
            if idx < current.recent.count {
                row.stringValue = "\(idx + 1). \(current.recent[idx])"
            } else if idx == 0 && current.recent.isEmpty {
                row.stringValue = "No recent actions yet."
            } else {
                row.stringValue = ""
            }
        }
        for i in 0..<5 {
            if showRecentDrawer && i < current.recentGoals.count {
                let item = current.recentGoals[i]
                recentGoalRows[i].stringValue = "[\(item.badge)] \(item.label)"
                recentGoalRows[i].textColor = item.badge == "Done" ? .pilotSky : (item.badge == "Failed" ? .pilotRose : .pilotPale)
                recentGoalRows[i].isHidden = false
                recentReplayButtons[i].isHidden = !item.canZeroTokenReplay
                recentReplayButtons[i].contentTintColor = item.replayNeedsCountdown ? .pilotViolet : .pilotSky
                recentReplayButtons[i].toolTip = item.replayNeedsCountdown
                    ? "Zero-token replay; pauses before irreversible steps"
                    : "Replay verified trace with zero model tokens"
            } else {
                recentGoalRows[i].stringValue = ""
                recentGoalRows[i].isHidden = true
                recentReplayButtons[i].isHidden = true
            }
            if showRecipesDrawer && i < current.pinnedRecipes.count {
                let card = current.pinnedRecipes[i]
                let tag: String
                if card.quarantined {
                    tag = "Paused"
                } else if card.scheduleEnabled, let secs = card.scheduleIntervalSecs {
                    tag = secs >= 3600 ? "Every \(secs / 3600)h" : "Every \(max(1, secs / 60))m"
                } else if card.requiresConfirmAt != nil {
                    tag = "Confirm"
                } else {
                    tag = "0 tok"
                }
                recipeRows[i].stringValue = "[\(tag)] \(card.title)"
                recipeRows[i].textColor = card.quarantined
                    ? .pilotRose
                    : (card.palette == "pilotViolet" ? .pilotViolet : .pilotSky)
                recipeRows[i].isHidden = false
                recipeLaunchButtons[i].title = card.requiresConfirmAt != nil ? "Confirm Run" : "Run (0 tok)"
                recipeLaunchButtons[i].isEnabled = !card.quarantined
                recipeLaunchButtons[i].isHidden = card.quarantined
                recipeLaunchButtons[i].contentTintColor = card.requiresConfirmAt != nil ? .pilotViolet : .pilotSky
                recipeLaunchButtons[i].toolTip = card.requiresConfirmAt != nil
                    ? "Starts pinned recipe with mandatory countdown before committing step"
                    : "Run pinned recipe with zero model tokens"
            } else {
                recipeRows[i].stringValue = ""
                recipeRows[i].isHidden = true
                recipeLaunchButtons[i].isHidden = true
            }
        }
        undoButton.isEnabled = current.canUndo
        pauseButton.title = current.state == "paused" ? "Resume" : "Pause"
        if let heal = current.fleetHealCards.first(where: { !$0.isHealthy }) {
            fleetStrip.stringValue = heal.headline
            let tint: NSColor = heal.palette == "pilotRose"
                ? .pilotRose
                : (heal.palette == "pilotViolet" ? .pilotViolet : .pilotSky)
            fleetStrip.textColor = tint
            fleetActionButton.title = heal.ctaLabel
            fleetActionButton.contentTintColor = tint
            fleetActionButton.toolTip = heal.copyCommand ?? "Reset backoff and probe \(heal.nodeID) now"
            fleetActionButton.isHidden = false
        } else if let cont = current.sessionContinuity, let target = cont.availableTargets.first {
            let status = cont.pendingTransferTarget != nil
                ? "Handoff -> \(cont.pendingTransferTarget ?? target)"
                : "On \(cont.ownerNode) (ep \(cont.leaseEpoch) | \(cont.pendingCount) left)"
            fleetStrip.stringValue = status
            fleetStrip.textColor = cont.palette == "pilotViolet" ? .pilotViolet : .pilotSky
            fleetActionButton.title = "Continue"
            fleetActionButton.contentTintColor = cont.palette == "pilotViolet" ? .pilotViolet : .pilotSky
            fleetActionButton.toolTip = "Continue goal on \(target) (monotonic lease epoch)"
            fleetActionButton.isHidden = cont.pendingTransferTarget != nil
        } else if current.fleet.isEmpty {
            fleetStrip.stringValue = ""
            fleetActionButton.isHidden = true
        } else {
            let summary = current.fleet.prefix(3).map { "\($0.name): \($0.shortStatus)" }.joined(separator: " | ")
            fleetStrip.stringValue = "Fleet: \(summary)"
            if let bad = current.fleet.first(where: { !$0.guiReady }) {
                fleetStrip.textColor = bad.paletteColor
            } else if let drift = current.fleet.first(where: { $0.grade == "version_drift" }) {
                fleetStrip.textColor = drift.paletteColor
            } else {
                fleetStrip.textColor = .pilotSky
            }
            if let flagged = current.fleet.first(where: { $0.fixHint != nil }) {
                fleetActionButton.title = flagged.grade == "version_drift" ? "Copy Update" : "Copy Fix"
                fleetActionButton.contentTintColor = flagged.paletteColor
                fleetActionButton.isHidden = false
            } else {
                fleetActionButton.isHidden = true
            }
        }
        let effLine = !current.efficiencyFooter.isEmpty ? current.efficiencyFooter : current.weeklyBadge
        if effLine.isEmpty {
            efficiencyLabel.stringValue = ""
            efficiencyLabel.isHidden = true
        } else {
            efficiencyLabel.stringValue = effLine
            efficiencyLabel.textColor = (effLine.contains("local free") || effLine.contains("% free")) ? .pilotSky : .pilotSecondary
            efficiencyLabel.isHidden = false
        }
        frost.face.needsDisplay = true
    }
}
