import Foundation
import AppKit
import AVFoundation

/// A test-only film gate. Capture Pilot's own views directly, never the desktop.
/// Presentation timestamps use the host clock, including any missed draws.
@MainActor final class Clip {
    let writer:AVAssetWriter
    let input:AVAssetWriterInput
    let adaptor:AVAssetWriterInputPixelBufferAdaptor
    var count=0
    var dropped=0
    var last=0.0
    let width:Int,height:Int
    init(output:URL,width:Int=1600,height:Int=900)throws{
        self.width=width;self.height=height
        writer=try AVAssetWriter(outputURL:output,fileType:.mp4)
        let settings:[String:Any]=[AVVideoCodecKey:AVVideoCodecType.h264,
            AVVideoWidthKey:width,AVVideoHeightKey:height,
            AVVideoCompressionPropertiesKey:[AVVideoAverageBitRateKey:5_600_000,
                AVVideoMaxKeyFrameIntervalKey:60,AVVideoAllowFrameReorderingKey:false]]
        input=AVAssetWriterInput(mediaType:.video,outputSettings:settings)
        input.expectsMediaDataInRealTime=true
        let attrs:[String:Any]=[kCVPixelBufferPixelFormatTypeKey as String:kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey as String:width,kCVPixelBufferHeightKey as String:height,
            kCVPixelBufferCGImageCompatibilityKey as String:true,kCVPixelBufferCGBitmapContextCompatibilityKey as String:true]
        adaptor=AVAssetWriterInputPixelBufferAdaptor(assetWriterInput:input,sourcePixelBufferAttributes:attrs)
        guard writer.canAdd(input) else{throw CocoaError(.fileWriteUnknown)}
        writer.add(input)
        guard writer.startWriting() else{throw writer.error ?? CocoaError(.fileWriteUnknown)}
        writer.startSession(atSourceTime:.zero)
    }
    func push(_ t:Double,paint:(CGContext)->Void){
        guard t>=0,input.isReadyForMoreMediaData,let pool=adaptor.pixelBufferPool else{dropped+=1;return}
        var buffer:CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil,pool,&buffer)==kCVReturnSuccess,let buffer else{dropped+=1;return}
        CVPixelBufferLockBaseAddress(buffer,[])
        let flags=CGBitmapInfo.byteOrder32Little.rawValue|CGImageAlphaInfo.premultipliedFirst.rawValue
        guard let ctx=CGContext(data:CVPixelBufferGetBaseAddress(buffer),width:width,height:height,bitsPerComponent:8,bytesPerRow:CVPixelBufferGetBytesPerRow(buffer),space:CGColorSpace(name:CGColorSpace.sRGB)!,bitmapInfo:flags)else{
            CVPixelBufferUnlockBaseAddress(buffer,[]);dropped+=1;return
        }
        ctx.translateBy(x:0,y:CGFloat(height));ctx.scaleBy(x:2,y:-2)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current=NSGraphicsContext(cgContext:ctx,flipped:true)
        paint(ctx)
        NSGraphicsContext.restoreGraphicsState()
        CVPixelBufferUnlockBaseAddress(buffer,[])
        if adaptor.append(buffer,withPresentationTime:CMTime(seconds:t,preferredTimescale:60000)){count+=1;last=t}
        else{dropped+=1}
    }
    func end()async throws{
        input.markAsFinished()
        await writer.finishWriting()
        guard writer.status == .completed else{throw writer.error ?? CocoaError(.fileWriteUnknown)}
    }
}
