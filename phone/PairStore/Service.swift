import Foundation
import Security

/// Keep the device-only keychain owner small and stable across Pilot updates.
/// This is an on-demand, app-scoped XPC service. It has no login item,
/// listeners on the network, export command or user-facing windows.
private final class PairService:NSObject,NSXPCListenerDelegate,PairStoreProtocol {
    private let queue=DispatchQueue(label:"app.circuitpaw.pilot.pairing")
    private let requirement=PairIdentity.requirement(forStore:false)
    private let namespace="app.circuitpaw.pilot.saved-phone.v2"
    private func key(_ id:UUID)->[CFString:Any]{
        [kSecClass:kSecClassGenericPassword,kSecAttrAccount:id.uuidString,
         kSecAttrService:namespace,kSecAttrSynchronizable:false]
    }
    func listener(_ listener:NSXPCListener,shouldAcceptNewConnection peer:NSXPCConnection)->Bool{
        guard peer.effectiveUserIdentifier==getuid(),let requirement else{return false}
        // service() defers creation of its underlying XPC endpoint until
        // resume(). Apply the same signing check to every peer before use.
        peer.setCodeSigningRequirement(requirement)
        peer.exportedInterface=NSXPCInterface(with:PairStoreProtocol.self)
        peer.exportedObject=self
        peer.activate()
        return true
    }
    func save(_ id:UUID,blob:Data,reply:@escaping(Int32)->Void){
        guard (1...1100).contains(blob.count) else{reply(errSecParam);return}
        queue.async{[self] in
            var q=key(id)
            q[kSecAttrLabel]="CircuitPaw Pilot paired iPhone"
            q[kSecValueData]=blob
            reply(PairKeychain.quiet{SecItemAdd(q as CFDictionary,nil)})
        }
    }
    func get(_ id:UUID,reply:@escaping(Int32,Data?)->Void){
        queue.async{[self] in
            var q=key(id)
            q[kSecMatchLimit]=kSecMatchLimitOne
            q[kSecReturnData]=true
            var data:CFTypeRef?
            let status=PairKeychain.quiet{SecItemCopyMatching(q as CFDictionary,&data)}
            let value=data as? Data
            reply(status,status==errSecSuccess && (value?.count ?? 0)<=1100 ? value:nil)
        }
    }
    func remove(_ id:UUID,reply:@escaping(Int32)->Void){
        queue.async{[self] in reply(PairKeychain.quiet{SecItemDelete(key(id) as CFDictionary)})}
    }
}

@main enum PairStore {
    private static let delegate=PairService()
    static func main(){
        let listener=NSXPCListener.service()
        listener.delegate=delegate
        listener.resume()
    }
}
