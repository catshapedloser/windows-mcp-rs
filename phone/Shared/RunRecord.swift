import Foundation

/// A run belongs to one submitted instruction. A reply, a click and a
/// verified change are deliberately separate facts.
struct PilotRun: Codable, Identifiable, Equatable, Sendable {
    enum Origin: String, Codable, Sendable {
        case macText="Mac keyboard", macVoice="Mac voice"
        case phoneText="iPhone keyboard", phoneVoice="iPhone voice"
        case phoneDictation="iPhone microphone"
    }
    enum State:String,Codable,Sendable {
        case recording="Listening",sent="Sent",working="Working"
        case changed="Verified change",answer="Answer only",read="Read verified"
        case blocked="Couldn’t finish",interrupted="Stopped",lost="Connection lost"
        case unverified="No confirmation"
        var done:Bool { ![Self.recording,.sent,.working].contains(self) }
    }
    enum Event:String,Codable,Sendable {
        case speech="Heard speech", hypothesis="Transcript changed"
        case sent="Submitted", received="Received on Mac", queued="Waiting for agent"
        case route="Selected route", model="Selected model", working="Agent started"
        case first="First response", permission="Access check", inspection="Inspected window"
        case action="Requested action", evidence="Verified effect", noEffect="No verified effect"
        case view="Live view", firstFrame="First frame", reconnect="Reconnected"
        case finished="Finished", blocked="Blocked", stop="Stopped", disconnected="Disconnected"
        case input="Input changed", attempt="Attempted", redirected="Direction changed"
        case response="Agent responded", timing="Timing", warning="Needs attention"
    }
    struct Point:Codable,Equatable,Sendable {
        let ms:Int
        let event:Event
        var info:String
        var times:Int=1
    }
    let id:UUID
    let start:Date
    let origin:Origin
    let build:String
    var otherBuild:String?
    var reference:String
    var state:State = .recording
    var request=""
    var response=""
    var route=""
    var model=""
    var effort=""
    var result=""
    var steps=[Point]()
    var dropped=0
    var elapsed=0
    var restricted=false
    var version=1
    var shortID:String {String(reference.prefix(10))}
    var title:String{request.isEmpty ? (restricted ? "Private instruction":"No final transcript"):request}
    init(id:UUID=UUID(),origin:Origin,build:String,reference:UUID?=nil,now:Date=Date()){
        self.id=id; self.origin=origin; self.start=now
        self.build=RunPrivacy.identifier(build)
        self.reference=(reference ?? id).uuidString.replacingOccurrences(of:"-",with:"")
    }
    mutating func note(_ event:Event,_ info:String="",ms:Int){
        elapsed=max(elapsed,ms)
        let safe=RunPrivacy.text(info,limit:320)
        if let last=steps.last,last.event==event,last.info==safe,
           ![Event.sent,.finished,.blocked,.evidence].contains(event){
            steps[steps.count-1].times+=1
            return
        }
        if steps.count>=192 {
            // Keep the beginning and the latest evidence, including the last error.
            steps.remove(at:48);dropped+=1
        }
        steps.append(.init(ms:elapsed,event:event,info:safe))
    }
    mutating func submit(_ input:String,ms:Int){
        guard state == .recording else{return}
        restricted=RunPrivacy.sensitive(input)
        request=restricted ? "":RunPrivacy.text(input,limit:4096)
        if restricted{steps.removeAll{$0.event == .hypothesis}}
        state = .sent
        note(.sent,ms:ms)
    }
    mutating func finish(_ next:State,reason:String="",response:String="",ms:Int){
        guard !state.done,next.done else{return}
        state=next
        if !restricted{ self.response=RunPrivacy.text(response,limit:6000) }
        result=RunPrivacy.text(reason,limit:440)
        if restricted {self.response="";result=""}
        let event:Event
        switch next{
        case .interrupted:event = .stop
        case .blocked,.unverified:event = .blocked
        case .lost:event = .disconnected
        case .answer:event = .response
        default:event = .finished
        }
        note(event,result.isEmpty ? state.rawValue:result,ms:ms)
    }
}

enum RunPrivacy {
    // The recorder accepts explicit task text only. It never receives
    // browser addresses, raw tool packets, audio, pixels or key events.
    static let privateText="Private details omitted"
    private static let protected=try! NSRegularExpression(pattern:
        #"(?i)\b(?:passwords?|passphrases?|passcodes?|passwd|api[ _-]?key|private[ _-]?key|security[ _-]?code|authorization|bearer|set-cookie|token|sessionid|session_id|pin[ _-]?code|access[ _-]?code|otp|2fa|mfa|recovery[ _-]?(?:key|phrase|codes?)|verification[ _-]?code|pairing[ _-]?code|one[ -]?time[ -]?code|secret|bank account|credit card|debit card|social security|ssn|seed phrase|sign[ -]?in link)\b|(?:sk-|ghp_|github_pat_|xox[baprs]-|AKIA)[A-Za-z0-9_-]{6,}|[a-zA-Z0-9+/=_-]{36,}|(?:\d[ .-]?){13,19}|\b\d{3}[- ]\d{2}[- ]\d{4}\b|\b(?:my |the )?pin (?:is|=)|\b(?:[0-9][ -]?){6,8}\b"#)
    private static let links=try! NSRegularExpression(pattern:
        #"(?i)(?:[a-z][a-z0-9+.-]*://|www\.)\S+|(?:[\w.+-]+@)?(?:[\w-]+\.)+[a-z]{2,}(?:[/?#]\S*)?|(?:/Users/|/private/|~/)\S+"#)
    static func sensitive(_ text:String)->Bool{
        if text.utf8.count>32_768{return true}
        return protected.firstMatch(in:text,range:NSRange(text.startIndex...,in:text)) != nil
    }
    static func text(_ input:String,limit:Int=4000)->String{
        if input.isEmpty{return ""}
        guard !sensitive(input) else{return privateText}
        let clean=links.stringByReplacingMatches(in:input,range:NSRange(input.startIndex...,in:input),withTemplate:"[address]")
        return String(clean.unicodeScalars.filter{ !CharacterSet.controlCharacters.contains($0) || $0=="\n" }.prefix(limit))
    }
    static func identifier(_ text:String)->String{
        guard text.utf8.count<=80,!sensitive(text),text.allSatisfy({$0.isLetter || $0.isNumber || " ._-/".contains($0)}) else{return ""}
        return text
    }
}
