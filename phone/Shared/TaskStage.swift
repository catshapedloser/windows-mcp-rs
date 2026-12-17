import Foundation

/// A new instruction can start viewing a previously paired, unlocked Mac.
/// Status messages, relaunch, reconnect and resuming from lock never start a view.
struct TaskViewPolicy: Equatable {
    enum State {case ready, requested, starting, showing, manual}
    enum Decision {case present, maskAndClose, failed}
    private(set) var state:State = .ready
    var automatic:Bool {state != .manual}
    var waitingForFrame:Bool {state == .requested || state == .starting}
    var inView:Bool {waitingForFrame || state == .showing}

    mutating func request(_ view:RemoteViewState?, paired:Bool, explicit:Bool=false)->Bool {
        guard paired, view == .preview || view == .control,
              state == .ready || (state == .manual && explicit) else{return false}
        state = .requested
        return true
    }
    mutating func received(_ view:RemoteViewState?, active:Bool)->Decision {
        switch view{
        case .starting, .live:
            // Late status packets must not restart the decoder after the
            // app leaves the screen, the user ends a view or a link changes.
            guard active && inView else{return .maskAndClose}
            if state == .requested{state = .starting}
        case .control, .preview:
            // An ordinary task acknowledgement can race the request.
            if state == .starting || state == .showing{
                state = .manual
                return .failed
            }
        case .permission,.setup,.locked,nil:
            if state != .manual{state = .ready}
        }
        return .present
    }
    mutating func firstFrame(){if waitingForFrame{state = .showing}}
    mutating func timedOut(){if waitingForFrame{state = .manual}}
    @discardableResult mutating func close(manual:Bool)->Bool {
        let pending=inView
        if manual || state == .manual {state = .manual} else {state = .ready}
        return pending
    }
    mutating func reset(keeping:Bool) {
        if !keeping || state != .manual {state = .ready}
    }
}

struct TaskStage:Equatable {
    enum Phase:Equatable { case ready, delivering, working, applied, answer, question, blocked, interrupted }
    let phase:Phase
    let title:String
    let detail:String?
    var busy:Bool{phase == .working || phase == .delivering}
    var standby:String{
        switch phase{
        case .question:return "Waiting for you"
        case .blocked,.interrupted:return "Ready to try again"
        case .applied,.answer:return "Ready for the next step"
        case .working,.delivering:return "Working on your Mac"
        case .ready:return "What should I do?"
        }
    }
    var needsAttention:Bool{phase == .question || phase == .blocked || phase == .interrupted}

    init(_ phase:Phase,_ title:String,_ detail:String?=nil){
        self.phase=phase;self.title=title;self.detail=detail
    }
    // The primary surface only accepts status vocabulary authored by Pilot.
    // Truncating a model reply still leaks the beginning of a document.
    private enum Progress:String{
        case writing="Writing", editor="Writing in TextEdit", opening="Opening TextEdit"
        case reading="Reading", revising="Updating direction", launching="Opening the app"
        case drawing="Drawing", form="Preparing form", checking="Checking", saving="Saving"
        case waiting="Connecting", listening="Listening", pointing="Marking"
        case queued="Queued next", onPhone="On your iPhone", phoneStarting="Starting phone control", unlock="Unlock your iPhone"
    }
    private enum Receipt:String{
        case saved="Saved in TextEdit", copy="Copy saved by Pilot", marked="Marked"
        case calculated="Checked in Calculator", changed="Control changed", pressed="Button pressed", form="Form checked"
        case pinned="Pinned", cleared="Cleared", dismissed="Dismissed", savedArt="Drawing saved"
    }
    private static func obstacle(_ raw:String)->String{
        let text=raw.lowercased()
        if text.hasPrefix("i couldn’t find one button with that name.") {
            return "I couldn’t match a single button. Nothing was pressed."
        }
        if text.hasPrefix("i need one visible window matching the app you named.") {
            return "I need one visible window for that app."
        }
        if text.hasPrefix("pilot needs accessibility to use controls.") {
            return "Turn on Accessibility for Pilot on your Mac."
        }
        if text.hasPrefix("the app refused that action.") {
            return "The app declined that action. Check it before retrying."
        }
        if text.hasPrefix("the window closed.") {return "The window closed."}
        if text.contains("screen access notice") {return "Review the screen access notice on your Mac."}
        if text.contains("display changed") || text.contains("window changed"){return "The active window changed. Check it on your Mac."}
        if text.contains("didn’t verify") || text.contains("couldn’t verify") || text.contains("could not verify"){
            return "I couldn’t verify a change on the Mac."
        }
        if text.contains("not sent") {return "The Mac didn’t receive this request."}
        if text.contains("window") && text.contains("closed") {return "The window is no longer available."}
        if text.contains("locked") && text.contains("mac is locked"){return "Unlock the Mac to continue."}
        return "Open details to see what stopped the task."
    }
    private static func isQuestion(_ answer:String)->Bool{
        guard answer.count<=180,answer.hasSuffix("?"),!answer.contains(where: { $0.isNewline }),
              !answer.dropLast().contains(where: { ".!?`".contains($0) }) else{return false}
        let start=answer.lowercased()
        return ["who ", "whose ", "what ", "which ", "when ", "where ", "why ", "how ",
                "should ", "would ", "do you ", "did you ", "can you ", "could you ",
                "is it ", "is that ", "are you "].contains{start.hasPrefix($0)}
    }
    /// The stage contains progress or a short question, never streamed
    /// document contents or a model's running commentary. Details are opt in.
    static func read(_ state:RemoteStatus?, pending:Bool, latest:RemoteAnswer?)->Self{
        guard let state else{return .init(.ready,"Connecting")}
        if state.canResume==true{return .init(.interrupted,"Stopped")}
        if pending{return .init(.delivering,"Sending")}
        if state.processing==true {
            if state.activity=="Your call" || state.activity=="Review needed" {
                return .init(.question,"Check the Mac","Pilot needs your input.")
            }
            let progress=Progress(rawValue:state.activity) ?? Progress(rawValue:state.note)
            return .init(.working,progress?.rawValue ?? "On it")
        }
        guard let item=latest,item.id==state.turn else{
            if state.provider == .offline{return .init(.ready,"Local tasks only")}
            return .init(.ready,state.canDirect ? "Ready":"Watching")
        }
        let answer=item.text.trimmingCharacters(in:.whitespacesAndNewlines)
        switch item.result{
        case .blocked:
            return .init(.blocked,"Couldn’t finish",obstacle(answer))
        case .interrupted:return .init(.interrupted,"Stopped")
        case .applied:
            if let receipt=Receipt(rawValue:state.activity){return .init(.applied,receipt.rawValue)}
            if state.activity.hasSuffix(" opened") || state.activity.hasSuffix(" already open"){
                return .init(.applied,"App open")
            }
            return .init(.applied,"Done")
        case .answer,nil:
            if isQuestion(answer) {
                return .init(.question,"One question",answer)
            }
            return .init(.answer,"Answer ready")
        }
    }
}
