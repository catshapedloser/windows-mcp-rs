// Checks the run history key rules with both keychains faked. Not part of any app build.
//
//   swiftc -parse-as-library phone/Mac/PairStore.swift phone/Mac/HistoryKeyWire.swift phone/Mac/HistoryKey.swift phone/Tests/HistoryKeyChecks.swift -o /tmp/keychecks && /tmp/keychecks
import Foundation
import Security

private let old=Data(repeating:1,count:32),held=Data(repeating:2,count:32),new=Data(repeating:3,count:32)

/// A keychain pretend: what each read answers, and what the rules did with it.
private final class Fake{
    var helper=HistoryKey.Answer(status:errSecItemNotFound,data:nil)
    var quiet=HistoryKey.Answer(status:errSecItemNotFound,data:nil)
    var asked=HistoryKey.Answer(status:errSecItemNotFound,data:nil)
    var keepStatus=errSecSuccess
    var boxes=0
    var kept=[Data]()
    func run(create:Bool=true,records:Bool=false)->HistoryKey.Outcome{
        HistoryKey.resolve(HistoryKey.Sources(
            held:{[self] in helper},
            oldQuietly:{[self] in quiet},
            oldAsking:{[self] in boxes+=1;return asked},
            keep:{[self] in kept.append($0);return keepStatus},
            fresh:{new}),mayCreate:create,hasRecords:{records})
    }
}
private func answer(_ status:OSStatus,_ data:Data?=nil)->HistoryKey.Answer{.init(status:status,data:data)}

@main enum HistoryKeyChecks{
    static func main(){
        var failed=0
        func check(_ ok:Bool,_ name:String){if !ok{failed+=1;print("FAIL \(name)")}}

        var f=Fake();f.helper=answer(errSecSuccess,held)
        check(f.run() == .key(held) && f.boxes==0 && f.kept.isEmpty,"the helper's key is used as it is")

        f=Fake();f.helper=answer(errSecInteractionNotAllowed)
        check(f.run() == .locked && f.boxes==0 && f.kept.isEmpty,"a locked keychain creates nothing")

        f=Fake()
        check(f.run() == .key(new) && f.kept==[new] && f.boxes==0,"first run makes a key without asking")

        f=Fake()
        check(f.run(create:false) == .missing && f.kept.isEmpty,"reading alone never creates a key")

        f=Fake()
        check(f.run(records:true) == .missing && f.kept.isEmpty,"records with no key are not sealed over")

        f=Fake();f.quiet=answer(errSecSuccess,old)
        check(f.run(records:true) == .key(old) && f.kept==[old] && f.boxes==0,"an open old key moves over silently")

        f=Fake();f.quiet=answer(errSecInteractionNotAllowed);f.asked=answer(errSecSuccess,old)
        check(f.run(create:false,records:true) == .key(old) && f.kept==[old] && f.boxes==1,"a closed old key asks once and moves over")

        for no in [errSecAuthFailed,errSecUserCanceled]{
            f=Fake();f.quiet=answer(errSecInteractionNotAllowed);f.asked=answer(no)
            check(f.run(create:false,records:true) == .key(new) && f.kept==[new] && f.boxes==1,"saying no starts a new key")
        }

        f=Fake();f.quiet=answer(errSecInteractionNotAllowed);f.asked=answer(errSecInteractionNotAllowed)
        check(f.run(records:true) == .locked && f.kept.isEmpty,"no way to ask means try again later")

        f=Fake();f.keepStatus=errSecNotAvailable
        check(f.run() == .locked,"a key the helper would not keep is not used")

        f=Fake();f.keepStatus=errSecDuplicateItem
        var reads=0
        let raced=HistoryKey.resolve(HistoryKey.Sources(
            held:{reads+=1;return reads==1 ? answer(errSecItemNotFound):answer(errSecSuccess,held)},
            oldQuietly:{f.quiet},oldAsking:{f.asked},keep:{_ in errSecDuplicateItem},fresh:{new}),
            mayCreate:true,hasRecords:{false})
        check(raced == .key(held),"losing a race takes the key that won")

        f=Fake();f.quiet=answer(errSecSuccess,Data(repeating:9,count:8));f.asked=f.quiet
        check(f.run() == .locked && f.kept.isEmpty,"an item of the wrong size is left alone")

        print(failed==0 ? "history key checks passed":"\(failed) failed")
        exit(failed==0 ? 0:1)
    }
}
