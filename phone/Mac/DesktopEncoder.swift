import VideoToolbox
import CoreMedia
import Foundation

/// Owned by the capture queue. Reserve credit before encoding so a slow client
/// drops stale captures rather than breaking the chain of H.264 references.
final class DesktopEncoder:@unchecked Sendable{
    private var session:VTCompressionSession?
    let width:Int,height:Int,fps:Int
    private var epoch:UInt64=0
    private var frameNo:Int64=0
    private var force=true
    // One unencoded image can be replaced without breaking H.264 references.
    // MacStream.current points to this same buffer while waiting for credit.
    private var pending:CVPixelBuffer?
    private(set) var offered=0,lastEncodedOffer=0
    private(set) var drained=0
    private var queued=[UInt64:Double]()
    private var sequence:UInt64=0
    private let queue:DispatchQueue
    private var delivery:((VideoPacket)->Void)?
    private(set) var sent=0,skipped=0,failed=0
    private var delays=[Double]()
    private var acknowledgementMs:Double?
    private var credit:Int{
        guard let ms=acknowledgementMs else{return 3}
        // Only the most recent unencoded desktop is useful. Grow enough to
        // cover the measured round trip plus one codec slot, capped at ten.
        return min(10,max(3,Int(ceil(min(1000,ms)*Double(fps)/1000))+1))
    }
    private(set) var encoderName="unknown"
    var medianMs:Double?{delays.isEmpty ? nil:delays.sorted()[delays.count/2]}
    private(set) var hardware=false
    init(width:Int,height:Int,fps:Int,queue:DispatchQueue,sequenceBase:UInt64=0,deliver:@escaping(VideoPacket)->Void)throws{
        self.width=width;self.height=height;self.fps=fps;self.queue=queue;self.delivery=deliver
        self.sequence=sequenceBase
        var codec:VTCompressionSession?
        let spec:[CFString:Any]=[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder:true,
                                 kVTVideoEncoderSpecification_EnableLowLatencyRateControl:true]
        let accelerated:[CFString:Any]=[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder:true]
        func make(_ dict:CFDictionary?)->OSStatus{
            VTCompressionSessionCreate(allocator:kCFAllocatorDefault,width:Int32(width),height:Int32(height),codecType:kCMVideoCodecType_H264,
              encoderSpecification:dict,imageBufferAttributes:nil,compressedDataAllocator:nil,outputCallback:nil,refcon:nil,compressionSessionOut:&codec)
        }
        if make(spec as CFDictionary) == noErr || make(accelerated as CFDictionary) == noErr{
            hardware=true
        }else if make(nil) != noErr{throw Error.setup}
        guard let codec else{throw Error.setup}
        session=codec
        let bitrate=max(800_000,min(16_000_000,Int(Double(width*height*fps)*0.10)))
        try set(kVTCompressionPropertyKey_RealTime,true)
        try set(kVTCompressionPropertyKey_AllowFrameReordering,false)
        try set(kVTCompressionPropertyKey_ProfileLevel,kVTProfileLevel_H264_Main_AutoLevel)
        try set(kVTCompressionPropertyKey_AverageBitRate,bitrate)
        try set(kVTCompressionPropertyKey_ExpectedFrameRate,fps)
        try set(kVTCompressionPropertyKey_MaxKeyFrameInterval,fps)
        try set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,1.0)
        _=VTSessionSetProperty(codec,key:kVTCompressionPropertyKey_MaxFrameDelayCount,value:0 as CFNumber)
        guard VTCompressionSessionPrepareToEncodeFrames(codec)==noErr else{throw Error.setup}
        var value:Unmanaged<CFTypeRef>?
        let result=VTSessionCopyProperty(codec,key:kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,allocator:nil,valueOut:&value)
        if result==noErr,let accelerated=value?.takeRetainedValue() as? Bool{hardware=accelerated}
        var name:Unmanaged<CFTypeRef>?
        if VTSessionCopyProperty(codec,key:kVTCompressionPropertyKey_EncoderID,allocator:nil,valueOut:&name)==noErr{
            encoderName=name?.takeRetainedValue() as? String ?? "unknown"
        }
    }
    enum Error:Swift.Error{case setup}
    private func set(_ key:CFString,_ v:Any)throws{
        guard let session,VTSessionSetProperty(session,key:key,value:v as CFTypeRef)==noErr else{throw Error.setup}
    }
    @discardableResult func acknowledge(_ seq:UInt64,submitted:Bool=true)->Bool{
        guard let t=queued.removeValue(forKey:seq) else{return false}
        defer{drain()}
        guard submitted else{keyframe();return false}
        let elapsed=ProcessInfo.processInfo.systemUptime-t
        if elapsed>0{
            let ms=elapsed*1000
            acknowledgementMs=acknowledgementMs.map{0.85*$0+0.15*ms} ?? ms
            delays.append(ms)
            if delays.count>150{delays.removeFirst()}
        }
        return true
    }
    func keyframe(){force=true}
    func encode(_ image:CVPixelBuffer){
        guard session != nil else{return}
        offered+=1
        if pending != nil{skipped+=1}
        pending=image
        let now=ProcessInfo.processInfo.systemUptime
        if let first=queued.values.min(),now-first>1.0{
            epoch &+= 1;queued.removeAll();force=true
        }
        drain(deferred:false)
    }
    private func drain(deferred:Bool=true){
        guard let session,let image=pending,queued.count<credit else{return}
        pending=nil
        lastEncodedOffer=offered
        if deferred{drained+=1}
        let now=ProcessInfo.processInfo.systemUptime
        sequence &+= 1;frameNo+=1
        let seq=sequence,generation=epoch
        queued[seq]=now
        let opts:CFDictionary?=force ? [kVTEncodeFrameOptionKey_ForceKeyFrame:true] as CFDictionary:nil
        force=false
        let status=VTCompressionSessionEncodeFrame(session,imageBuffer:image,presentationTimeStamp:CMTime(value:frameNo,timescale:Int32(fps)),duration:.invalid,frameProperties:opts,infoFlagsOut:nil){[weak self] status,flags,buffer in
            guard let self else{return}
            let sample:VideoPacket?=status==noErr && !flags.contains(.frameDropped) ? buffer.flatMap{self.packet($0,seq)}:nil
            self.queue.async{
                guard self.session != nil,self.epoch==generation else{return}
                guard let sample else{self.drop(seq);return}
                self.sent+=1;self.delivery?(sample)
            }
        }
        if status != noErr{drop(seq)}
    }
    private func drop(_ id:UInt64){
        guard queued.removeValue(forKey:id) != nil else{return}
        failed+=1;force=true;drain()
    }
    private func packet(_ sample:CMSampleBuffer,_ id:UInt64)->VideoPacket?{
        guard CMSampleBufferDataIsReady(sample),let data=sample.dataBuffer,let format=sample.formatDescription else{return nil}
        let attrs=(CMSampleBufferGetSampleAttachmentsArray(sample,createIfNecessary:false) as? [[CFString:Any]])?.first
        let sync=attrs?[kCMSampleAttachmentKey_NotSync] as? Bool != true
        var sets=[Data(),Data()]
        if sync{
            for index in 0...1{
                var ptr:UnsafePointer<UInt8>?,size=0,header:Int32=0
                guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format,parameterSetIndex:index,parameterSetPointerOut:&ptr,parameterSetSizeOut:&size,parameterSetCountOut:nil,nalUnitHeaderLengthOut:&header)==noErr,
                    let ptr,header==4,size>0,size<=4096 else{return nil}
                sets[index]=Data(bytes:ptr,count:size)
            }
        }
        let n=CMBlockBufferGetDataLength(data)
        guard n>4,n+sets[0].count+sets[1].count+16<=LinkPacket.frame.maxLength else{return nil}
        var body=Data(count:n)
        let result=body.withUnsafeMutableBytes{CMBlockBufferCopyDataBytes(data,atOffset:0,dataLength:n,destination:$0.baseAddress!)}
        guard result==noErr else{return nil}
        return .init(sequence:id,width:width,height:height,sps:sets[0],pps:sets[1],body:body)
    }
    func close(){
        epoch &+= 1;delivery=nil
        if let session{VTCompressionSessionInvalidate(session)}
        session=nil;queued.removeAll();pending=nil
    }
    deinit{if let session{VTCompressionSessionInvalidate(session)}}
}
