import Foundation

@main struct CheckWriter {
    static func main()async throws{
        let uri=URL(fileURLWithPath:CommandLine.arguments[1])
        let input=try String(contentsOf:uri,encoding:.utf8)
        guard LocalWriter.available else{print("unavailable");exit(2)}
        for mode in ["reply","summary","shorter"]{
            let t=DispatchTime.now().uptimeNanoseconds
            let first=Meter()
            let value=try await LocalWriter.stream(mode:mode,source:input,revise:mode=="shorter" ? "One short sentence.":nil){ _ in
                await first.note(t)
            }
            let target=try LocalWriter.saveNew(value,in:uri.deletingLastPathComponent().deletingLastPathComponent())
            let info:[String:Any]=["mode":mode,"first_ms":await first.ms ?? -1,"total_ms":(DispatchTime.now().uptimeNanoseconds-t)/1_000_000,"file":target.lastPathComponent,"body":value]
            print(String(decoding:try JSONSerialization.data(withJSONObject:info,options:[.sortedKeys]),as:UTF8.self))
        }
    }
}
actor Meter{
    var ms:Int?
    func note(_ t:UInt64){
        if ms==nil {ms=Int((DispatchTime.now().uptimeNanoseconds-t)/1_000_000)}
    }
}
