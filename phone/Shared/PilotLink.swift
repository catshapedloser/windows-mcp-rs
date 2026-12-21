import Foundation
import Security
import Network
import CryptoKit

enum ReplyAction:String,Codable,Sendable {
    case save,shorten
}
struct ReplyRequest:Codable,Sendable{
    let action:ReplyAction
    let digest:Data
    init(_ action:ReplyAction,text:String){self.action=action;self.digest=Self.id(text)}
    static func id(_ text:String)->Data{Data(SHA256.hash(data:Data(text.utf8)))}
    func matches(_ text:String)->Bool{digest==Self.id(text)}
}

/// The invitation exists only while the owner has opened Devices to pair.
/// The QR is the secret. Never display it in logs, filenames or status text.
struct Invitation:Codable,Sendable {
    let address:String
    let port:UInt16
    let name:String
    let key:Data
    let expires:Int64
    enum Label:String,Codable,Sendable {case printable}
    var label:Label?=nil
    // A saved link is delivered over an authenticated channel only. It can
    // never be scanned, pasted or selected as a bootstrap invitation.
    var remembered:Bool?=nil
    var durable:Bool {
        guard remembered==true,expires==0,label == .printable,validDestination else{return false}
        #if PILOT_REMOTE_PROOF
        if address=="127.0.0.1"{return true}
        #endif
        return Self.mesh(address)
    }
    func replaces(_ original:Self)->Bool{
        durable && !original.durable && original.address==address && original.name==name &&
        original.port != port && original.id != id
    }
    var id:String{Data(SHA256.hash(data:key).prefix(12)).base64EncodedString()}
    static func mesh(_ address:String)->Bool{
        let p=address.split(separator:".",omittingEmptySubsequences:false)
        guard p.count==4,p.allSatisfy({v in UInt8(v).map{String($0)==String(v)} ?? false}) else{return false}
        return p[0]=="100" && (64...127).contains(Int(p[1]) ?? -1)
    }
    static func unusable(_ name:String)->String{"Can't use \(name.isEmpty ? "that Mac":name). Pair it again from Pilot settings on that Mac."}
    var validDestination:Bool{
        port>=1024 && ![8000,8010,9222,9223].contains(port) &&
        key.count==32 && name.count<=36 && !name.isEmpty &&
        name.unicodeScalars.allSatisfy{!CharacterSet.controlCharacters.contains($0)}
    }
    var encoded:String{
        guard remembered != true,let bytes=try? JSONEncoder().encode(self) else{return ""}
        return "pilot1."+bytes.base64EncodedString()
    }
    static func decode(_ value:String,now:Int64=Int64(Date().timeIntervalSince1970))->Invitation?{
        guard value.hasPrefix("pilot1."),value.utf8.count<1100,
              let bytes=Data(base64Encoded:String(value.dropFirst(7))),
              let item=try? JSONDecoder().decode(Invitation.self,from:bytes),
              item.validDestination,item.remembered != true,item.expires>=now,item.expires<now+600 else{return nil}
        if mesh(item.address){return item}
        #if PILOT_REMOTE_PROOF
        if item.address=="127.0.0.1"{return item}
        #endif
        return nil
    }
    static func secret()->Data{SymmetricKey(size:.bits256).withUnsafeBytes{Data($0)}}
}

enum LinkPacket:UInt8,Sendable{
    case join=1,status,stop,request,point,scroll,text,view,ping,pong,disconnect,frame=50,credit,refresh,keyboard,model,speech,release,reply
    case remember=64,provision,stored,resume,forget,instruction,sound,quickCommand,quickAck,handoffItem,handoffAck
    var maxLength:Int{switch self{
    case .frame:return 4*1024*1024
    case .handoffItem:return 3*1024*1024
    case .status:return 65536
    case .model:return 1024
    case .sound:return ViewSound.most
    case .text,.request,.speech:return 8192
    case .instruction:return 24576
    case .quickCommand:return 512
    case .quickAck:return 256
    case .handoffAck:return 512
    default:return 768
    }}
}

