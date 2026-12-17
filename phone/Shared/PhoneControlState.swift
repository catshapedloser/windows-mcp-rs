import Foundation

/// "Control my iPhone": what a Mac knows about it, as one value with named
/// steps between. `PhoneControl` on the Mac is its only owner; the iPhone
/// is told the `code` and shows the matching line.
enum PhoneControlState:Equatable,Sendable{
    case off, starting, locked
    case on(String)
    case stopped(String)

    enum Event:Equatable,Sendable{
        case turnedOn, turnedOff, waitingForUnlock
        case serving(String)
        case failed(String)
        case ended
    }

    /// An event that does not belong to the current state changes nothing, so
    /// late words from a runner that was switched off are ignored.
    func after(_ event:Event)->Self{
        switch (self,event){
        case (_,.turnedOff):return .off
        case (.off,.turnedOn),(.stopped,.turnedOn):return .starting
        case (.starting,.waitingForUnlock):return .locked
        case (.starting,.serving(let name)),(.locked,.serving(let name)):return .on(name)
        case (.starting,.failed(let why)),(.locked,.failed(let why)),(.on,.failed(let why)):return .stopped(why)
        case (.starting,.ended),(.locked,.ended):return .stopped("The iPhone did not start.")
        case (.on,.ended):return .stopped("The connection to the iPhone ended.")
        default:return self
        }
    }

    var switchedOn:Bool{
        switch self{
        case .starting,.locked,.on:return true
        case .off,.stopped:return false
        }
    }
    var line:String{
        switch self{
        case .off:return "Off"
        case .starting:return "Starting…"
        case .locked:return "Unlock your iPhone"
        case .on:return "On. Say or type “on my phone …”"
        case .stopped(let why):return "Stopped. "+why
        }
    }
    var code:String{
        switch self{
        case .off:return "off"
        case .starting:return "starting"
        case .locked:return "locked"
        case .on:return "on"
        case .stopped(let why):return why==Self.unreachable ? "cable":"stopped"
        }
    }
    static let unreachable="This Mac cannot reach your iPhone. Plug it in, or unlock it on the same Wi-Fi."
    /// The one line Pilot Remote shows. An older Mac sends no code.
    static func phoneLine(_ code:String?)->String?{
        switch code{
        case "on":return "Phone control is on. Say or type “on my phone …”"
        case "starting":return "Phone control is starting on your Mac."
        case "locked":return "Unlock this iPhone to finish turning on phone control."
        case "off":return "Your Mac can control this iPhone. It is off."
        case "stopped":return "Phone control stopped. Unlock this iPhone, then turn it on again."
        case "cable":return "Your Mac can’t reach this iPhone. Use the same Wi-Fi, or plug it in once."
        default:return nil
        }
    }

    /// Whether Pilot Remote offers to turn control on.
    static func offers(_ code:String?)->Bool{code=="off" || code=="stopped" || code=="cable"}
    /// What the phone's button sends; the same words work when spoken.
    static let turnOnWords="control my phone"

    /// What `hands up` says as it goes.
    static func event(said line:String)->Event?{
        let line=line.trimmingCharacters(in:.whitespacesAndNewlines)
        if line.hasPrefix("waiting: unlock"){return .waitingForUnlock}
        if let at=line.range(of:"Hands is up on "){return .serving(String(line[at.upperBound...]))}
        if line.hasPrefix("hands: "){return .failed(reason(String(line.dropFirst(7))))}
        return nil
    }
    /// The tool's words, cut down to what a person can act on.
    static func reason(_ words:String)->String{
        if words.hasPrefix("no iPhone can be reached"){return unreachable}
        if words.contains("stayed locked"){return "The iPhone stayed locked."}
        if words.hasPrefix("several iPhones"){return "This Mac sees more than one iPhone."}
        if words.hasPrefix("the runner did not start") || words.hasPrefix("no answer after"){
            return "The iPhone did not start. Unlock it and try again."
        }
        return words.count>140 ? String(words.prefix(139))+"…":words
    }
}

/// Where a typed or spoken instruction goes.
enum PhoneRoute:Equatable{
    case mac
    case phone(String)
    /// "Control my phone" and "stop controlling my phone".
    case turn(Bool)
    case tell(String)

    static func read(_ text:String,state:PhoneControlState,busy:Bool)->Self{
        if let on=turn(in:text){return .turn(on)}
        guard let task=task(in:text) else{return .mac}
        switch state{
        case .on:
            if busy{return .tell("Still working on your iPhone.")}
            return task.isEmpty ? .tell("Say what to do, like “on my phone, open Maps”."):.phone(task)
        case .starting:return .tell("Phone control is still starting. Try again in a moment.")
        case .locked:return .tell("Unlock your iPhone first.")
        case .off:return .tell("Phone control is off. Turn on Control my iPhone in the Pilot menu.")
        case .stopped(let why):return .tell("Phone control stopped. "+why+" Turn it on again in the Pilot menu.")
        }
    }
    /// The whole instruction has to be about turning control on or off.
    static func turn(in text:String)->Bool?{
        let device=#"(?:my|the|this)\s+i?phone(?:\s+duo)?"#
        func says(_ verbs:String)->Bool{
            text.range(of:#"^\s*(?:please\s+)?"#+verbs+#"\s+"#+device+#"\s*[.!]?\s*$"#,options:[.regularExpression,.caseInsensitive]) != nil
        }
        if says(#"(?:control|take control of)"#){return true}
        if says(#"(?:stop controlling|let go of|release)"#){return false}
        return nil
    }
    /// The words after "on my phone", or nil when the instruction is for the Mac.
    /// Only the start counts, so a question that merely mentions a phone stays here.
    static func task(in text:String)->String?{
        let pattern=#"^\s*(?:please\s+)?on\s+(?:my|the)\s+i?phone\b[\s,:.]*"#
        guard let found=text.range(of:pattern,options:[.regularExpression,.caseInsensitive]) else{return nil}
        return String(text[found.upperBound...]).trimmingCharacters(in:.whitespacesAndNewlines)
    }
}
