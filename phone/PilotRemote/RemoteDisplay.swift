import SwiftUI
import AVFoundation
import CoreMedia
import UIKit

/// An AVSampleBufferDisplayLayer consumes AVCC directly. Retain no screenshots.
/// Backpressure acknowledges a submitted frame, not a claim about screen refresh.
final class RemoteDisplay:@unchecked Sendable{
    let output=AVSampleBufferDisplayLayer()
    private var format:CMVideoFormatDescription?
    private var expected:UInt64=0
    private let lock=NSLock()
    private var accepting=false
    private var needsSync=true
    init(){output.videoGravity = .resizeAspect}
    func setActive(_ live:Bool){
        lock.lock();defer{lock.unlock()}
        accepting=live;expected=0;format=nil;needsSync=true
        output.sampleBufferRenderer.flush(removingDisplayedImage:true,completionHandler:nil)
    }
    enum Outcome{case submitted,missing,ignored}
    func accept(_ frame:VideoPacket)->Outcome{
        lock.lock();defer{lock.unlock()}
        guard accepting else{return .ignored}
        let renderer=output.sampleBufferRenderer
        if renderer.status == .failed || renderer.requiresFlushToResumeDecoding{
            renderer.flush()
            needsSync=true
        }
        if expected != 0 && frame.sequence != expected{needsSync=true}
        expected=frame.sequence &+ 1
        if frame.keyframe{
            var next:CMVideoFormatDescription?
            let ok=frame.sps.withUnsafeBytes{one in
                frame.pps.withUnsafeBytes{two in
                    let a=one.bindMemory(to:UInt8.self).baseAddress!,b=two.bindMemory(to:UInt8.self).baseAddress!
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator:kCFAllocatorDefault,parameterSetCount:2,parameterSetPointers:[a,b],parameterSetSizes:[one.count,two.count],nalUnitHeaderLength:4,formatDescriptionOut:&next)
                }
            }
            guard ok==noErr,let next else{return .missing}
            let size=CMVideoFormatDescriptionGetDimensions(next)
            guard size.width==frame.width,size.height==frame.height else{return .missing}
            format=next;needsSync=false
        }
        guard !needsSync,let format else{return .missing}
        let n=frame.body.count
        var memory:CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(allocator:nil,memoryBlock:nil,blockLength:n,blockAllocator:nil,customBlockSource:nil,offsetToData:0,dataLength:n,flags:0,blockBufferOut:&memory)==noErr,let memory else{return .missing}
        let rc=frame.body.withUnsafeBytes{CMBlockBufferReplaceDataBytes(with:$0.baseAddress!,blockBuffer:memory,offsetIntoDestination:0,dataLength:n)}
        guard rc==noErr else{return .missing}
        var sample:CMSampleBuffer?
        var timing=CMSampleTimingInfo(duration:.invalid,presentationTimeStamp:CMClockGetTime(CMClockGetHostTimeClock()),decodeTimeStamp:.invalid)
        var size=n
        guard CMSampleBufferCreateReady(allocator:nil,dataBuffer:memory,formatDescription:format,sampleCount:1,sampleTimingEntryCount:1,sampleTimingArray:&timing,sampleSizeEntryCount:1,sampleSizeArray:&size,sampleBufferOut:&sample)==noErr,let sample,
              let array=CMSampleBufferGetSampleAttachmentsArray(sample,createIfNecessary:true) else{return .missing}
        let properties=unsafeBitCast(CFArrayGetValueAtIndex(array,0),to:CFMutableDictionary.self)
        CFDictionarySetValue(properties,Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
        if !renderer.isReadyForMoreMediaData{needsSync=true;return .missing}
        renderer.enqueue(sample)
        return .submitted
    }
}
