import AppKit
import ImageIO
@main struct MakeAssets{
    @MainActor static func main()throws{
        let dir=URL(fileURLWithPath:CommandLine.arguments[1])
        for (name,dim,app) in [("AppIcon.appiconset/Icon.png",1024,true),("Pip.imageset/Pip.png",512,false)]{
            let flags:CGImageAlphaInfo=app ? .noneSkipLast:.premultipliedLast
            guard let ctx=CGContext(data:nil,width:dim,height:dim,bitsPerComponent:8,bytesPerRow:4*dim,space:CGColorSpaceCreateDeviceRGB(),bitmapInfo:flags.rawValue) else{throw CocoaError(.fileWriteUnknown)}
            let graphics=NSGraphicsContext(cgContext:ctx,flipped:false)
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current=graphics
            ctx.scaleBy(x:CGFloat(dim)/1024,y:CGFloat(dim)/1024)
            if app{
                NSColor.pilotInk.withAlphaComponent(1).setFill()
                NSRect(x:0,y:0,width:1024,height:1024).fill()
            }
            ctx.translateBy(x:0,y:1024);ctx.scaleBy(x:1,y:-1)
            let pad:CGFloat=app ? 116:12
            Pip().draw(in:CGRect(x:pad,y:pad,width:1024-pad*2,height:1024-pad*2),time:0)
            NSGraphicsContext.restoreGraphicsState()
            guard let image=ctx.makeImage(),let target=CGImageDestinationCreateWithURL(dir.appendingPathComponent(name) as CFURL,"public.png" as CFString,1,nil) else{throw CocoaError(.fileWriteUnknown)}
            CGImageDestinationAddImage(target,image,nil)
            guard CGImageDestinationFinalize(target) else{throw CocoaError(.fileWriteUnknown)}
        }
    }
}
