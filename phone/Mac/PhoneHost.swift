import Foundation
import Network
import Darwin

/// A short invitation admits one phone. A saved task pairing switches to
/// a different key and port after the phone proves it stored the new key.
/// Neither the old code nor the QR remains an entry point.
@MainActor final class PhoneHost{
    enum Phase:Equatable{case idle,starting,offering,joined,reconnect,failed(String)}
    private(set) var phase:Phase = .idle
    private(set) var offer:Invitation?
    enum Pairing { case scan, pairedPhone, saved }
    private(set) var persistence:RemotePairing = .temporary
    var trustChanged:(()->Void)?
    private var bookmark:PhoneBookmark?
    private var prepared:PhoneBookmark?
    private var initialView:PhoneBookmark.Sharing?
    private var pending:NWListener?
    private var candidate:Invitation?
    private var proposalExpiry:Task<Void,Never>?
    private var endpointName=""
    private var mesh=""
    private var retry:Task<Void,Never>?
    private var retryCount=0
    private(set) var pairing=Pairing.scan
    private var listener:NWListener?
    private var channel:PilotLink?
    private var waiting:[ObjectIdentifier:PilotLink]=[:]
    private var deadline:Task<Void,Never>?
    private var token=UUID()
    private let accept=DispatchQueue(label:"app.circuitpaw.pair")
    var changed:((Phase)->Void)?
    var receive:((LinkPacket,Data)->Void)?
    var open:Bool{switch phase{case .idle,.failed:return false;default:return true}}
    var linked:Bool{phase == .joined}
    static func meshAddress()->String?{
        var start:UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&start)==0 else{return nil}
        defer{freeifaddrs(start)}
        var item=start
        while let info=item?.pointee{
            item=info.ifa_next
            guard let raw=info.ifa_addr,Int32(raw.pointee.sa_family)==AF_INET,
                  info.ifa_flags & UInt32(IFF_UP) != 0,
                  String(cString:info.ifa_name).hasPrefix("utun") else{continue}
            var host=[CChar](repeating:0,count:Int(NI_MAXHOST))
            if getnameinfo(raw,socklen_t(raw.pointee.sa_len),&host,socklen_t(host.count),nil,0,NI_NUMERICHOST)==0{
                let ip=String(cString:host)
                if Invitation.mesh(ip){return ip}
            }
        }
        return nil
    }
    private func transition(_ to:Phase){
        guard phase != to else{return}
        phase=to
        changed?(to)
    }
    private static func address()->String?{
        #if PILOT_REMOTE_PROOF
        if ProcessInfo.processInfo.environment["PILOT_LOOPBACK"]=="1"{return "127.0.0.1"}
        #endif
        return meshAddress()
    }
    func begin(name:String,pairing:Pairing = .scan,remember:PhoneBookmark?=nil){
        guard !open,pairing != .saved else{return}
        self.pairing=pairing
        endpointName=String(name.prefix(36))
        bookmark=remember
        prepared=pairing == .pairedPhone ? remember?.pending:nil
        persistence=remember != nil && remember?.saved==false ? .available:.temporary
        guard let ip=Self.address() else{transition(.failed("Connect Tailscale first."));return}
        mesh=ip
        token=UUID()
        transition(.starting)
        start(.invite)
    }
    func restoreOffer(_ store:PhoneBookmark,card:Invitation){
        guard !open,!store.saved,store.pending.enabled,card.pending(),card.label == .printable else{return}
        token=UUID()
        bookmark=store
        prepared=store.pending
        endpointName=card.name;mesh=card.address
        pairing = .pairedPhone;persistence = .available
        retryCount=0
        offer=card
        transition(.starting)
        start(.resume(card))
    }
    func restore(_ saved:PhoneBookmark,card:Invitation){
        guard !open,saved.enabled,card.durable else{return}
        token=UUID()
        bookmark=saved;prepared=nil
        endpointName=card.name
        mesh=card.address
        pairing = .saved
        persistence = .saved
        retryCount=0
        transition(.starting)
        start(.resume(card))
    }
    private enum Purpose {case invite, upgrade, resume(Invitation)}
    private func start(_ purpose:Purpose){
        let generation=token
        let key:Data
        let port:NWEndpoint.Port
        var staging=false
        switch purpose{
        case .invite:key=Invitation.secret();port = .any
        case .upgrade:key=Invitation.secret();port = .any;staging=true
        case .resume(let card):
            guard card.durable || (pairing == .pairedPhone && card.pending()) else{end("Invitation expired.");return}
            guard Self.address()==mesh,let chosen=NWEndpoint.Port(rawValue:card.port) else{retryRestore();return}
            key=card.key;port=chosen
        }
        let params=PilotLink.parameters(key,label:.printable,host:true)
        params.requiredLocalEndpoint = .hostPort(host:.init(mesh),port:port)
        params.allowLocalEndpointReuse = true
        do{
            let server=try NWListener(using:params)
            if staging{pending=server}else{listener=server}
            server.newConnectionHandler={ [weak self,weak server] c in
                Task{@MainActor in
                    guard let self,let server,self.token==generation,self.listener === server else{c.cancel();return}
                    self.accept(c)
                }
            }
            server.stateUpdateHandler={ [weak self,weak server] event in
                Task{@MainActor in
                    guard let self,let server,self.token==generation,
                          self.listener === server || self.pending === server else{return}
                    switch event{
                    case .ready:
                        guard let bound=server.port?.rawValue else{self.failed(server);return}
                        self.listening(server,key,bound)
                    case .failed,.cancelled:self.failed(server)
                    default:break
                    }
                }
            }
            server.start(queue:accept)
            if !staging {
                deadline?.cancel()
                deadline=Task{[weak self,weak server] in
                    try? await Task.sleep(for:.seconds(10))
                    guard !Task.isCancelled,let self,let server,self.listener === server,
                          self.phase == .starting else{return}
                    self.failed(server)
                }
            }
        }catch{
            if staging{discardProposal()}
            else if pairing == .saved || prepared?.enabled == true{retryRestore()}
            else{end("Couldn’t start pairing.")}
        }
    }
    private func listening(_ server:NWListener,_ key:Data,_ port:UInt16){
        let lifetime:Int64=pairing == .pairedPhone ? Invitation.preparedLifetime:180
        if pending === server{
            guard persistence == .saving,linked,candidate==nil else{return}
            let card=Invitation(address:mesh,port:port,name:endpointName,key:key,expires:0,label:.printable,remembered:true)
            guard card.durable,port != listener?.port?.rawValue else{discardProposal();return}
            candidate=card
            channel?.send(.provision,json:card)
            return
        }
        guard phase == .starting else{return}
        deadline?.cancel()
        retryCount=0
        if pairing == .saved {transition(.reconnect);return}
        if pairing == .pairedPhone,let offer {
            let now=Int64(Date().timeIntervalSince1970)
            guard offer.pending(at:now),offer.port==port else{end("The phone invitation expired.");return}
            transition(.offering)
            expire(after:Int(offer.expires-now),reason:"That code expired. Pair again.")
            return
        }
        let card=Invitation(address:mesh,port:port,name:endpointName,key:key,
                            expires:Int64(Date().timeIntervalSince1970)+lifetime,label:.printable)
        guard card.validDestination && (pairing == .pairedPhone || Invitation.decode(card.encoded) != nil) else{
            end("Couldn’t make a code. Try again.");return
        }
        if pairing == .pairedPhone,let prepared,!prepared.enroll(card){
            end("Can’t save this invitation. Check the Mac login.");return
        }
        offer=card
        transition(.offering)
        expire(after:Int(lifetime),reason:"That code expired. Pair again.")
    }
    private func failed(_ server:NWListener){
        if pending === server{discardProposal();return}
        if pairing == .saved || prepared?.enabled == true{retryRestore()}else{end("Link closed. Check Tailscale.")}
    }
    private func retryRestore(){
        guard let bookmark=pairing == .saved ? self.bookmark:prepared,bookmark.enabled else{end("Phone link paused.");return}
        if pairing == .pairedPhone,offer?.pending() != true{end("The phone invitation expired.");return}
        let generation=token
        deadline?.cancel()
        let failing=listener;listener=nil;failing?.cancel()
        if !linked{transition(.starting)}
        for link in waiting.values{link.close()}
        waiting.removeAll()
        retry?.cancel()
        let wait=min(15,1 << min(retryCount,4))
        retryCount+=1
        retry=Task{[weak self] in
            try? await Task.sleep(for:.seconds(wait))
            guard !Task.isCancelled,let self,self.token==generation,bookmark.enabled else{return}
            guard !self.linked,let saved=bookmark.read() else{self.retryRestore();return}
            self.transition(.starting)
            self.start(.resume(saved))
        }
    }
    private func propose(){
        guard persistence == .available,bookmark?.saved==false,linked else{return}
        persistence = .saving
        trustChanged?()
        proposalExpiry=Task{[weak self] in
            try? await Task.sleep(for:.seconds(10))
            if !Task.isCancelled {self?.discardProposal()}
        }
        start(.upgrade)
    }
    private func confirm(_ ack:Data){
        guard persistence == .saving,let candidate,let pending else{return}
        guard ack==Data(candidate.id.utf8),bookmark?.enroll(candidate,sharing:initialView)==true else{discardProposal();return}
        proposalExpiry?.cancel();proposalExpiry=nil
        let old=listener
        listener=pending
        self.pending=nil
        self.candidate=nil
        old?.cancel()
        pairing = .saved
        initialView=nil
        persistence = .saved
        trustChanged?()
    }
    private func discardProposal(){
        proposalExpiry?.cancel();proposalExpiry=nil
        let unused=pending;pending=nil;unused?.cancel()
        candidate=nil
        if persistence == .saving {
            persistence = .unavailable
            trustChanged?()
        }
    }
    private func expire(after seconds:Int,reason:String?){
        deadline?.cancel()
        deadline=Task{[weak self] in
            try? await Task.sleep(for:.seconds(seconds))
            if !Task.isCancelled{self?.end(reason)}
        }
    }
    private func allowed(_ address:IPv4Address)->Bool{
        let ip=address.rawValue.map{String($0)}.joined(separator:".")
        #if PILOT_REMOTE_PROOF
        if ip=="127.0.0.1" && ProcessInfo.processInfo.environment["PILOT_LOOPBACK"]=="1"{return true}
        #endif
        return Invitation.mesh(ip)
    }
    private func accept(_ connection:NWConnection){
        guard phase == .offering || phase == .reconnect,waiting.count<4,
              case .hostPort(let host,_) = connection.endpoint,
              case .ipv4(let address)=host,
              allowed(address) else{connection.cancel();return}
        let link=PilotLink(connection,role:.host)
        let id=ObjectIdentifier(link)
        waiting[id]=link
        let generation=token
        link.start(state:{[weak self,weak link] event in
            if case .closed=event{
                Task{@MainActor in
                    guard let self,let link,self.token==generation else{return}
                    self.waiting.removeValue(forKey:id)
                    if self.channel === link{self.leave()}
                }
            }
        },receive:{[weak self,weak link] kind,body in
            Task{@MainActor in
                guard let self,let link,self.token==generation else{return}
                if self.channel === link{
                    if kind == .disconnect{self.leave()}
                    else if kind == .remember && body.isEmpty{self.propose()}
                    else if kind == .stored{self.confirm(body)}
                    else if kind != .join{self.receive?(kind,body)}
                }else if kind == .join,body==Data("pilot/1".utf8),self.waiting[id] === link,self.channel==nil{
                    self.deadline?.cancel()
                    // Consume the short-lived invitation on the first join.
                    // A relaunch may never turn it back into a second invitation.
                    self.initialView=self.prepared?.marker?.sharing
                    if let prepared=self.prepared,prepared.saved,!prepared.forget(){
                        link.close();self.end("Couldn’t retire this invitation.");return
                    }
                    self.prepared=nil
                    self.offer=nil;self.channel=link
                    self.waiting.removeValue(forKey:id)
                    for candidate in self.waiting.values{candidate.close()}
                    self.waiting.removeAll()
                    self.transition(.joined)
                }else{link.close()}
            }
        })
    }
    func send(_ kind:LinkPacket,_ body:Data=Data()){channel?.send(kind,body)}
    func publish(_ status:RemoteStatus){channel?.send(.status,json:status)}
    func frames()->((VideoPacket)->Void)?{
        guard let link=channel else{return nil}
        return { [weak link] sample in link?.sendFrame(sample) }
    }
    func sounds()->((Data)->Void)?{
        guard let link=channel else{return nil}
        return { [weak link] bytes in link?.send(.sound,bytes) }
    }
    private func leave(){
        channel?.close();channel=nil
        transition(.reconnect)
        discardProposal()
        if pairing != .saved{expire(after:1800,reason:nil)}
    }
    func end(_ message:String?=nil,quitting:Bool=false){
        token=UUID()
        retry?.cancel();retry=nil
        discardProposal()
        if !quitting{_ = prepared?.forget()}
        prepared=nil;initialView=nil
        persistence = .temporary;bookmark=nil
        deadline?.cancel();deadline=nil
        if !quitting || pairing != .saved{channel?.send(.disconnect)}
        channel?.close();channel=nil
        for link in waiting.values{link.close()}
        waiting.removeAll()
        listener?.cancel();listener=nil;offer=nil
        transition(message.map(Phase.failed) ?? .idle)
    }
}
