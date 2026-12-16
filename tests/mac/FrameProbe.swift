import AppKit
import MetalKit
import Foundation

// A click-through 72 point display sample. Measure actual drawable
// presentation timestamps and existing counters only. A display timing check
// must never create a capture, ask for access or record another app.
final class FrameCounter:@unchecked Sendable{
    let lock=NSLock()
    private var times=[Double]()
    private(set) var skipped=0
    private var stats=[[String:Any]]()
    func frame(_ t:Double){ lock.lock();defer{lock.unlock()};if t>0{times.append(t)}else{skipped+=1} }
    func record(_ packet:[String:Any]){
        guard packet["phase"] as? String=="stats" else{return}
        lock.lock();defer{lock.unlock()}
        var row=packet;row["clock"]=CACurrentMediaTime()
        stats.append(row)
    }
    func snapshot()->([Double],[[String:Any]]){
        lock.lock();defer{lock.unlock()}
        return (times.sorted(),stats)
    }
}

@main struct Probe {
    @MainActor static func main(){
        let app=NSApplication.shared
        app.setActivationPolicy(.accessory)
        DispatchQueue.main.async {
            Task{ @MainActor in
                do{try await run()}catch{fputs("Frame test failed\n",stderr);exit(2)}
                app.terminate(nil)
            }
        }
        app.run()
    }
    @MainActor static func run()async throws{
        let wire=PilotWire()
        let log=FrameCounter()
        wire.receive={packet in log.record(packet)}
        guard wire.connect(),let screen=NSScreen.screens.first,let ink=MetalInk() else{exit(2)}
        let front=NSWorkspace.shared.frontmostApplication?.processIdentifier
        let clip=NSPasteboard.general.changeCount
        let sample=Glass(clickThrough:true)
        let area=screen.visibleFrame
        let anchor=CGPoint(x:NSEvent.mouseLocation.x<area.midX ? area.maxX-90:area.minX+18,y:area.minY+10)
        let box=CGRect(x:9,y:9,width:53,height:28)
        let view=Canvas(ink:ink)
        view.presented={ time in log.frame(time) }
        sample.sharingType = .readOnly
        sample.backgroundColor = .pilotInk
        sample.contentView=view
        view.wantsLayer=true
        view.layer?.isOpaque=false
        sample.setFrame(.init(origin:anchor,size:CGSize(width:72,height:48)),display:false)
        try await Task.sleep(for:.milliseconds(230))
        let start=CACurrentMediaTime()
        var stolen=false
        var cycles=0
        var draws=0
        view.finished={
            draws+=view.frames
            cycles+=1
            if cycles<7 {view.animate(.reading,from:.zero,to:.zero,box:box)}
        }
        sample.orderFrontRegardless()
        view.animate(.reading,from:.zero,to:.zero,box:box)
        let hasWindow=sample.isVisible
        var occluded=0
        for i in 0...19{
            if !sample.occlusionState.contains(.visible) {occluded+=1}
            wire.send(["kind":"stats"])
            try await Task.sleep(for:.milliseconds(202))
            if sample.isKeyWindow || NSApp.isActive {stolen=true;break}
        }
        sample.orderOut(nil)
        try await Task.sleep(for:.milliseconds(350))
        wire.send(["kind":"stats"])
        try await Task.sleep(for:.milliseconds(80))
        wire.close()
        let (points,stats)=log.snapshot()
        guard stats.count>5 else{exit(3)}
        let a=stats[1],b=stats[stats.count-2]
        let d=(b["clock"] as! Double)-(a["clock"] as! Double)
        func rate(_ k:String)->Double{
            let first=a[k] as? Double ?? 0
            let end=b[k] as? Double ?? 0
            return (end-first)/d
        }
        let span=(points.last ?? start)-(points.first ?? start)
        let periods=zip(points,points.dropFirst()).map{1000*($1-$0)}.sorted()
        let details:[String:Any]=["cycles":cycles,"skipped":log.skipped,"occluded":occluded,"visible":hasWindow,"content_captured":false,"width":view.drawableSize.width,"height":view.drawableSize.height,"drawn":draws+(cycles==7 ? 0:view.frames),"screen_hz":screen.maximumFramesPerSecond,"presented":points.count,
           "presented_fps":span>0 ? Double(points.count-1)/span:0,"median_frame_ms":periods.isEmpty ? -1:periods[periods.count/2],
           "p95_frame_ms":periods.isEmpty ? -1:periods[periods.count*95/100],
           "capture_fps":rate("frames"),"ring_fps":rate("sequence"),"measure_seconds":d,
           "foreground_preserved":front==NSWorkspace.shared.frontmostApplication?.processIdentifier,
           "clipboard_preserved":clip==NSPasteboard.general.changeCount,
           "stole_focus":stolen,"clickthrough":sample.ignoresMouseEvents,"observations":stats]
        print(String(decoding:try JSONSerialization.data(withJSONObject:details,options:[.sortedKeys]),as:UTF8.self))
    }
}
