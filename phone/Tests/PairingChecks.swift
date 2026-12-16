#if PILOT_REMOTE_PROOF && os(macOS)
import Foundation
import Network
import CryptoKit

// Real Network.framework connections to a disposable loopback listener.
// No accounts, display, persisted keys, or user device connections.
@MainActor @main struct PairingChecks {
    static func until(_ test:()->Bool,_ duration:Double = 2) async -> Bool {
        let start=ProcessInfo.processInfo.systemUptime
        while !test() && ProcessInfo.processInfo.systemUptime-start<duration {
            try? await Task.sleep(for:.milliseconds(3))
        }
        return test()
    }
    static func main() async throws {
        guard ProcessInfo.processInfo.environment["PILOT_LOOPBACK"]=="1" else{exit(64)}
        let count=Int(CommandLine.arguments.dropFirst().first ?? "") ?? 96
        var successful=0, resumed=0, zeroID=0, zeroMiss=0, unexpected=0,invalid=0
        var times=[Int]()
        var compatible=0
        for n in 0..<count {
            let host=PhoneHost()
            host.begin(name:"Pairing check")
            guard await until({host.offer != nil || !host.open}),
                  let offer=host.offer,let invite=Invitation.decode(offer.encoded),invite.address=="127.0.0.1" else{
                invalid+=1
                host.end();continue
            }
            let binaryZero=SHA256.hash(data:invite.key).prefix(16).contains(0)
            if binaryZero{zeroID+=1}
            func join(_ again:Bool,legacy:Bool=false) async ->Bool {
                var request=invite
                if legacy{request.label=nil}
                let client=PilotLink.phone(request)
                var closed=false
                let time=ProcessInfo.processInfo.systemUptime
                client.start(state:{ [weak client] event in
                    switch event{
                    case .online:client?.send(.join,Data("pilot/1".utf8))
                    case .closed:Task{@MainActor in closed=true}
                    default:break
                    }
                },receive:{_,_ in })
                let _=await until({host.linked || closed})
                let ok=host.linked && host.offer==nil
                if ok && !again{times.append(Int((ProcessInfo.processInfo.systemUptime-time)*1000))}
                client.close()
                if ok{guard await until({host.phase == .reconnect}) else{return false}}
                return ok
            }
            if await join(false){
                successful+=1
                if await join(true){resumed+=1}
                if !binaryZero && host.phase == .reconnect,await join(true,legacy:true){compatible+=1}
            }else if binaryZero{zeroMiss+=1}else{unexpected+=1}
            host.end()
            if n%48==47{try await Task.sleep(for:.milliseconds(30))}
        }
        times.sort()
        let result:[String:Any]=["requested":count,"joined":successful,"resumed":resumed,
            "olderPhonesConnected":compatible,"olderPhoneEligible":count-zeroID,
            "invalid":invalid,"legacyIdHasZero":zeroID,"missedWithZero":zeroMiss,
            "otherMisses":unexpected,"medianLocalMs":times.isEmpty ? -1:times[times.count/2],
            "p95LocalMs":times.isEmpty ? -1:times[(times.count-1)*95/100],
            "passed":successful==count && resumed==count && compatible==count-zeroID]
        print(String(decoding:try JSONSerialization.data(withJSONObject:result,options:[.sortedKeys]),as:UTF8.self))
        if successful != count || resumed != count || compatible != count-zeroID{exit(1)}
    }
}
#endif
