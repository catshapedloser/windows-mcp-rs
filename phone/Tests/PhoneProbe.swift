// A second native consumer of production packets. Takes a short-lived test
// invitation over stdin and writes only counts and timings.
import Network
import Foundation

@main struct PeerCheck{
    static func main(){
        guard let envelope=try? JSONSerialization.jsonObject(with:FileHandle.standardInput.readDataToEndOfFile()) as? [String:Any],
              let code=envelope["invitation"] as? String,let ticket=Invitation.decode(code),
              ticket.name=="Pilot Lab" else{exit(3)}
        let client=PilotLink.phone(ticket)
        let start=ProcessInfo.processInfo.systemUptime
        var count=0
        client.start(state:{state in
            switch state{
            case .online:
                print("securely joined",Int((ProcessInfo.processInfo.systemUptime-start)*1000),"ms")
                client.send(.join,Data("pilot/1".utf8))
            case .closed:print("closed after",Int((ProcessInfo.processInfo.systemUptime-start)*1000),"ms");exit(4)
            default:break
            }
        },receive:{kind,body in
            if kind == .status,let s=try? JSONDecoder().decode(RemoteStatus.self,from:body){print("status",s.state,s.media)}
            if kind == .frame,let packet=VideoPacket.read(body){
                var reply=Data();reply.pilotAppend(packet.sequence);client.send(.credit,reply)
                count+=1
                if count==4{print("samples",count,"latest",packet.width,packet.height);exit(0)}
            }
        })
        DispatchQueue.main.asyncAfter(deadline:.now()+12){print("deadline");exit(9)}
        dispatchMain()
    }
}
