import AppKit
import CoreVideo

/// A made-up desktop and a test tone, so the live view and its sound can be seen
/// without Screen Recording. Nothing of the real screen is read.
@MainActor final class DrawnDesktop{
    static let width=1600,height=1000
    private let queue=DispatchQueue(label:"drawn.desktop")
    private var encoder:DesktopEncoder?
    private var clock:Task<Void,Never>?
    var sounding=false
    func start(frames:@escaping(VideoPacket)->Void,sound:((Data)->Void)?){
        guard encoder==nil else{return}
        encoder=try? DesktopEncoder(width:Self.width,height:Self.height,fps:10,queue:queue,sequenceBase:1<<32,deliver:frames)
        clock=Task{[weak self] in
            var beat=0
            while !Task.isCancelled{
                guard let self,let encoder=self.encoder else{return}
                if let image=Self.draw(beat){let held=Unsafe(image);self.queue.async{encoder.encode(held.image)}}
                if self.sounding,let sound{
                    // Half a second of a quiet 440 Hz tone.
                    let tone=(0..<ViewSound.rate/2).map{Float32(sin(Double($0)*2 * .pi*440/Double(ViewSound.rate))*0.1)}
                    tone.withUnsafeBufferPointer{for piece in ViewSound.pack($0){sound(piece)}}
                }
                beat+=1
                try? await Task.sleep(for:.milliseconds(500))
            }
        }
    }
    func refresh(){let encoder=encoder;queue.async{encoder?.keyframe()}}
    func confirm(_ id:UInt64,submitted:Bool){let encoder=encoder;queue.async{_ = encoder?.acknowledge(id,submitted:submitted)}}
    private struct Unsafe:@unchecked Sendable{let image:CVPixelBuffer;init(_ image:CVPixelBuffer){self.image=image}}
    private static func draw(_ beat:Int)->CVPixelBuffer?{
        var made:CVPixelBuffer?
        CVPixelBufferCreate(nil,width,height,kCVPixelFormatType_32BGRA,[kCVPixelBufferCGImageCompatibilityKey:true] as CFDictionary,&made)
        guard let image=made else{return nil}
        CVPixelBufferLockBaseAddress(image,[]);defer{CVPixelBufferUnlockBaseAddress(image,[])}
        guard let page=CGContext(data:CVPixelBufferGetBaseAddress(image),width:width,height:height,bitsPerComponent:8,
            bytesPerRow:CVPixelBufferGetBytesPerRow(image),space:CGColorSpaceCreateDeviceRGB(),
            bitmapInfo:CGImageAlphaInfo.premultipliedFirst.rawValue|CGBitmapInfo.byteOrder32Little.rawValue) else{return nil}
        NSGraphicsContext.saveGraphicsState();defer{NSGraphicsContext.restoreGraphicsState()}
        NSGraphicsContext.current=NSGraphicsContext(cgContext:page,flipped:false)
        NSColor(white:0.82,alpha:1).setFill();NSRect(x:0,y:0,width:width,height:height).fill()
        NSColor.white.setFill();NSRect(x:220,y:180,width:1000,height:640).fill()
        let big:[NSAttributedString.Key:Any]=[.font:NSFont.boldSystemFont(ofSize:54),.foregroundColor:NSColor.black]
        ("Drawn desktop \(beat/2)" as NSString).draw(at:NSPoint(x:270,y:720),withAttributes:big)
        ("BOTTOM LEFT" as NSString).draw(at:NSPoint(x:30,y:30),withAttributes:big)
        ("TOP RIGHT" as NSString).draw(at:NSPoint(x:1250,y:920),withAttributes:big)
        return image
    }
}