/// A saved phone can request the specific view the Mac owner allowed.
/// Connecting never starts a capture. The next connection starts in tasks.
enum RemoteViewState:String,Codable,Sendable {
    case setup,locked,permission,preview,control,starting,live
}
// Keep the original viewState vocabulary readable by an older paired phone.
enum RemoteViewHold:String,Codable,Sendable {
    case macNotice, unchecked, pickerOnly
    var instruction:String{
        switch self{
        case .macNotice:return "Review the screen access notice already on your Mac. Tasks still work."
        case .unchecked:return "Pilot couldn’t check screen access. Tasks still work."
        case .pickerOnly:return "Pick a window on the Mac to share from this test build."
        }
    }
}
enum RemoteViewRequest:UInt8,Sendable {case start=1,finish,settings,whole,soundOn,soundOff}
enum RemotePairing:String,Codable,Sendable {case temporary,available,saving,saved,unavailable}
enum RemoteWorker:String,Codable,Sendable {case onDevice,connecting,connected,offline}
enum PilotBuild{
    static let installed=number(Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String)
    static func number(_ raw:String?)->String?{
        guard let raw,!raw.isEmpty,raw.utf8.count<=18,
              raw.utf8.allSatisfy({(48...57).contains($0)||$0==46}),
              raw.split(separator:".",omittingEmptySubsequences:false).allSatisfy({!$0.isEmpty}) else{return nil}
        return raw
    }
}
/// Only freshly created previews travel here, never a window or unrelated file.
/// Include the turn so a late response cannot decorate the next request.
struct RemotePicture:Codable,Equatable,Sendable{
    let turn:Int
    let label:String
    let png:Data
    let draft:Bool
    let width:Int
    let height:Int
    var valid:Bool{
        guard turn>0, !label.isEmpty,label.count<=72,(33...24000).contains(png.count),
              (1...320).contains(width),(1...256).contains(height),
              png.prefix(8)==Data([137,80,78,71,13,10,26,10]),
              png[12..<16]==Data("IHDR".utf8) else{return false}
        let size={ (i:Int) in png[i..<(i+4)].reduce(0){$0*256+Int($1)} }
        return size(16)==width && size(20)==height
    }
}
struct RemoteStatus:Codable,Sendable{
    var device:String
    var state:String
    var activity:String
    var note:String
    var prompt:String
    var reply:String
    var canSave:Bool
    var canShorten:Bool
    var tasksOnly:Bool
    var model:String
    var canDirect:Bool
    var canControl:Bool
    var aspect:Double
    var quality:String
    var media:Bool
    var agents:[String]
    var models:[String]
    // Optional additions keep previous Pilot Remote releases compatible.
    var turn:Int?=nil
    var completed:RemoteAnswer?=nil
    var catalog:RemoteModels?=nil
    var pairing:RemotePairing?=nil
    var provider:RemoteWorker?=nil
    var providerDetail:String?=nil
    var handledBy:String?=nil
    var processing:Bool?=nil
    var canResume:Bool?=nil
    var conversation:UUID?=nil
    var focus:ActionFocus?=nil
    var marks:[RemoteMark]?=nil
    var followsActions:Bool?=nil
    var viewState:RemoteViewState?=nil
    var viewHold:RemoteViewHold?=nil
    var macBuild:String?=nil
    var controlSetup:Bool?=nil
    var picture:RemotePicture?=nil
    var numbered:Bool?=nil
    var ticket:UUID?=nil
    /// Which monitor the picture shows, when the Mac has more than one.
    var screen:String?=nil
    /// This Mac understands double tap, right click and drag.
    var hands:Bool?=nil
    /// This Mac takes `quick` words. An older one would read them as the real ones.
    var quickEar:Bool?=nil
    /// `PhoneControlState.code` on this Mac.
    var phoneControl:String?=nil
    var phoneVia:String?=nil
    /// True while the agent has the view zoomed in on part of the screen.
    var zoomed:Bool?=nil
    /// This Mac honours `phone` on a request. An older one would do it on itself.
    var phoneTarget:Bool?=nil
    /// Backward-compatible UF-09 Goal Timeline & Fleet Health mirror fields.
    var goalStep:Int?=nil
    var goalTotal:Int?=nil
    var pauseReason:String?=nil
    var canUndo:Bool?=nil
    var fleetOk:Int?=nil
    var fleetWarn:Int?=nil
    /// Backward-compatible UF-17 / UF-18 / UF-20 / UF-13 / UF-22 mirror fields.
    var sessionEpoch:UInt64?=nil
    var activeHoldID:UInt64?=nil
    var holdUntilMs:UInt64?=nil
    var holdSummary:String?=nil
    var goalID:String?=nil
    var goalTitle:String?=nil
    var goalState:String?=nil
    var goalStepLabel:String?=nil
    var goalElapsed:Int?=nil
    var goalRecent:[String]?=nil
    var goalConstraints:[String]?=nil
    var recentGoals:[RemoteGoalReceipt]?=nil
    var fleetNodes:[RemoteFleetNode]?=nil
    var privacyRedactions:Int?=nil
    var privacyZeroRetention:Bool?=nil
    var efficiencyBadge:String?=nil
    /// Backward-compatible UF-15 / UF-19 Local AI Switcher & 7-day Efficiency Ledger fields.
    var localModels:[RemoteLocalModel]?=nil
    var activeLocalModelKey:String?=nil
    var localFellBackFromPin:Bool?=nil
    var localSavingsPill:String?=nil
    var efficiencySummary:RemoteEfficiencySummary?=nil
    /// Backward-compatible UF-23 Plain-English Failure Autopsy & Safe Recovery card.
    var failureAutopsy:RemoteFailureAutopsy?=nil
    /// Backward-compatible UF-24 Zero-Leak Quiet Focus & Screen-Share Shield status.
    var quietFocusShield:RemoteFocusShield?=nil
    /// Backward-compatible UF-25 One-Tap Goal Recipe Pinning cards.
    var pinnedRecipes:[RemotePinnedRecipe]?=nil
    /// Backward-compatible UF-26 Cross-Device Session Continuity card.
    var sessionContinuity:RemoteSessionContinuity?=nil
    /// Backward-compatible UF-27 Live Fleet Auto-Heal & 1-Click Reconnect cards.
    var fleetHealCards:[RemoteFleetHealCard]?=nil
    /// Backward-compatible AF-30 / UF-16 Live Voice Partial-Bind & Barge-In telemetry.
    var voiceLiveTelemetry:RemoteVoiceLiveTelemetry?=nil
    /// Backward-compatible Local AI Speedometer & Zero-Harm telemetry.
    var localSpeedometer:RemoteLocalSpeedometer?=nil
    /// Backward-compatible AF-43 Gaming-Safe Peer Shield status.
    var gameShield:RemoteGameShieldStatus?=nil
    /// Backward-compatible UF-29 Calm Goal-Completion Digest pill.
    var goalDigest:RemoteGoalDigest?=nil
    /// Backward-compatible UF-30 "What Changed?" Diff & 1-Tap Selective Rollback sheet.
    var changeDiff:RemoteChangeDiffSheet?=nil
    /// Backward-compatible UF-31 Full-Duplex Live Voice + Screen Barge-In Rail.
    var duplexVoiceRail:RemoteDuplexVoiceRail?=nil
    /// Backward-compatible UF-32 Visual Progress & Speedometer Growth Card.
    var growthCard:RemoteGrowthCard?=nil
    /// Backward-compatible UF-33 Privacy Shield & 1-Tap Zero-Retention Wipe Drawer.
    var privacyDrawer:RemotePrivacyShieldDrawer?=nil
    /// Backward-compatible UF-34 Universal Model & Effort Switcher Pill.
    var modelSwitcher:RemoteModelEffortSwitcher?=nil
    /// Backward-compatible UF-35 Live Stream Health & Quality Control Strip.
    var streamHealth:RemoteStreamHealthStrip?=nil
    /// Backward-compatible UF-36 Plain-English Live Action Timeline & Safe Step-Recovery Drawer.
    var actionTimeline:RemoteActionTimelineDrawer?=nil
    /// Backward-compatible UF-37 Plain-English Commit-Gate Preview Card.
    var commitGate:RemoteCommitGatePreview?=nil
    /// Backward-compatible UF-38 Local-vs-Cloud Speed & Savings Comparison Pill.
    var localVsCloud:RemoteLocalVsCloudPill?=nil
}
extension Data{
    mutating func pilotAppend<T:FixedWidthInteger>(_ raw:T){
        var v=raw.bigEndian
        Swift.withUnsafeBytes(of:&v){append(contentsOf:$0)}
    }
    func pilotRead<T:FixedWidthInteger>(_ type:T.Type,_ offset:Int)->T?{
        guard offset>=0,offset<=count-MemoryLayout<T>.size else{return nil}
        return withUnsafeBytes{$0.loadUnaligned(fromByteOffset:offset,as:type).bigEndian}
    }
}
/// The wire runs over a TLS connection with a fresh 256-bit pairing key
/// and low-latency TCP. Inbound commands have separate size and direction limits.
final class PilotLink:@unchecked Sendable{
    enum Role:Sendable{case host,phone}
    enum State:Sendable{case connecting,online,closed}
    let role:Role
    private let connection:NWConnection
    private let lane=DispatchQueue(label:"com.circuitpaw.phone.link",qos:.userInteractive)
    private enum Stage {case connecting,ready,ended}
    private var stage=Stage.connecting
    private var ended:Bool{stage == .ended}
    private var stateChange:((State)->Void)?
    private var receive:((LinkPacket,Data)->Void)?
    private(set) var lastActivity=DispatchTime.now().uptimeNanoseconds
    private var expiry:DispatchSourceTimer?
    init(_ connection:NWConnection,role:Role){
        self.connection=connection;self.role=role
    }
    static func parameters(_ key:Data,label:Invitation.Label?,host:Bool=false)->NWParameters{
        let security=NWProtocolTLS.Options()
        let tls=security.securityProtocolOptions
        let legacy=Data(SHA256.hash(data:key).prefix(16))
        // Older clients treated a binary digest as a string. Network.framework
        // rejects embedded NULs. The label is printable, the 256-bit key is
        // still random binary. Compatibility labels use that same key.
        let id=label == .printable ? legacy.base64EncodedData():legacy
        let psk=key.withUnsafeBytes{DispatchData(bytes:$0)}
        let identity=id.withUnsafeBytes{DispatchData(bytes:$0)}
        sec_protocol_options_set_min_tls_protocol_version(tls,.TLSv12)
        sec_protocol_options_set_max_tls_protocol_version(tls,.TLSv12)
        // TLS_PSK_WITH_AES_128_GCM_SHA256, no certificate or anonymous fallback.
        sec_protocol_options_append_tls_ciphersuite(tls,tls_ciphersuite_t(rawValue:0x00A8)!)
        sec_protocol_options_add_pre_shared_key(tls,psk as __DispatchData,identity as __DispatchData)
        if host,label == .printable,!legacy.contains(0) {
            let prior=legacy.withUnsafeBytes{DispatchData(bytes:$0)}
            sec_protocol_options_add_pre_shared_key(tls,psk as __DispatchData,prior as __DispatchData)
        }
        let tcp=NWProtocolTCP.Options()
        tcp.noDelay=true;tcp.connectionTimeout=6;tcp.enableKeepalive=true
        tcp.keepaliveIdle=8;tcp.keepaliveCount=3;tcp.keepaliveInterval=2
        let p=NWParameters(tls:security,tcp:tcp)
        p.includePeerToPeer=false
        return p
    }
    static func phone(_ invitation:Invitation)->PilotLink{
        let c=NWConnection(host:.init(invitation.address),port:.init(rawValue:invitation.port)!,using:parameters(invitation.key,label:invitation.label))
        return PilotLink(c,role:.phone)
    }
    func start(state:@escaping(State)->Void,receive:@escaping(LinkPacket,Data)->Void){
        lane.async{[weak self] in
            guard let self,!self.ended else{return}
            self.stateChange=state;self.receive=receive
            self.connection.stateUpdateHandler={ [weak self] next in
                guard let self,!self.ended else{return}
                #if PILOT_REMOTE_PROOF && os(macOS)
                switch next{
                case .waiting(let e),.failed(let e):FileHandle.standardError.write(Data("Transport status \(e.errorCode)\n".utf8))
                default:break
                }
                #endif
                switch next{
                case .ready:
                    guard self.stage == .connecting else{return}
                    self.stage = .ready
                    self.lastActivity=DispatchTime.now().uptimeNanoseconds
                    self.stateChange?(.online);self.header()
                // A waiting connection can recover when a route comes back.
                // A broken *established* channel must renew its join instead.
                case .waiting where self.role == .phone && self.stage == .connecting:break
                case .failed,.cancelled,.waiting:self.finish()
                default:break
                }
            }
            self.stateChange?(.connecting)
            self.connection.start(queue:self.lane)
            let tick=DispatchSource.makeTimerSource(queue:self.lane)
            self.expiry=tick
            tick.schedule(deadline:.now()+8,repeating:3)
            tick.setEventHandler{[weak self] in
                guard let self else{return}
                let limit:UInt64=self.stage == .connecting ? 7_000_000_000:16_000_000_000
                if DispatchTime.now().uptimeNanoseconds-self.lastActivity>limit{self.finish()}
            }
            tick.resume()
        }
    }
    func send(_ kind:LinkPacket,_ contents:Data=Data()){
        guard contents.count<=kind.maxLength else{return}
        var data=Data(capacity:5+contents.count)
        data.append(kind.rawValue);data.pilotAppend(UInt32(contents.count));data.append(contents)
        connection.send(content:data,completion:.contentProcessed{[weak self] error in if error != nil{self?.close()}})
    }
    func sendFrame(_ frame:VideoPacket){
        guard frame.size<=LinkPacket.frame.maxLength else{return}
        var data=Data(capacity:5+frame.size)
        data.append(LinkPacket.frame.rawValue);data.pilotAppend(UInt32(frame.size))
        frame.append(to:&data)
        connection.send(content:data,completion:.contentProcessed{[weak self] error in if error != nil{self?.close()}})
    }
    func send<T:Encodable>(_ kind:LinkPacket,json:T){
        if let bytes=try? JSONEncoder().encode(json){send(kind,bytes)}
    }
    func close(){lane.async{self.finish()}}
    private func finish(){
        guard !ended else{return}
        stage = .ended
        expiry?.cancel();expiry=nil
        connection.stateUpdateHandler=nil
        connection.cancel()
        stateChange?(.closed)
        receive=nil;stateChange=nil
    }
    deinit{connection.cancel()}
    private func header(){
        guard !ended else{return}
        connection.receive(minimumIncompleteLength:5,maximumLength:5){[weak self] data,_,_,error in
            guard let self,!self.ended else{return}
            guard error==nil,let data,data.count==5,
                  let raw=data.first,let kind=LinkPacket(rawValue:raw),
                  let n=data.pilotRead(UInt32.self,1),n<=kind.maxLength else{self.finish();return}
            switch (self.role,kind){
            case (.host,.frame),(.host,.sound),(.host,.status),(.host,.pong),(.host,.provision),(.host,.quickAck):self.finish();return
            case (.phone,.status),(.phone,.pong),(.phone,.disconnect),(.phone,.frame),(.phone,.sound),(.phone,.provision),(.phone,.quickAck):break
            case (.phone,_):self.finish();return
            default:break
            }
            if n==0{self.deliver(kind,Data());return}
            let size=Int(n)
            self.connection.receive(minimumIncompleteLength:size,maximumLength:size){[weak self] body,_,_,err in
                guard let self,!self.ended else{return}
                guard err==nil,let body,body.count==size else{self.finish();return}
                self.deliver(kind,body)
            }
        }
    }
    private func deliver(_ kind:LinkPacket,_ body:Data){
        lastActivity=DispatchTime.now().uptimeNanoseconds
        if kind == .ping && role == .host{send(.pong,body)}
        else{receive?(kind,body)}
        header()
    }
}
/// `quick` words come from the rough, early ear: the Mac may get ready on them, never act.
struct RemoteSpeech:Codable,Sendable{let text:String;let final:Bool;var ticket:UUID?=nil;var quick:Bool?=nil;var phone:Bool?=nil}
