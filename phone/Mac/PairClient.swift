import Foundation
import Security

/// A reply can race a connection failure. Take only the first answer and
/// limit time waiting for an unresponsive login keychain.
final class PairClient {
    struct Result {let status:OSStatus;let data:Data?}
    private let lock=NSLock()
    private var result:Result?
    private let signal=DispatchSemaphore(value:0)
    private func finish(_ status:OSStatus,_ data:Data?=nil){
        lock.withLock{
            guard result==nil else{return}
            result=Result(status:status,data:data)
            signal.signal()
        }
    }
    enum Request{case save(Data),get,remove}
    static func call(_ op:Request,_ id:UUID)->Result{
        let client=PairClient()
        let denied=Result(status:errSecNotAvailable,data:nil)
        guard let rule=PairIdentity.requirement(forStore:true) else{return denied}
        let c=NSXPCConnection(serviceName:PairIdentity.service)
        c.setCodeSigningRequirement(rule)
        c.remoteObjectInterface=NSXPCInterface(with:PairStoreProtocol.self)
        c.invalidationHandler={client.finish(errSecNotAvailable)}
        c.interruptionHandler={client.finish(errSecNotAvailable)}
        c.activate()
        defer{c.invalidate()}
        guard let service=c.remoteObjectProxyWithErrorHandler({_ in client.finish(errSecNotAvailable)}) as? PairStoreProtocol else{return denied}
        switch op{
        case .save(let data):service.save(id,blob:data){client.finish($0)}
        case .get:service.get(id){client.finish($0,$1)}
        case .remove:service.remove(id){client.finish($0)}
        }
        _=client.signal.wait(timeout:.now()+1.5)
        return client.lock.withLock{client.result ?? denied}
    }
}
