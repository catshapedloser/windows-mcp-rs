import AppKit
import MetalKit
import Foundation

@MainActor
private func icon(_ dim:Int, _ output:URL) throws {
    guard let rep=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:dim,pixelsHigh:dim,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0),
          let graphics=NSGraphicsContext(bitmapImageRep:rep) else{throw CocoaError(.fileWriteUnknown)}
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current=graphics
    let ctx=graphics.cgContext
    ctx.scaleBy(x:CGFloat(dim)/1024,y:CGFloat(dim)/1024)
    let plate=NSBezierPath(roundedRect:.init(x:82,y:82,width:860,height:860),xRadius:199,yRadius:199)
    NSColor.pilotInk.setFill();plate.fill()
    NSColor(white:0.26,alpha:1).setStroke();plate.lineWidth=7;plate.stroke()
    ctx.translateBy(x:0,y:1024);ctx.scaleBy(x:1,y:-1)
    Pip().draw(in:CGRect(x:167,y:157,width:690,height:690),time:0)
    NSGraphicsContext.restoreGraphicsState()
    try rep.representation(using:.png,properties:[:])!.write(to:output)
}

@main struct Render {
    @MainActor static func main()throws{
        let app=NSApplication.shared;app.setActivationPolicy(.accessory)
        let dir=URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true)
        let canvas=dir.appendingPathComponent("Pilot.iconset",isDirectory:true)
        try FileManager.default.createDirectory(at:canvas,withIntermediateDirectories:true)
        for n in [16,32,128,256,512]{
            try icon(n,canvas.appendingPathComponent("icon_\(n)x\(n).png"))
            try icon(n*2,canvas.appendingPathComponent("icon_\(n)x\(n)@2x.png"))
        }
        let hud=PilotHUD()
        let panel=Glass(clickThrough:false)
        panel.contentView=hud
        panel.setFrame(.init(origin:.zero,size:PilotHUD.size),display:false)
        let fx=Glass(clickThrough:true)
        precondition(fx.ignoresMouseEvents && !fx.canBecomeKey && !panel.canBecomeKey)
        let area=CGRect(x:-1920,y:0,width:1920,height:1080)
        let home=CGRect(x:-1550,y:900,width:336,height:58)
        let dodge=Placement.dodge(home:home,visible:area,avoid:home,dragging:false)
        precondition(!CGRect(origin:dodge,size:home.size).intersects(home))
        precondition(Placement.dodge(home:home,visible:area,avoid:home,dragging:true)==home.origin)
        guard let gpu=MetalInk() else{fputs("Metal unavailable\n",stderr);exit(2)}
        let w=960,h=540
        let desc=MTLTextureDescriptor.texture2DDescriptor(pixelFormat:.bgra8Unorm,width:w,height:h,mipmapped:false)
        desc.usage=[.renderTarget,.shaderRead];desc.storageMode = .shared
        let tex=gpu.device.makeTexture(descriptor:desc)!
        var pixels=[UInt8](repeating:0,count:w*h*4)
        let url=dir.appendingPathComponent("frames.bgra")
        FileManager.default.createFile(atPath:url.path,contents:nil)
        let stream=try FileHandle(forWritingTo:url)
        let begin=CACurrentMediaTime()
        var draws=0
        let states:[(Presence,Presence.Mic)]=[
            (.idle,.listening),(.working("Open calculator"),.off),(.working("Microsoft Excel"),.off),
            (.hearing("make the second column a bit wider please"),.listening),(.working("Reposition"),.off),
            (.idle,.off),(.paused,.off),(.said("Workbook verified"),.off)]
        let moods:[Expression]=[.listening,.thinking,.following,.pouncing,.carrying,.reading,.paused,.done]
        let stages:[Gesture]=[.thinking,.thinking,.navigating,.click,.drag,.reading,.interrupted,.complete]
        var prior=CGPoint(x:240,y:90)
        let ends=[prior,prior,CGPoint(x:385,y:169),CGPoint(x:400,y:167),CGPoint(x:102,y:215),CGPoint(x:102,y:215),CGPoint(x:102,y:215),CGPoint(x:238,y:35)]
        for k in stages.indices{
            let end=ends[k]
            hud.show(states[k].0,mic:states[k].1,slow:false)
            hud.react(moods[k],toward:CGPoint(x:(end.x-240)/170,y:(end.y-158)/120),force:true)
            let motion=Motion(start:prior,end:end,box:k==3 ? .init(x:358,y:153,width:80,height:28):k==5 ? .init(x:56,y:105,width:368,height:139):.zero,gesture:stages[k])
            for frame in 0..<48{
                try autoreleasepool {
                    let pct=Double(frame)/47
                    hud.orb.previewTime=CACurrentMediaTime()+pct*0.78
                    let age=motion.duration*0.93*pct
                    let f=motion.frame(age,size:.init(width:w/2,height:h/2),density:2)
                    guard let cb=gpu.encode(f,texture:tex) else{exit(3)}
                    cb.commit();cb.waitUntilCompleted()
                    guard cb.status == .completed else{exit(4)}
                    tex.getBytes(&pixels,bytesPerRow:w*4,from:MTLRegionMake2D(0,0,w,h),mipmapLevel:0)
                    if k==0 {hud.meter(Float(abs(sin(pct*19.4)*cos(pct*7.3))))}
                    let color=CGColorSpaceCreateDeviceRGB()
                    let info=CGBitmapInfo.byteOrder32Little.rawValue|CGImageAlphaInfo.premultipliedFirst.rawValue
                    try pixels.withUnsafeMutableBytes{raw in
                        let bitmap=CGContext(data:raw.baseAddress,width:w,height:h,bitsPerComponent:8,bytesPerRow:w*4,space:color,bitmapInfo:info)!
                        bitmap.setBlendMode(.destinationOver)
                        bitmap.setFillColor(CGColor(gray:0.185,alpha:1));bitmap.fill(.init(x:0,y:0,width:w,height:h))
                        bitmap.setBlendMode(.normal)
                        let graphics=NSGraphicsContext(cgContext:bitmap,flipped:false)
                        NSGraphicsContext.saveGraphicsState();NSGraphicsContext.current=graphics
                        bitmap.scaleBy(x:2,y:2)
                        let rep=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:528,pixelsHigh:152,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0)!
                        rep.size=hud.bounds.size
                        rep.bitmapData?.initialize(repeating:0,count:rep.bytesPerRow*rep.pixelsHigh)
                        hud.cacheDisplay(in:hud.bounds,to:rep)
                        rep.draw(in:CGRect(x:108,y:185,width:264,height:76))
                        NSGraphicsContext.restoreGraphicsState()
                        if frame==20 {try rep.representation(using:.png,properties:[:])!.write(to:dir.appendingPathComponent("hud-\(k).png"))}
                    }
                    stream.write(Data(pixels));draws+=1
                }
            }
            prior=end
        }
        try stream.close()
        print("GPU=\(gpu.device.name) frames=\(draws) seconds=\(CACurrentMediaTime()-begin) nonkey=true clickthrough=true placement=true")
    }
}
