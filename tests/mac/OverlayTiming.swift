// Passive field check. Run separately from Pilot, then give the actual app
// fresh instructions by hand. Never generates input or records screenshots.
// WindowServer geometry is an independent signal of presentation. It cannot
// establish the contents of a display or the moment a particular pixel changed.
import AppKit
import Foundation

@main struct OverlayTiming {
    static func main() {
        guard CommandLine.arguments.count==3, let pid=Int32(CommandLine.arguments[1]),
              let duration=Int(CommandLine.arguments[2]), (5...180).contains(duration),
              let app=NSRunningApplication(processIdentifier:pid),
              app.bundleIdentifier=="com.circuitpaw.pilot" else{exit(2)}
        let start=DispatchTime.now().uptimeNanoseconds
        func elapsed()->Double{ Double(DispatchTime.now().uptimeNanoseconds - start)/1e6 }
        var prior = "", samples=0, maxGap=0.0, last=0.0
        print("epoch_ms uptime_ms window_id:level:x:y:width:height")
        while !app.isTerminated && elapsed() < Double(duration)*1000 {
            autoreleasepool {
                let rows=CGWindowListCopyWindowInfo([.optionOnScreenOnly,.excludeDesktopElements],kCGNullWindowID) as? [[String:Any]] ?? []
                let frames=rows.compactMap{row -> String? in
                    guard row[kCGWindowOwnerPID as String] as? Int32 == pid,
                          let level=row[kCGWindowLayer as String] as? Int,
                          let id=row[kCGWindowNumber as String] as? UInt32,
                          let bounds=row[kCGWindowBounds as String] as? NSDictionary,
                          let r=CGRect(dictionaryRepresentation:bounds) else{return nil}
                    return [Int(id),level,Int(r.minX),Int(r.minY),Int(r.width),Int(r.height)].map(String.init).joined(separator:":")
                }.sorted().joined(separator:" ")
                let now=elapsed()
                maxGap=max(maxGap,now-last)
                last=now
                samples+=1
                if frames != prior {
                    print(Int(Date().timeIntervalSince1970*1000), String(format:"%.2f",now),frames)
                    fflush(stdout)
                    prior=frames
                }
            }
            Thread.sleep(forTimeInterval:0.007)
        }
        print("samples",samples,"max_gap_ms",String(format:"%.2f",maxGap))
    }
}
