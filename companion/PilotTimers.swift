import Foundation

/// Timers and reminders said in plain words. The core reads the sentence; this
/// keeps the time, across restarts, until each one has been seen.
final class PilotTimers{
    struct One:Codable,Equatable{let id:UUID;let due:Date;let seconds:Int;let what:String}

    private let file:URL
    private(set) var waiting:[One]=[]
    private var clocks:[UUID:Timer]=[:]
    /// Shows a due one. False while the screen cannot be seen, to try again.
    var show:(String)->Bool={_ in false}
    var chime:()->Void={}

    init(file:URL){
        self.file=file
        if let data=try? Data(contentsOf:file),let saved=try? JSONDecoder().decode([One].self,from:data){waiting=saved}
    }

    /// Arms what was saved. One that fell due while Pilot was closed rings now.
    func start(){waiting.forEach(arm)}

    /// Does what was asked and says what happened.
    func ask(_ ask:String,seconds:Int,what:String)->String{
        switch ask{
        case "set" where seconds>0:
            let one=One(id:UUID(),due:Date().addingTimeInterval(Double(seconds)),seconds:seconds,what:what)
            waiting.append(one);save();arm(one)
            let length=Self.spoken(seconds)
            return what.isEmpty ? "Timer set for \(length)" : "I’ll remind you in \(length): \(what)"
        case "cancel","cancel_all":
            guard let newest=waiting.last else{return "No timer is running"}
            let gone=ask=="cancel" ? [newest]:waiting
            gone.forEach{drop($0)}
            if gone.count>1{return "\(gone.count) timers cancelled"}
            return waiting.isEmpty ? "Timer cancelled" : "Newest timer cancelled, \(waiting.count) still running"
        case "left":
            guard let next=waiting.filter({$0.due>Date()}).min(by:{$0.due<$1.due}) else{return "No timer is running"}
            let left=Self.spoken(max(1,Int(next.due.timeIntervalSinceNow.rounded())))
            return next.what.isEmpty ? "\(left) left" : "\(left) left: \(next.what)"
        default:return "I did not catch how long"
        }
    }

    static func spoken(_ seconds:Int)->String{
        let parts=[(seconds/3600,"hour"),(seconds%3600/60,"minute"),(seconds%60,"second")]
        return parts.filter{$0.0>0}.map{"\($0.0) \($0.1)\($0.0==1 ? "":"s")"}.joined(separator:" ")
    }

    private func arm(_ one:One){wake(one,at:one.due,tries:0)}

    private func wake(_ one:One,at date:Date,tries:Int){
        let clock=Timer(fire:max(date,Date()),interval:0,repeats:false){[weak self] _ in self?.due(one,tries:tries)}
        RunLoop.main.add(clock,forMode:.common)
        clocks[one.id]=clock
    }

    private func due(_ one:One,tries:Int){
        guard waiting.contains(one) else{return}
        if tries==0{chime()}
        let text=one.what.isEmpty ? "Time’s up: \(Self.spoken(one.seconds))" : "Reminder: \(one.what)"
        // Held until the screen can show it, for up to an hour.
        if show(text) || tries>=720{drop(one)} else {wake(one,at:Date().addingTimeInterval(5),tries:tries+1)}
    }

    private func drop(_ one:One){
        clocks.removeValue(forKey:one.id)?.invalidate()
        waiting.removeAll{$0.id==one.id}
        save()
    }

    private func save(){try? JSONEncoder().encode(waiting).write(to:file,options:.atomic)}
}
