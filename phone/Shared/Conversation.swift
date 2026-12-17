import Foundation

/// Identity exists only for the life of an open connection. Nothing here
/// is persisted. A delayed answer belongs to the original question even
/// when another voice command has already taken over the current view.
struct RemoteAnswer: Codable, Sendable, Equatable, Identifiable {
    let id: Int
    let question: String
    let text: String
    enum Result:String,Codable,Sendable{case answer,applied,blocked,interrupted}
    var result:Result?=nil
    var ticket:UUID?=nil
    // Monotonic time on the Mac. It excludes transport, dictation and
    // time spent disconnected while the phone waits for a receipt.
    var macMillis:Int?=nil
    var controlMillis:Int?=nil
    static func duration(_ ms:Int)->String{
        ms<1000 ? "\(ms) ms":String(format:"%.2f s",Double(ms)/1000)
    }
    var timingDescription:String?{
        guard let macMillis,(1...86_400_000).contains(macMillis) else{return nil}
        let host="Mac took "+Self.duration(macMillis)
        guard let controlMillis,(1...macMillis).contains(controlMillis) else{return host}
        return host+", including "+Self.duration(controlMillis)+" for controls"
    }
}

struct RemoteInstruction: Codable, Sendable {
    let ticket:UUID
    let text:String
    /// "My iPhone" is picked: do this on the phone, never on the Mac.
    var phone:Bool?=nil
}

/// Time only the actual submitted turn. On older hosts, a reply must have
/// advanced past the visible turn. Identical prompts never share a timer.
struct TurnClock {
    private struct Sent {
        let since:ContinuousClock.Instant
        let after:Int
        let text:String
        let ticket:UUID?
    }
    private var sent=[Sent]()
    private(set) var elapsed=[Int:Int]()
    private(set) var pending=false
    mutating func start(_ text:String,after:Int,numbered:Bool,now:ContinuousClock.Instant = .now)->UUID?{
        let ticket=numbered ? UUID():nil
        sent.append(.init(since:now,after:after,text:text,ticket:ticket))
        if sent.count>24{sent.removeFirst()}
        pending=true
        return ticket
    }
    mutating func receive(turn:Int,question:String,ticket:UUID?,answer:RemoteAnswer?,now:ContinuousClock.Instant = .now){
        if let last=sent.last, last.after<turn && last.ticket==ticket && last.text==question{pending=false}
        guard let a=answer, a.id>0, a.id<=turn, elapsed[a.id]==nil,
              let i=sent.firstIndex(where:{$0.ticket==a.ticket && $0.after<a.id && $0.text==a.question}) else{return}
        let time=sent.remove(at:i).since.duration(to:now).components
        elapsed[a.id]=max(1,Int(time.seconds*1000+time.attoseconds/1_000_000_000_000_000))
        elapsed=elapsed.filter{$0.key+24>turn}
    }
}

struct PhoneQuestions {
    private struct Request {
        let wire: UInt64
        let started:ContinuousClock.Instant
        let turn: Int
        let question: String
        let ticket:UUID?
    }
    private enum Stage {case idle,active(UInt64),settled(RemoteAnswer)}
    private var stage=Stage.idle
    var active:Bool{if case .active=stage{return true};return false}
    var activeWire:UInt64?{if case .active(let wire)=stage{return wire};return nil}
    var latest:RemoteAnswer?{if case .settled(let a)=stage{return a};return nil}
    var ticket:UUID?{pending.last?.ticket}
    func contains(_ ticket:UUID)->Bool{pending.contains{$0.ticket==ticket}}
    func owns(_ id:UInt64)->Bool{if case .active(let wire)=stage{return id==wire};return false}
    @discardableResult mutating func settle(_ body:String,result:RemoteAnswer.Result,controlMicros:Int?=nil,now:ContinuousClock.Instant = .now)->RemoteAnswer?{
        guard active,let request=pending.last,var a=answer(body) else{return nil}
        let time=request.started.duration(to:now).components
        if time.seconds>=0 && time.seconds<86400 && time.attoseconds>=0 {
            let elapsed=max(1,Int(time.seconds*1000+time.attoseconds/1_000_000_000_000_000))
            a.macMillis=elapsed
            if let us=controlMicros,us>0,us/1000<=elapsed {
                a.controlMillis=max(1,us/1000)
            }
        }
        a.result=result
        stage = .settled(a)
        return a
    }
    private var pending = [Request]()
    private(set) var current = 0
    mutating func begin(wire: UInt64, question: String,ticket:UUID?=nil,now:ContinuousClock.Instant = .now) {
        if let ticket,contains(ticket){return}
        current += 1
        stage = .active(wire)
        if pending.count >= 24 { pending.removeFirst() }
        pending.append(Request(wire: wire, started:now, turn: current, question: question,ticket:ticket))
    }
    func answer(_ body: String, wire: UInt64? = nil) -> RemoteAnswer? {
        guard !body.isEmpty, let q = pending.last(where: { item in
            wire.map { $0 == item.wire } ?? (item.turn == current)
        }) else { return nil }
        return RemoteAnswer(id: q.turn, question: q.question, text: String(body.prefix(4500)),ticket:q.ticket)
    }
    func isOlder(_ wire: UInt64) -> Bool {
        pending.contains { $0.wire == wire && $0.turn != current }
    }
}

struct PhoneHistory {
    private(set) var entries = [RemoteAnswer]()
    private(set) var current = 0
    // Remember an acknowledged question that gets redirected mid-answer.
    // It is never a result. An actual late receipt supersedes the placeholder.
    private var unfinished=[Int:String]()
    var earlier: [RemoteAnswer] {
        let complete=entries.filter{$0.id<current && $0.id>current-24}
        guard !unfinished.isEmpty else{return complete}
        let stopped=unfinished.compactMap{(id,prompt)->RemoteAnswer? in
            guard id<current,id>current-24 else{return nil}
            return RemoteAnswer(id:id,question:prompt,text:"Direction changed before Pilot finished.",result:.interrupted)
        }
        return (complete+stopped).sorted{$0.id<$1.id}
    }
    mutating func receive(turn: Int?, answer: RemoteAnswer?, pending:String?=nil) {
        guard let turn, turn >= current, turn >= 0 else { return }
        if current != turn{unfinished=unfinished.filter{$0.key>turn-24}}
        current = turn
        if let text=pending,turn>0,!text.isEmpty,text.utf8.count<=4000,
           unfinished[turn]==nil,!entries.contains(where:{$0.id==turn}){
            unfinished[turn]=text
        }
        guard let a = answer, a.id > max(0, turn - 24), a.id <= turn,
              !a.text.isEmpty, a.text.count <= 4500,
              !a.question.isEmpty, a.question.utf8.count <= 4000 else { return }
        unfinished.removeValue(forKey:a.id)
        if let i = entries.firstIndex(where: { $0.id == a.id }) {
            // Once the Mac settles this turn, an older progress packet cannot replace it.
            guard entries[i].result==nil || entries[i]==a else{return}
            entries[i] = a
        } else {
            entries.insert(a, at: entries.firstIndex(where: { $0.id > a.id }) ?? entries.endIndex)
            if entries.count > 24 { entries.removeFirst() }
        }
    }
}
