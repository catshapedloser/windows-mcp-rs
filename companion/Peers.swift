import AppKit
import Darwin

/// Links are opt in, per session. They use existing SSH authorization. No host
/// passwords, copied keys, open TCP listeners or background login services.
struct Peer:Codable,Sendable {
    let id:String
    let name:String
    let ssh:String
    let executable:String
    var valid:Bool{
        id.range(of:"^[a-z0-9][a-z0-9_]{0,24}$",options:.regularExpression) != nil &&
        !["live","hub","overlay"].contains(id) &&
        name.count<=48 && !name.isEmpty &&
        ssh.range(of:"^[a-zA-Z0-9_][a-zA-Z0-9_@.\\-]{0,200}$",options:.regularExpression) != nil &&
        executable.range(of:"^[a-zA-Z0-9][a-zA-Z0-9_./\\-]{1,200}$",options:.regularExpression) != nil &&
        !executable.contains("..")
    }
    static func read(from dir:URL)->[Peer]{
        let privateList=dir.appendingPathComponent("Peers.json")
        let url=FileManager.default.fileExists(atPath:privateList.path) ? privateList:Bundle.main.url(forResource:"Peers",withExtension:"json")
        guard let url,let bytes=try? Data(contentsOf:url),bytes.count<64_000,
              let list=try? JSONDecoder().decode([Peer].self,from:bytes),
              list.allSatisfy({$0.valid}),Set(list.map(\.id)).count==list.count else{return []}
        return list
    }
    static func writeIndex(_ peers:[Peer],to dir:URL)throws{
        let rows=peers.map{ ["name":$0.name,"aliases":[$0.id],"os":"macos","url":"pilot+unix://"+$0.id] as [String:Any] }
        let data=try JSONSerialization.data(withJSONObject:["nodes":rows],options:[.sortedKeys])
        try data.write(to:dir.appendingPathComponent("pilot-peers.json"),options:.atomic)
    }
}

@MainActor final class PeerLink:NSObject {
    enum State {case offline,connecting,online,closing,failed}
    private(set) var state:State = .offline {didSet{
        switch state {
        case .offline,.failed:menu.title="Connect to "+peer.name
        case .connecting: menu.title="Cancel connection to "+peer.name
        case .online:menu.title="Disconnect "+peer.name
        case .closing:menu.title="Disconnecting "+peer.name
        }
        changed?(state)
    }}
    let peer:Peer
    let menu=NSMenuItem()
    let directory:URL
    private var process:Process?
    private var input:Pipe?
    private var output:Pipe?
    private var nonce:UUID?
    private var ownedInode:ino_t?
    private var path:String { directory.appendingPathComponent(peer.id+".rpc").path }
    var changed:((State)->Void)?
    init(_ peer:Peer,dir:URL){
        self.peer=peer;directory=dir
        super.init()
        menu.title="Connect to "+peer.name
        menu.target=self;menu.action=#selector(toggle)
    }
    @objc func toggle(){
        switch state {
        case .offline,.failed: connect()
        case .online,.connecting: close()
        case .closing: break
        }
    }
    private func forgetSocket(){
        guard let ownedInode else{return}
        var st=stat()
        if lstat(path,&st)==0,st.st_uid==getuid(),st.st_ino==ownedInode,
           st.st_mode & S_IFMT == S_IFSOCK {unlink(path)}
        self.ownedInode=nil
    }
    func connect(){
        guard state == .offline || state == .failed else{return}
        guard peer.valid,path.utf8.count<103 else{state = .failed;return}
        let ticket=UUID()
        nonce=ticket
        let session=ticket.uuidString.replacingOccurrences(of:"-",with:"").lowercased()
        let channel=Pipe()
        let response=Pipe()
        let command=Process()
        command.executableURL=URL(fileURLWithPath:"/usr/bin/ssh")
        command.arguments=["-T","-o","BatchMode=yes","-o","StrictHostKeyChecking=yes","-o","ConnectTimeout=6",
                           "-o","ExitOnForwardFailure=yes","-o","StreamLocalBindMask=0177","-o","ServerAliveInterval=8",
                           "-o","ServerAliveCountMax=2","-o","ForwardAgent=no",
                           "-L",path+":/tmp/cpp-"+session+"/peer.rpc",peer.ssh,
                           "exec \"$HOME/"+peer.executable+"\" --peer-session "+session]
        command.standardInput=channel;command.standardOutput=response;command.standardError=FileHandle.nullDevice
        command.terminationHandler={ [weak self] _ in
            DispatchQueue.main.async { [weak self] in self?.ended(ticket) }
        }
        response.fileHandleForReading.readabilityHandler={ [weak self] handle in
            let data=handle.availableData
            if data.isEmpty {handle.readabilityHandler=nil;return}
            if String(decoding:data,as:UTF8.self).hasPrefix("PILOT_READY "){
                DispatchQueue.main.async { [weak self] in self?.ready(ticket) }
            }
        }
        do{
            state = .connecting
            try command.run()
            process=command;input=channel;output=response
        }catch{state = .failed;response.fileHandleForReading.readabilityHandler=nil;return}
        DispatchQueue.main.asyncAfter(deadline:.now()+12){[weak self] in
            guard let self,nonce==ticket,state == .connecting else{return}
            process?.terminate()
        }
    }
    private func ready(_ ticket:UUID){
        guard nonce==ticket,state == .connecting else{return}
        var s=stat()
        guard lstat(path,&s)==0, s.st_uid==getuid(),s.st_mode & S_IFMT == S_IFSOCK,s.st_mode & 0o077 == 0 else{
            process?.terminate();return
        }
        ownedInode=s.st_ino
        state = .online
    }
    func control(_ cmd:String){
        guard state == .online, ["pause","stop","resume"].contains(cmd) else{return}
        try? input?.fileHandleForWriting.write(contentsOf:Data((cmd+"\n").utf8))
    }
    func close(){
        guard let proc=process,proc.isRunning else{return}
        let before=state
        state = .closing
        if before == .online {try? input?.fileHandleForWriting.write(contentsOf:Data("close\n".utf8))}
        try? input?.fileHandleForWriting.close()
        forgetSocket()
        if before == .connecting {proc.terminate()}
        DispatchQueue.main.asyncAfter(deadline:.now()+3){ if proc.isRunning{proc.terminate()} }
    }
    private func ended(_ ticket:UUID){
        guard nonce==ticket else{return}
        output?.fileHandleForReading.readabilityHandler=nil
        forgetSocket()
        process=nil;output=nil;input=nil;nonce=nil
        state=state == .closing ? .offline:.failed
    }
}
