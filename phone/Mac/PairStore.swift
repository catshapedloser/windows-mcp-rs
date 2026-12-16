import Foundation
import Security
import CryptoKit

/// Private to the two Mac app variants. No exported Mach service or file API.
/// Only a Pilot pairing may cross this boundary. No generic keychain queries.
@objc(CPPairingStore) protocol PairStoreProtocol {
    func save(_ id:UUID,blob:Data,reply:@escaping(Int32)->Void)
    func get(_ id:UUID,reply:@escaping(Int32,Data?)->Void)
    func remove(_ id:UUID,reply:@escaping(Int32)->Void)
}

enum PairIdentity{
    static let service="com.circuitpaw.pilot.PairStore"
    /// Match Apple's leaf certificate literal, independent of app build number.
    static func requirement(forStore:Bool)->String?{
        var code:SecCode?,executable:SecStaticCode?,info:CFDictionary?
        guard SecCodeCopySelf([], &code)==errSecSuccess,let code,
              SecCodeCopyStaticCode(code,[],&executable)==errSecSuccess,let executable,
              SecCodeCopySigningInformation(executable,SecCSFlags(rawValue:kSecCSSigningInformation),&info)==errSecSuccess,
              let certificates=(info as? [String:Any])?[kSecCodeInfoCertificates as String] as? [SecCertificate],
              let cert=certificates.first else{return nil}
        let leaf=Insecure.SHA1.hash(data:SecCertificateCopyData(cert) as Data).map{String(format:"%02x",$0)}.joined()
        let bundle=forStore ? "identifier \"\(service)\"":
            "(identifier \"com.circuitpaw.pilot\" or identifier \"com.circuitpaw.pilot.phone\")"
        return bundle+" and certificate leaf = H\""+leaf+"\""
    }
}

/// A file keychain and a data protection keychain use different switches.
/// Never turn a background restore into a modal password request. Limit the
/// legacy switch to one synchronous call and restore the prior process state.
enum PairKeychain {
    static func quiet(_ work:()->OSStatus)->OSStatus {
        var prior:DarwinBoolean = false
        guard SecKeychainGetUserInteractionAllowed(&prior)==errSecSuccess,
              SecKeychainSetUserInteractionAllowed(false)==errSecSuccess else{return errSecInteractionNotAllowed}
        defer{SecKeychainSetUserInteractionAllowed(prior.boolValue)}
        return work()
    }
}
