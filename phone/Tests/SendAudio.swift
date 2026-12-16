import Foundation

/// Feed the simulator live recognition events from an existing English speech
/// installation when Apple's speech assets are unavailable in Simulator.
/// This test only accepts a recorded file, never a microphone.
@main struct SendAudio{
    static func main()async throws{
        guard CommandLine.arguments.count==3 else{exit(2)}
        let start=ContinuousClock.now
        let url=URL(fileURLWithPath:CommandLine.arguments[2])
        guard FileManager.default.createFile(atPath:url.path,contents:Data(),attributes:[.posixPermissions:0o600]) else{exit(3)}
        let file=try FileHandle(forWritingTo:url)
        defer{try? file.close()}
        @Sendable func event(_ row:[String:Any]){
            var fields=row
            let delta=start.duration(to:.now).components
            fields["millis"]=delta.seconds*1000+delta.attoseconds/1_000_000_000_000_000
            if var bytes=try? JSONSerialization.data(withJSONObject:fields){
                bytes.append(10);try? file.write(contentsOf:bytes)
            }
        }
        let speech=PilotSpeech(result:{_,final,text,end in
            event(["text":text,"final":final,"end":end])
        })
        try await speech.run(file:URL(fileURLWithPath:CommandLine.arguments[1]))
        event(["finished":true])
    }
}
