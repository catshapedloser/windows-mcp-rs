import Foundation
import CoreVideo
import CoreMedia
import VideoToolbox

/// A timed NV12 load for the production encoder. These results never
/// stand in for ScreenCaptureKit, network, presentation or input latency.
@main struct EncoderBench{
    final class Runner:@unchecked Sendable{
        let q=DispatchQueue(label:"test.encoder",qos:.userInteractive)
        let w:Int,h:Int,rtt:Int
        var timer:DispatchSourceTimer?
        var pixel:CVPixelBuffer
        var encoder:DesktopEncoder?
        var total=0,bytes=0,sync=0,reserved=0
        var bad=false
        var times=[UInt64:Double]()
        var encoded=[Double]()
        init(_ w:Int,_ h:Int,_ rtt:Int){
            self.w=w;self.h=h;self.rtt=rtt
            var b:CVPixelBuffer?
            let attrs=[kCVPixelBufferIOSurfacePropertiesKey:[:] as CFDictionary] as CFDictionary
            precondition(CVPixelBufferCreate(kCFAllocatorDefault,w,h,kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,attrs,&b)==0)
            pixel=b!
            CVPixelBufferLockBaseAddress(pixel,[])
            for i in 0..<CVPixelBufferGetPlaneCount(pixel){
                memset(CVPixelBufferGetBaseAddressOfPlane(pixel,i),i==0 ? 120:128,CVPixelBufferGetBytesPerRowOfPlane(pixel,i)*CVPixelBufferGetHeightOfPlane(pixel,i))
            }
            CVPixelBufferUnlockBaseAddress(pixel,[])
        }
        func run(_ n:Int)async throws{
            encoder=try DesktopEncoder(width:w,height:h,fps:60,queue:q){[weak self] frame in self?.arrived(frame)}
            let begin=ProcessInfo.processInfo.systemUptime
            await withCheckedContinuation{(finish:CheckedContinuation<Void,Never>) in
                let timer=DispatchSource.makeTimerSource(queue:q)
                self.timer=timer
                timer.schedule(deadline:.now(),repeating:.nanoseconds(16_666_667),leeway:.microseconds(100))
                timer.setEventHandler{[self] in
                    total+=1
                    let seq=UInt64(total-(encoder?.skipped ?? 0)-(encoder?.lastEncodedOffer != (total-1) ? 1:0))
                    times[seq]=ProcessInfo.processInfo.systemUptime
                    encoder?.encode(pixel)
                    if total>=n{
                        self.timer?.cancel();self.timer=nil
                        self.q.asyncAfter(deadline:.now()+0.35){finish.resume()}
                    }
                }
                timer.resume()
            }
            let elapsed=ProcessInfo.processInfo.systemUptime-begin
            let pipe=encoder!
            let sorted=encoded.sorted()
            let report:[String:Any]=["width":w,"height":h,"offered":total,"secondsIncludingDrain":elapsed,
                "h264":pipe.sent,"skipped":pipe.skipped,"failed":pipe.failed,
                "latest":pipe.lastEncodedOffer==n,"drained":pipe.drained,"bytes":bytes,
                "keyframes":sync,"invalid":bad,"syntheticDelayMs":rtt,"hardware":pipe.hardware,"encoder":pipe.encoderName,
                "encodeP50ms":sorted.isEmpty ? -1:sorted[sorted.count/2],
                "encodeP95ms":sorted.isEmpty ? -1:sorted[(sorted.count-1)*95/100]]
            let data=try JSONSerialization.data(withJSONObject:report,options:.sortedKeys)
            print(String(decoding:data,as:UTF8.self))
            guard !bad,pipe.failed==0,pipe.sent+pipe.skipped==n,pipe.sent>0,pipe.lastEncodedOffer==n else{exit(3)}
            pipe.close();encoder=nil
        }
        func arrived(_ packet:VideoPacket){
            if let t=times.removeValue(forKey:packet.sequence){encoded.append((ProcessInfo.processInfo.systemUptime-t)*1000)}
            let data=packet.bytes
            if VideoPacket.read(data)?.body != packet.body{bad=true}
            bytes+=data.count;if packet.keyframe{sync+=1}
            q.asyncAfter(deadline:.now() + .milliseconds(rtt)){[weak self] in self?.encoder?.acknowledge(packet.sequence)}
        }
    }
    static func main()async throws{
        let n=Int(CommandLine.arguments.dropFirst().first ?? "") ?? 120
        for (w,h,r) in [(598,506,0),(608,512,0),(1600,900,0),(1600,900,35),(1600,900,68),(1600,900,150)]{
            try await Runner(w,h,r).run(n)
        }
    }
}
