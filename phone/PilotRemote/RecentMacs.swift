import Foundation
import Security

/// Session invitations have a short reconnect window. A saved task
/// permission survives an app restart. Neither kind ever syncs to iCloud.
@MainActor final class RecentMacs {
    private struct Session:Codable {
        let card:Invitation
        let lastUsed:Date
        var selected:Bool?=nil
        func valid(at now:Date)->Bool {
            if card.durable{return true}
            let elapsed=now.timeIntervalSince(lastUsed)
            return card.remembered != true && card.validDestination && Invitation.mesh(card.address)
                && elapsed >= -30 && elapsed<=1800
        }
    }
    private var saved=[Session]()
    #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
    private(set) var testWriteStatus:OSStatus?
    #endif
    #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
    private static let service="app.circuitpaw.PilotRemote.trial"
    #else
    private static let service="app.circuitpaw.PilotRemote.session"
    #endif
    private let key:[CFString:Any]=[
        kSecClass:kSecClassGenericPassword,
        kSecAttrService:RecentMacs.service,
        kSecAttrAccount:"recent",
        kSecAttrSynchronizable:false
    ]
    var cards:[Invitation]{saved.map(\.card)}
    var preferred:Invitation?{saved.first{$0.card.durable && $0.selected==true}?.card}
    init(){reload()}
    func reload(){
        guard let data=read(),data.count<25000,
              let values=try? JSONDecoder().decode([Session].self,from:data) else{return}
        saved=Array(values.prefix(8))
        prune()
    }
    private func read()->Data?{
        var query=key
        query[kSecMatchLimit]=kSecMatchLimitOne
        query[kSecReturnData]=true
        var result:CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary,&result)==errSecSuccess else{return nil}
        return result as? Data
    }
    @discardableResult func note(_ card:Invitation)->Bool{
        let now=Date()
        let previous=saved
        saved.removeAll{!$0.valid(at:now) || $0.card.id==card.id || ($0.card.address==card.address && (card.durable || !$0.card.durable))}
        for i in saved.indices{saved[i].selected=false}
        if !card.durable && saved.contains(where:{$0.card.address==card.address && $0.card.durable}){
            return persist()
        }
        // A temporary session cannot evict a user's saved Mac.
        if saved.count>=8 {
            guard let expendable=saved.lastIndex(where:{!$0.card.durable}) else{saved=previous;return false}
            saved.remove(at:expendable)
        }
        saved.insert(.init(card:card,lastUsed:now,selected:card.durable),at:0)
        let ok=persist()
        if !ok && card.durable{saved=previous}
        return ok
    }
    func clearSelection(){
        guard saved.contains(where:{$0.selected==true}) else{return}
        for i in saved.indices{saved[i].selected=false}
        _=persist()
    }
    func prune(){
        let n=saved.count,now=Date()
        saved.removeAll{!$0.valid(at:now)}
        if saved.count != n{_=persist()}
    }
    @discardableResult func forget(_ card:Invitation)->Bool{
        let previous=saved
        saved.removeAll{$0.card.id==card.id}
        guard persist() else{saved=previous;return false}
        return true
    }
    private func persist()->Bool{
        if saved.isEmpty{
            let status=SecItemDelete(key as CFDictionary)
            return status==errSecSuccess || status==errSecItemNotFound
        }
        guard let bytes=try? JSONEncoder().encode(saved) else{return false}
        let values:[CFString:Any]=[kSecValueData:bytes,kSecAttrAccessible:kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
        var status=SecItemUpdate(key as CFDictionary,values as CFDictionary)
        if status==errSecItemNotFound{
            let record=key.merging(values,uniquingKeysWith:{_,v in v})
            status=SecItemAdd(record as CFDictionary,nil)
        }
        #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
        testWriteStatus=status
        #endif
        return status==errSecSuccess && read()==bytes
    }
}
