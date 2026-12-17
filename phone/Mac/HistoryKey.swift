import Foundation
import Security

/// The key that seals run history, held by a helper that stays the same from
/// build to build so an update never brings up the keychain password box.
enum HistoryKey{
    struct Answer{let status:OSStatus;let data:Data?}
    enum Outcome:Equatable{case key(Data),locked,missing}
    /// The two places a key can be, as closures so the rules can be checked without a keychain.
    struct Sources{
        var held:()->Answer
        /// The key the app itself made before the helper existed, never showing a password box.
        var oldQuietly:()->Answer
        /// The same key, allowed to ask. This is the last time it can.
        var oldAsking:()->Answer
        var keep:(Data)->OSStatus
        var fresh:()->Data
    }
    static func resolve(_ from:Sources,mayCreate:Bool,hasRecords:()->Bool)->Outcome{
        let held=from.held()
        if let key=usable(held){return .key(key)}
        // Anything but "no such item" means it may exist and be out of reach: make nothing.
        guard held.status==errSecItemNotFound else{return .locked}
        var old=from.oldQuietly()
        if usable(old)==nil,old.status != errSecItemNotFound{old=from.oldAsking()}
        let chosen:Data
        if let key=usable(old){
            chosen=key
        }else if old.status==errSecItemNotFound{
            guard mayCreate,!hasRecords() else{return .missing}
            chosen=from.fresh()
        }else if old.status==errSecUserCanceled || old.status==errSecAuthFailed{
            // Said no to the box: start a new key rather than ask again. The
            // old records and their key stay where they are.
            chosen=from.fresh()
        }else{
            return .locked
        }
        let kept=from.keep(chosen)
        if kept==errSecSuccess{return .key(chosen)}
        if kept==errSecDuplicateItem,let key=usable(from.held()){return .key(key)}
        return .locked
    }
    private static func usable(_ answer:Answer)->Data?{
        answer.status==errSecSuccess && answer.data?.count==32 ? answer.data:nil
    }

    /// False for tests, tools and unsigned builds, which keep their own key.
    static var helperBundled:Bool{
        let helper=Bundle.main.bundleURL.appendingPathComponent("Contents/XPCServices/HistoryKey.xpc")
        return FileManager.default.fileExists(atPath:helper.path) && HistoryKeyWire.helperRequirement != nil
    }
    static func held()->Answer{
        ask{helper,reply in helper.load{reply($0,$1)}}
    }
    static func keep(_ key:Data)->OSStatus{
        ask{helper,reply in helper.keep(key){reply($0,nil)}}.status
    }
    private static func ask(_ send:(HistoryKeyProtocol,@escaping(Int32,Data?)->Void)->Void)->Answer{
        var answer=Answer(status:errSecNotAvailable,data:nil)
        guard let rule=HistoryKeyWire.helperRequirement else{return answer}
        let link=NSXPCConnection(serviceName:HistoryKeyWire.service)
        link.setCodeSigningRequirement(rule)
        link.remoteObjectInterface=NSXPCInterface(with:HistoryKeyProtocol.self)
        link.activate()
        defer{link.invalidate()}
        // Synchronous, so the reply has arrived, or failed, before this returns.
        guard let helper=link.synchronousRemoteObjectProxyWithErrorHandler({_ in}) as? HistoryKeyProtocol else{return answer}
        send(helper){answer=Answer(status:$0,data:$1)}
        return answer
    }
}
