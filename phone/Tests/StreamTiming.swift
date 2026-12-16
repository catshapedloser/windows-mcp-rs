#if PILOT_STREAM_CHECK
import AppKit
import ScreenCaptureKit
import CoreVideo

// Bounded to our own signed Parts desk fixture. Retain no images.
private func ink(_ image:CVPixelBuffer?)->Int{
    guard let image,CVPixelBufferGetPlaneCount(image)==2,
          CVPixelBufferLockBaseAddress(image,.readOnly)==kCVReturnSuccess else{return -1}
    defer{CVPixelBufferUnlockBaseAddress(image,.readOnly)}
    guard let base=CVPixelBufferGetBaseAddressOfPlane(image,0) else{return -1}
    let w=CVPixelBufferGetWidthOfPlane(image,0),h=CVPixelBufferGetHeightOfPlane(image,0)
    let stride=CVPixelBufferGetBytesPerRowOfPlane(image,0)
    var n=0
    for y in (h*67/100)..<(h*84/100){
        let row=base.advanced(by:y*stride).assumingMemoryBound(to:UInt8.self)
        for x in (w/20)..<(w*19/20) where row[x]<155{n+=1}
    }
    return n
}

@main @MainActor enum StreamTiming{
    static func main()async throws{
        guard CommandLine.arguments.count==3,let pid=pid_t(CommandLine.arguments[2]),pid>0,
              NSRunningApplication(processIdentifier:pid)?.executableURL?.lastPathComponent=="orders" else{exit(2)}
        guard let session=CGSessionCopyCurrentDictionary() as? [String:Any],
              session["kCGSSessionOnConsoleKey"] as? Bool==true, session["CGSSessionScreenIsLocked"] as? Bool != true else{print("locked");exit(7)}
        try await Task.sleep(for:.milliseconds(1200))
        let root=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
        func record() throws->[String:Any]{
            try JSONSerialization.jsonObject(with:Data(contentsOf:root.appendingPathComponent("result.json"))) as? [String:Any] ?? [:]
        }
        let row=try record()
        guard row["pid"] as? Int32==pid,row["saved"] as? Bool==false,let id=row["window"] as? UInt32,
              let live=(CGWindowListCopyWindowInfo(.optionIncludingWindow,id) as? [[String:Any]])?.first,
              live[kCGWindowOwnerPID as String] as? Int32==pid,
              live[kCGWindowName as String] as? String=="Parts desk" else{exit(3)}
        print("visible",live[kCGWindowIsOnscreen as String] as? Bool == true,live[kCGWindowAlpha as String] as? Double ?? 0)
        let clock=ProcessInfo.processInfo
        let started=clock.systemUptime
        let now={Int((clock.systemUptime-started)*1000)}
        var link:MacStream?
        let capture=try await MacStream.prepare(.window(id,pid),detail:.responsive,deliver:{sample in
            print("submit",now(),sample.body.count)
            link?.confirm(sample.sequence,submitted:true)
        },down:{_ in print("unavailable")})
        link=capture
        defer{capture.end();link=nil}
        capture.probe={kind,sample in
            if kind != .idle || sample != nil{print("capture",now(),kind.rawValue,ink(sample))}
        }
        try await capture.begin()
        for _ in 0..<250{
            if let snap=await capture.snapshot(),snap.frames>0{break}
            try await Task.sleep(for:.milliseconds(10))
        }
        guard let first=await capture.snapshot(),first.frames>0 else{exit(4)}
        try await Task.sleep(for:.milliseconds(450))
        FileManager.default.createFile(atPath:root.appendingPathComponent("capture-ready").path,contents:Data())
        print("start",now())
        for _ in 0..<600{
            if let next=try? record(),next["saved"] as? Bool==true{break}
            try await Task.sleep(for:.milliseconds(10))
        }
        guard try record()["saved"] as? Bool==true else{exit(6)}
        print("saved",now())
        let mode=ProcessInfo.processInfo.environment["STREAM_PROBE"] ?? "idle"
        if mode=="repair"{
            for _ in 0..<5{capture.inputChanged()}
        }
        try await Task.sleep(for:.milliseconds(1010))
        if let stats=await capture.snapshot(){print("stop",now(),stats.frames,stats.captured,stats.failed,stats.skipped,stats.requested,stats.recovered)}
    }
}
#endif
