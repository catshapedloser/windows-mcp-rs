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
        case .off:return "Off. Say “on my phone, open Notes” to start."
        case .starting:return "Starting… Enter your passcode on your iPhone if it asks."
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
        case "starting":return "Starting, about a minute. Pilot Remote reopens once. If it asks for your passcode, enter it. Don’t swipe it away."
        case "locked":return "Unlock this iPhone to finish turning on phone control."
        case "off":return "Your Mac can tap and type on this iPhone while Pilot Remote is running. Swiping it away ends that."
        case "stopped":return "Phone control stopped. Keep Pilot Remote open and this iPhone unlocked, then turn it on again."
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
    /// Control is not up yet: turn it on, then do this.
    case start(String)
    /// "Control my phone" and "stop controlling my phone".
    case turn(Bool)
    /// "Use my iPhone" (true) and "use my Mac" (false): a choice, not a job.
    case choose(Bool)
    /// Drops what was asked of the phone and has not finished.
    case cancel
    case tell(String)

    /// `picked` is "My iPhone" chosen in Pilot Remote: then nothing goes to the Mac.
    static func read(_ text:String,state:PhoneControlState,busy:Bool,picked:Bool=false)->Self{
        if let on=turn(in:text){return .turn(on)}
        if let phone=choice(in:text){return .choose(phone)}
        let named=task(in:text)
        if (picked || busy) && cancels(named ?? text){return .cancel}
        guard let task=named ?? (picked ? text.trimmingCharacters(in:.whitespacesAndNewlines):nil) else{return .mac}
        if task.isEmpty{
            return state.switchedOn ? .tell("Say what to do, like “on my phone, open Maps”."):.turn(true)
        }
        if case .on=state{return .phone(task)}
        return .start(task)
    }
    static func cancels(_ text:String)->Bool{
        matches(text,#"^\s*(?:never\s?mind|cancel(?:\s+(?:that|it))?|drop\s+(?:that|it)|forget\s+(?:that|it)|stop(?:\s+that)?)\s*[.!]?\s*$"#)
    }
    private static func matches(_ text:String,_ pattern:String)->Bool{
        text.range(of:pattern,options:[.regularExpression,.caseInsensitive]) != nil
    }
    private static let filler=#"^\s*(?:(?:hey pilot|pilot|ok|okay|hey|um|uh|so|and|now|then|also|please|can you|could you|would you|will you)\b[\s,]*)*"#
    /// The whole instruction has to be about turning control on or off.
    static func turn(in text:String)->Bool?{
        let device=#"(?:my|the|this)\s+i?phone(?:\s+duo)?"#
        func says(_ verbs:String,_ object:String)->Bool{
            matches(text,filler+verbs+#"\s+"#+object+#"(?:\s+(?:please|now))?\s*[.!]?\s*$"#)
        }
        if says(#"(?:control|take control of|start controlling)"#,device) || says(#"(?:turn on|start)"#,#"phone control"#){return true}
        if says(#"(?:stop controlling|let go of|release)"#,device) || says(#"(?:turn off|stop)"#,#"phone control"#){return false}
        return nil
    }
    /// The whole instruction has to be the choice: true for the iPhone.
    static func choice(in text:String)->Bool?{
        func says(_ device:String)->Bool{
            matches(text,filler+#"(?:use|switch to|change to|go to|select|choose|pick)\s+(?:my|the|this)\s+"#+device+#"(?:\s+(?:instead|please|now))?\s*[.!]?\s*$"#)
        }
        if says(#"i?phone(?:\s+duo)?"#){return true}
        if says(#"(?:mac(?:\s?book(?:\s+pro|\s+air)?|\s+mini)?|computer)"#){return false}
        return nil
    }
    /// The words meant for the phone, or nil when they are for this Mac. Any
    /// request that says it is for the phone goes there, wherever it says so.
    /// What is only quoted to someone, or is about a call, does not count.
    static func task(in text:String)->String?{
        func find(_ pattern:String,in range:Range<String.Index>)->Range<String.Index>?{
            text.range(of:pattern,options:[.regularExpression,.caseInsensitive],range:range)
        }
        let all=text.startIndex..<text.endIndex
        let phone=#"i?phone(?:\s+duo)?\b(?!['’]s|\s+(?:number|bill|backup|case|plan|charger)\b)"#
        func clean(_ words:String)->String{
            words.replacingOccurrences(of:filler,with:"",options:[.regularExpression,.caseInsensitive])
                .trimmingCharacters(in:CharacterSet(charactersIn:" ,:.").union(.whitespacesAndNewlines))
        }
        let lead=#"(?:control|take control of|use|grab)\s+(?:my|this)\s+"#+phone+#"\s*(?:,|\band\b|\bto\b|\bthen\b)\s*(?:then\s+)?"#
        if let found=find(filler+lead,in:all){return clean(String(text[found.upperBound...]))}
        guard let named=find(#"\s*\b(?:on|onto)\s+(?:(?:my|this)\s+|(?:the\s+)?(?=i))"#+phone+"|"+#"\s*\bon\s+the\s+"#+phone+#"(?!\s+(?:with|call)\b)"#,in:all),
              find(#"\b(?:say|says|saying|that reads)\b|["“]"#,in:text.startIndex..<named.lowerBound)==nil else{return nil}
        let before=clean(String(text[..<named.lowerBound])),after=clean(String(text[named.upperBound...]))
        if before.isEmpty{return after}
        if after.isEmpty || matches(after,#"^(?:please|now|for me|too|thanks|thank you)$"#){return before}
        return before+" "+String(text[named.upperBound...]).trimmingCharacters(in:.whitespacesAndNewlines)
    }
}

/// What has been asked of the phone and is not finished. One job runs and at
/// most one waits behind it, so asks never pile up and then fire together.
struct PhoneLine<Job>{
    enum State{case idle, waiting(Job,Date), running(Job?,Date?)}
    private(set) var state=State.idle
    /// A waiting job this old is dropped and said so, never run late.
    static var patience:TimeInterval{90}
    var running:Bool{if case .running=state{return true};return false}
    var next:Job?{
        switch state{
        case .idle:return nil
        case .waiting(let job,_):return job
        case .running(let job,_):return job
        }
    }
    /// Puts a job next in line and gives back the one it pushed out.
    mutating func ask(_ job:Job,at now:Date)->Job?{
        let old=next
        let by=now.addingTimeInterval(Self.patience)
        if running{state = .running(job,by)}else{state = .waiting(job,by)}
        return old
    }
    enum Turn{case none, run(Job), stale(Job)}
    /// The phone is free and control is up.
    mutating func take(at now:Date)->Turn{
        guard case .waiting(let job,let by)=state else{return .none}
        if now>=by{state = .idle;return .stale(job)}
        state = .running(nil,nil)
        return .run(job)
    }
    mutating func finished(){
        guard case .running(let job,let by)=state else{return}
        if let job,let by{state = .waiting(job,by)}else{state = .idle}
    }
    /// Everything goes. Gives back the job that was still waiting.
    @discardableResult mutating func clear()->Job?{
        let old=next;state = .idle;return old
    }
}
