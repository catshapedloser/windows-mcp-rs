import Foundation
import Security
import LocalAuthentication
import Darwin

/// Device-only keychain data, plus a private local reference that lets an
/// owner pause reconnect without forgetting the phone. Only task links can
/// persist. No credentials, MAC addresses, or host names in the reference.
@MainActor final class PhoneBookmark {
    enum Mode:String,Codable {case enabled,paused}
    enum Owner:String,Codable {case service}
    struct Sharing:Codable,Equatable {
        enum Policy:String,Codable {case watch,control}
        let policy:Policy
        let detail:Int
    }
    struct Marker:Codable,Equatable {
        let account:UUID
        var mode:Mode
        var owner:Owner?=nil
        var sharing:Sharing?=nil
    }
    enum Readiness:String {case unpaired,paused,ready,unavailable,locked,absent,invalid,waitingForNetwork}
    private(set) var readiness = Readiness.unpaired
    private let file:URL
    private let awaitingFirstUse:Bool
    var pending:PhoneBookmark{PhoneBookmark(file.deletingLastPathComponent(),pending:true)}
    private let service="app.circuitpaw.pilot.trusted-phone"
    private(set) var marker:Marker?
    var saved:Bool {marker != nil}
    var enabled:Bool {marker?.mode == .enabled}
    init(_ dir:URL,pending:Bool=false) {
        awaitingFirstUse=pending
        file=dir.appendingPathComponent(pending ? "pending-iphone.json":"paired-iphone.json")
        var info=stat()
        guard lstat(file.path,&info)==0,info.st_uid==getuid(),info.st_mode & S_IFMT==S_IFREG,
              info.st_mode & 0o077==0,info.st_size<1024,info.st_nlink==1,
              let data=try? Data(contentsOf:file) else{return}
        marker=try? JSONDecoder().decode(Marker.self,from:data)
        readiness = saved ? enabled ? .unavailable:.paused:.invalid
    }
    private func key(_ id:UUID)->[CFString:Any]{
        [kSecClass:kSecClassGenericPassword,kSecAttrAccount:id.uuidString,
         kSecAttrService:service,kSecAttrSynchronizable:false]
    }
    private func oldRead(_ id:UUID)->PairClient.Result{
        var q=key(id)
        q[kSecMatchLimit]=kSecMatchLimitOne
        q[kSecReturnData]=true
        let context=LAContext()
        context.interactionNotAllowed=true
        q[kSecUseAuthenticationContext]=context
        var value:CFTypeRef?
        let status=PairKeychain.quiet{SecItemCopyMatching(q as CFDictionary,&value)}
        return .init(status:status,data:value as? Data)
    }
    private func fetch(_ id:UUID,_ owner:Owner?)->Invitation?{
        let entry=owner == .service ? PairClient.call(.get,id):oldRead(id)
        guard entry.status==errSecSuccess else{
            switch entry.status{
            case errSecInteractionNotAllowed,errSecAuthFailed:readiness = .locked
            case errSecItemNotFound:readiness = .absent
            default:readiness = .unavailable
            }
            return nil
        }
        guard let bytes=entry.data,bytes.count<1100,
              let card=try? JSONDecoder().decode(Invitation.self,from:bytes),
              (awaitingFirstUse ? card.pending():card.durable) else{readiness = .invalid;return nil}
        readiness = .ready
        return card
    }
    func read()->Invitation?{marker.flatMap{fetch($0.account,$0.owner)}}
    private func write(_ item:Marker)->Bool{
        let root=file.deletingLastPathComponent()
        var info=stat()
        guard lstat(root.path,&info)==0,info.st_uid==getuid(),info.st_mode & S_IFMT==S_IFDIR,
              info.st_mode & 0o077==0 else{return false}
        let tmp=root.appendingPathComponent(".pair-"+UUID().uuidString)
        defer{try? FileManager.default.removeItem(at:tmp)}
        do {
            let data=try JSONEncoder().encode(item)
            try data.write(to:tmp,options:.withoutOverwriting)
            guard chmod(tmp.path,0o600)==0,try Data(contentsOf:tmp)==data,rename(tmp.path,file.path)==0 else{return false}
            marker=item
            return true
        }catch{return false}
    }
    func enroll(_ card:Invitation,sharing:Sharing?=nil)->Bool{
        guard !saved,(awaitingFirstUse ? card.pending() && card.label == .printable:card.durable),
              let data=try? JSONEncoder().encode(card) else{return false}
        let item=Marker(account:UUID(),mode:.enabled,owner:.service,sharing:sharing)
        guard PairClient.call(.save(data),item.account).status==errSecSuccess else{return false}
        guard let copy=fetch(item.account,item.owner),copy.id==card.id,copy.port==card.port,copy.address==card.address,
              write(item) else{
            _=PairClient.call(.remove,item.account)
            return false
        }
        return true
    }
    @discardableResult func enable(_ enabled:Bool)->Bool{
        guard var item=marker else{return false}
        item.mode=enabled ? .enabled:.paused
        return marker==item || write(item)
    }
    /// Persist the main display policy only for this one pairing. Every
    /// single-window scope stays in memory for the current session.
    @discardableResult func share(_ value:Sharing?)->Bool{
        guard var item=marker else{return false}
        item.sharing=value
        return marker==item || write(item)
    }
    @discardableResult func forget()->Bool{
        guard let marker else{return true}
        guard enable(false) else{return false}
        let result=marker.owner == .service ? PairClient.call(.remove,marker.account).status:
            PairKeychain.quiet{SecItemDelete(key(marker.account) as CFDictionary)}
        guard result==errSecSuccess || result==errSecItemNotFound else{return false}
        guard unlink(file.path)==0 || errno==ENOENT else{return false}
        self.marker=nil;readiness = .unpaired
        return true
    }
}
