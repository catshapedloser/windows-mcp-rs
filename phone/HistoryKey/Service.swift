import Foundation
import Security

/// Owns one keychain item, the key for run history, and nothing else. On
/// demand, app scoped, no login item, no network, no window. Keep it small: see
/// HistoryKeyWire.swift for why a change here is not free.
private final class KeyService:NSObject,NSXPCListenerDelegate,HistoryKeyProtocol {
    private let queue=DispatchQueue(label:"app.circuitpaw.pilot.history-key")
    private let requirement=PairIdentity.requirement(forStore:false)
    private var item:[CFString:Any]{
        [kSecClass:kSecClassGenericPassword,kSecAttrService:"com.circuitpaw.pilot.run-history.v2",
         kSecAttrAccount:"history",kSecAttrSynchronizable:false]
    }
    func listener(_ listener:NSXPCListener,shouldAcceptNewConnection peer:NSXPCConnection)->Bool{
        guard peer.effectiveUserIdentifier==getuid(),let requirement else{return false}
        peer.setCodeSigningRequirement(requirement)
        peer.exportedInterface=NSXPCInterface(with:HistoryKeyProtocol.self)
        peer.exportedObject=self
        peer.activate()
        return true
    }
    func load(reply:@escaping(Int32,Data?)->Void){
        queue.async{[self] in
            var query=item
            query[kSecMatchLimit]=kSecMatchLimitOne
            query[kSecReturnData]=true
            var data:CFTypeRef?
            let status=PairKeychain.quiet{SecItemCopyMatching(query as CFDictionary,&data)}
            let value=data as? Data
            reply(status,status==errSecSuccess && value?.count==32 ? value:nil)
        }
    }
    func keep(_ key:Data,reply:@escaping(Int32)->Void){
        guard key.count==32 else{reply(errSecParam);return}
        queue.async{[self] in
            var query=item
            query[kSecAttrLabel]="CircuitPaw Pilot history key"
            query[kSecValueData]=key
            reply(PairKeychain.quiet{SecItemAdd(query as CFDictionary,nil)})
        }
    }
}

@main enum HistoryKeyHelper {
    private static let delegate=KeyService()
    static func main(){
        let listener=NSXPCListener.service()
        listener.delegate=delegate
        listener.resume()
    }
}
