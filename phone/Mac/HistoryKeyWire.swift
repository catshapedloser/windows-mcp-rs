import Foundation

// Compiled into the HistoryKey helper. The keychain trusts that helper by the
// exact hash of its code, so changing this file, PairStore.swift or
// phone/HistoryKey makes it ask for the login password again, once.

@objc(CPHistoryKey) protocol HistoryKeyProtocol {
    func load(reply:@escaping(Int32,Data?)->Void)
    func keep(_ key:Data,reply:@escaping(Int32)->Void)
}

enum HistoryKeyWire{
    static let service="com.circuitpaw.pilot.HistoryKey"
    /// Same leaf certificate as the caller, under the helper's own name.
    static var helperRequirement:String?{
        PairIdentity.requirement(forStore:true)?.replacingOccurrences(of:PairIdentity.service,with:service)
    }
}
