import Foundation
import CryptoKit

// A short code is a public bookmark for a Mac, never the pairing secret.
// The full invitation is delivered separately in the app's own container.
extension Invitation {
    static func deviceNumber(_ address:String)->String{
        let digest=SHA256.hash(data:Data(("CircuitPaw Device 1/"+address).utf8))
        let value=digest.prefix(4).reduce(UInt64(0)){($0<<8)|UInt64($1)}
        return String(format:"%06llu",100000+value%900000)
    }
    var number:String{Self.deviceNumber(address)}
    var displayNumber:String{String(number.prefix(3))+" "+number.suffix(3)}
    static func digits(_ input:String)->String?{
        let s=input.filter{!$0.isWhitespace && $0 != "-"}
        guard s.count==6,s.allSatisfy({$0.isASCII && $0.isNumber}) else{return nil}
        return s
    }
    static let preparedLifetime:Int64=8*3600
    func pending(at now:Int64=Int64(Date().timeIntervalSince1970))->Bool{
        guard validDestination,remembered != true,expires>now,expires<=now+Self.preparedLifetime+60 else{return false}
        #if PILOT_REMOTE_PROOF
        if address=="127.0.0.1"{return true}
        #endif
        return Self.mesh(address)
    }
    static func delivered(_ data:Data,now:Int64=Int64(Date().timeIntervalSince1970))->[Self]{
        guard data.count<12000,let cards=try? JSONDecoder().decode([Invitation].self,from:data),cards.count<=8 else{return []}
        return cards.filter{$0.pending(at:now)}
    }
}
