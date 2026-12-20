import AppKit
import Darwin

/// Parsed Cross-Device Fleet Health node status (`UF-04`), strictly mapped to
/// Pip's trans Liquid Glass palette (`pilotSky` / `pilotViolet` / `pilotRose`).
struct FleetNodeHealth: Equatable {
    let name: String
    let os: String
    let version: String
    let grade: String
    let guiReady: Bool
    let badge: String
    let fixHint: String?

    var paletteColor: NSColor {
        switch grade {
        case "healthy": return .pilotSky
        case "version_drift": return .pilotViolet
        default: return .pilotRose
        }
    }

    var shortStatus: String {
        switch grade {
        case "healthy": return version.isEmpty ? "OK" : "v\(version) OK"
        case "version_drift": return version.isEmpty ? "Drift" : "v\(version) drift"
        case "tcc_degraded": return "TCC needed"
        case "daemon_stopped": return "Stopped"
        case "auth_rejected": return "Auth"
        default: return "Offline"
        }
    }

    static func parseList(_ raw: Any?) -> [FleetNodeHealth] {
        guard let list = raw as? [[String: Any]] else { return [] }
        return list.compactMap { row in
            guard let name = row["name"] as? String, !name.isEmpty else { return nil }
            let hint = row["fix_hint"] as? String
            return FleetNodeHealth(
                name: name,
                os: row["os"] as? String ?? "",
                version: row["version"] as? String ?? "",
                grade: row["grade"] as? String ?? "host_offline",
                guiReady: row["gui_ready"] as? Bool ?? false,
                badge: row["badge"] as? String ?? name,
                fixHint: hint?.isEmpty == false ? hint : nil
            )
        }
    }
}

/// Links are opt in: one the owner connected comes back after a restart or a
/// dropped network until they disconnect it. They use existing SSH authorization.
/// No host passwords, copied keys, open TCP listeners or background login services.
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
    /// Where this Mac's current engine is, for a Mac that links to this one.
    static func writeEngine(_ core:URL,to dir:URL){
        try? Data(core.path.utf8).write(to:dir.appendingPathComponent("engine-path"),options:.atomic)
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
    private(set) var health: FleetNodeHealth?
    func applyHealth(_ info: FleetNodeHealth) {
        health = info
        let prefix: String
        switch state {
        case .offline, .failed: prefix = "Connect to " + peer.name
        case .connecting: prefix = "Cancel connection to " + peer.name
        case .online: prefix = "Disconnect " + peer.name
        case .closing: prefix = "Disconnecting " + peer.name
        }
        menu.title = "\(prefix) [\(info.shortStatus)]"
    }
    private var process:Process?
    private var input:Pipe?
    private var output:Pipe?
    private var nonce:UUID?
    private var ownedInode:ino_t?
    /// True while Pilot is reconnecting by itself, so it does not announce each try.
    private(set) var quiet=false
    private var resumed=false
    private var tries=0
    private var pending:DispatchWorkItem?
    /// Present while the owner wants this link, so it outlives Pilot.
    private var marker:String { directory.appendingPathComponent(peer.id+".linked").path }
    private var wanted:Bool {
        get{FileManager.default.fileExists(atPath:marker)}
        set{
            if newValue {FileManager.default.createFile(atPath:marker,contents:nil,attributes:[.posixPermissions:0o600])}
            else{try? FileManager.default.removeItem(atPath:marker)}
        }
    }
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
        case .offline,.failed: quiet=false;tries=0;connect()
        case .online,.connecting: wanted=false;close()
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
    /// Once per launch: bring back a link the owner left on.
    func resume(){
        guard !resumed else{return}
        resumed=true
        // A socket left behind means Pilot was stopped while this link was up.
        if clearLeftover() {wanted=true}
        if wanted {quiet=true;connect()}
    }
    /// Removes a socket file nothing answers on. ssh cannot open a tunnel over one.
    private func clearLeftover()->Bool{
        var st=stat()
        guard path.utf8.count<103,lstat(path,&st)==0,st.st_uid==getuid(),st.st_mode & S_IFMT == S_IFSOCK else{return false}
        let probe=socket(AF_UNIX,SOCK_STREAM,0)
        guard probe>=0 else{return false}
        defer{Darwin.close(probe)}
        var address=sockaddr_un()
        address.sun_family=sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of:&address.sun_path){ $0.copyBytes(from:path.utf8) }
        let answer=withUnsafePointer(to:&address){
            $0.withMemoryRebound(to:sockaddr.self,capacity:1){Darwin.connect(probe,$0,socklen_t(MemoryLayout<sockaddr_un>.size))}
        }
        guard answer != 0,errno==ECONNREFUSED else{return false}
        return unlink(path)==0
    }
    private func retry(){
        quiet=true
        let wait=[3.0,10,30,60,120,300][min(tries,5)]
        tries+=1
        let again=DispatchWorkItem{[weak self] in
            guard let self,wanted,state == .failed else{return}
            connect()
        }
        pending=again
        DispatchQueue.main.asyncAfter(deadline:.now()+wait,execute:again)
    }
    func connect(){
        guard state == .offline || state == .failed else{return}
        guard peer.valid,path.utf8.count<103 else{state = .failed;return}
        pending?.cancel();pending=nil
        _=clearLeftover()
        let ticket=UUID()
        nonce=ticket
        let session=ticket.uuidString.replacingOccurrences(of:"-",with:"").lowercased()
        let channel=Pipe()
        let response=Pipe()
        let command=Process()
        command.executableURL=URL(fileURLWithPath:"/usr/bin/ssh")
        // Run the engine of the other Mac's installed app, so an update there reaches this link.
        // The configured executable is for a Mac without the app.
        let remote="p=$(cat \"$HOME/Library/Application Support/CircuitPaw Pilot/engine-path\" 2>/dev/null); "
            + "[ -x \"$p\" ] && exec \"$p\" --peer-session "+session+"; "
            + "exec \"$HOME/"+peer.executable+"\" --peer-session "+session
        command.arguments=["-T","-o","BatchMode=yes","-o","StrictHostKeyChecking=yes","-o","ConnectTimeout=6",
                           "-o","ExitOnForwardFailure=yes","-o","StreamLocalBindMask=0177","-o","ServerAliveInterval=8",
                           "-o","ServerAliveCountMax=2","-o","ForwardAgent=no",
                           "-L",path+":/tmp/cpp-"+session+"/peer.rpc",peer.ssh,remote]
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
        wanted=true;tries=0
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
        let asked=state == .closing
        if state == .online {quiet=true}
        state=asked ? .offline:.failed
        if !asked && wanted {retry()}
    }
}
