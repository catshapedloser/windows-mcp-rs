import AppKit
import MetalKit
import QuartzCore

enum Gesture:Int {
    case navigating, thinking, click, drag, reading, interrupted, complete, typing, trace, resting
}

struct PilotFrame {
    var extent, pointer, target, action, source, tail: SIMD4<Float>
}
struct Motion {
    var start=CGPoint.zero
    var end=CGPoint.zero
    var box=CGRect.zero
    var gesture=Gesture.navigating
    var began=0.0
    var reduce=false
    var duration:Double {
        switch gesture {
        case .complete:return 0.34
        case .typing:return 0.92
        case .click:return 0.79
        case .trace:return 1.12
        case .reading:return 0.59
        case .drag,.interrupted:return 0.56
        case .resting:return .greatestFiniteMagnitude
        default:return 0.51
        }
    }
    func point(_ age:Double)->CGPoint {
        if reduce || gesture == .interrupted {return end}
        let t=min(max(age,0)/(gesture == .complete ? 0.32:gesture == .drag ? 0.49:0.23),1)
        let k:Double
        if gesture == .complete || gesture == .drag {k=t*t*t*(10+t*(-15+6*t))}
        else {k=t==1 ? 1 : 1-exp(-7.8*t)*(cos(4.1*t)+1.9*sin(4.1*t))}
        let dx=end.x-start.x,dy=end.y-start.y
        let bend=(gesture == .drag || gesture == .reading) ? 0 : min(38,hypot(dx,dy)*0.065)*sin(k*Double.pi)
        return CGPoint(x:start.x+dx*k,y:start.y+dy*k-bend)
    }
    func frame(_ age:Double,size:CGSize,density:CGFloat)->PilotFrame{
        let pos=point(age)
        let tail=point(max(0,age-0.045))
        let settle=Float(min(1,max(0,age/0.125)))
        let ripple=min(1,max(0,(age-0.16)/0.31))
        let squeeze=gesture == .click ? 1.0-0.24*exp(-pow((age-0.19)/0.046,2)) :
            gesture == .resting ? 1+0.06*sin(age*2.6) :
            gesture == .thinking ? 0.94+0.06*cos(age*13) : gesture == .complete ? max(0.1,1-age*2.55) : 1
        let angle=gesture == .thinking ? sin(age*13)*0.16:0
        let alpha=min(1,max(0,(duration-age)*(gesture == .trace ? 3.5:9)))
        return PilotFrame(extent:.init(Float(size.width),Float(size.height),Float(density),Float(alpha)),
            pointer:.init(Float(pos.x),Float(pos.y),reduce ? 1:Float(squeeze),reduce ? 0:Float(angle)),
            target:.init(Float(box.minX),Float(box.minY),Float(box.width),Float(box.height)),
            action:.init(Float(gesture.rawValue),Float(age),reduce ? 1:settle,reduce ? 0:Float(ripple)),
            source:.init(Float(start.x),Float(start.y),Float(sin(age*6)*9),reduce ? 0:1),
            tail:.init(Float(tail.x),Float(tail.y),0,0))
    }
}

final class MetalInk {
    let device: MTLDevice
    let queue: MTLCommandQueue
    let pipeline: MTLRenderPipelineState
    init?() {
        guard let gpu=MTLCreateSystemDefaultDevice(),let queue=gpu.makeCommandQueue(),
          let source=Bundle.main.url(forResource:"Pilot",withExtension:"metal") ??
            ProcessInfo.processInfo.environment["PILOT_METAL"].map({URL(fileURLWithPath:$0)}),
          let code=try? String(contentsOf:source,encoding:.utf8) else{return nil}
        device=gpu
        self.queue=queue
        do{
            let lib=try gpu.makeLibrary(source:code,options:nil)
            let desc=MTLRenderPipelineDescriptor()
            desc.vertexFunction=lib.makeFunction(name:"pilotVertex")
            desc.fragmentFunction=lib.makeFunction(name:"pilotFragment")
            let paint=desc.colorAttachments[0]!
            paint.pixelFormat = .bgra8Unorm
            paint.isBlendingEnabled=true
            paint.sourceRGBBlendFactor = .one
            paint.sourceAlphaBlendFactor = .one
            paint.destinationRGBBlendFactor = .oneMinusSourceAlpha
            paint.destinationAlphaBlendFactor = .oneMinusSourceAlpha
            pipeline=try gpu.makeRenderPipelineState(descriptor:desc)
        }catch{fputs("Pilot Metal: \(error)\n",stderr);return nil}
    }
    func encode(_ f:PilotFrame, texture:MTLTexture, traces:[PilotFrame]=[])->MTLCommandBuffer?{
        guard let cb=queue.makeCommandBuffer() else{return nil}
        let pass=MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture=texture
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor=MTLClearColorMake(0,0,0,0)
        pass.colorAttachments[0].storeAction = .store
        guard let enc=cb.makeRenderCommandEncoder(descriptor:pass) else{return nil}
        enc.setRenderPipelineState(pipeline)
        func draw(_ f:PilotFrame){
        var params=f
        enc.setFragmentBytes(&params,length:MemoryLayout<PilotFrame>.stride,index:0)
        let density=CGFloat(f.extent.z)
        let pointer=CGPoint(x:CGFloat(f.pointer.x),y:CGFloat(f.pointer.y))
        var r=CGRect(x:pointer.x-40,y:pointer.y-40,width:80,height:80)
        r=r.union(CGRect(x:CGFloat(f.tail.x)-8,y:CGFloat(f.tail.y)-8,width:16,height:16))
        if f.target.z>0 {r=r.union(CGRect(x:CGFloat(f.target.x),y:CGFloat(f.target.y),width:CGFloat(f.target.z),height:CGFloat(f.target.w)).insetBy(dx:-18,dy:-18))}
        if f.action.x==3 {r=r.union(CGRect(x:CGFloat(f.source.x)-13,y:CGFloat(f.source.y)-13,width:26,height:26))}
        r=r.applying(.init(scaleX:density,y:density)).integral.intersection(CGRect(x:0,y:0,width:texture.width,height:texture.height))
        if !r.isEmpty {
            enc.setScissorRect(.init(x:Int(r.minX),y:Int(r.minY),width:Int(r.width),height:Int(r.height)))
            enc.drawPrimitives(type:.triangle,vertexStart:0,vertexCount:3)
        }
        }
        for old in traces {draw(old)}
        draw(f)
        enc.endEncoding()
        return cb
    }
}

/// Tie presentation to the window's display, including after a screen move.
/// A display tick is a rendering opportunity, never an action deadline.
final class Canvas:NSView {
    let ink:MetalInk
    var motion=Motion()
    var sharedCorners:((CGRect)->Bool)?
    // A fast batch may finish before the first screen refresh. Keep the
    // resolved fields visible briefly, without queuing or delaying input.
    private var traces=[Motion]()
    var hasActiveTarget:Bool{
        switch motion.gesture{
        case .typing,.click,.drag,.navigating:
            return link != nil && CACurrentMediaTime()-motion.began < 0.65
        default:return false
        }
    }
    func resetTrail(){traces.removeAll()}
    var finished:(()->Void)?
    /// True while a request is being worked: the pointer rests in view instead of vanishing.
    var holding=false
    var frames=0
    var presented:(@Sendable (Double)->Void)?
    private var link:CADisplayLink?
    private var metal:CAMetalLayer{layer as! CAMetalLayer}
    var drawableSize:CGSize{metal.drawableSize}
    private let slots=DispatchSemaphore(value:2)
    init(ink:MetalInk){
        self.ink=ink
        super.init(frame:.init(x:0,y:0,width:1,height:1))
        wantsLayer=true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
    }
    required init(coder:NSCoder){fatalError()}
    override var isOpaque:Bool{false}
    override func makeBackingLayer()->CALayer {
        let target=CAMetalLayer()
        target.device=ink.device
        target.pixelFormat = .bgra8Unorm
        target.framebufferOnly=true
        target.maximumDrawableCount=3
        target.isOpaque=false
        target.displaySyncEnabled=true
        target.presentsWithTransaction=false
        return target
    }
    private func resize(){
        guard bounds.width>0,bounds.height>0,layer is CAMetalLayer else{return}
        let scale=window?.backingScaleFactor ?? 2
        let size=CGSize(width:(bounds.width*scale).rounded(),height:(bounds.height*scale).rounded())
        if metal.drawableSize != size || metal.contentsScale != scale{
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            metal.contentsScale=scale
            metal.drawableSize=size
            CATransaction.commit()
        }
    }
    override func layout(){super.layout();resize()}
    override func viewDidChangeBackingProperties(){super.viewDidChangeBackingProperties();resize()}
    override func viewDidMoveToWindow(){
        super.viewDidMoveToWindow()
        if window==nil {link?.invalidate();link=nil}
        resize()
    }
    func animate(_ g:Gesture,from:CGPoint,to:CGPoint,box:CGRect){
        resize()
        let now=CACurrentMediaTime()
        let reduce=NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        var origin=from
        if reduce || g == .interrupted {traces.removeAll()}
        else if link != nil && now-motion.began<motion.duration {
            origin=motion.point(now-motion.began)
            if motion.gesture == .typing && !motion.box.isEmpty && motion.box != box{
                var trace=motion
                trace.gesture = .trace
                trace.start=trace.end
                traces.removeAll{$0.box==trace.box}
                traces.append(trace)
                if traces.count>5{traces.removeFirst()}
            }
        }
        if g == .drag{origin=from}
        motion=Motion(start:origin,end:to,box:box,gesture:g,began:now,reduce:reduce)
        frames=0
        if link==nil{
            let next=displayLink(target:self,selector:#selector(tick))
            let hz=Float(window?.screen?.maximumFramesPerSecond ?? 60)
            next.preferredFrameRateRange=CAFrameRateRange(minimum:min(60,hz),maximum:hz,preferred:hz)
            next.add(to:.main,forMode:.common)
            link=next
        }
        frameRate(resting:false)
        tick()
    }
    private func frameRate(resting:Bool){
        let screen=Float(window?.screen?.maximumFramesPerSecond ?? 60)
        let hz:Float=resting ? 30:screen
        link?.preferredFrameRateRange=CAFrameRateRange(minimum:min(resting ? 20:60,hz),maximum:hz,preferred:hz)
    }
    @objc private func tick(){
        let now=CACurrentMediaTime()
        var age=now-motion.began
        traces.removeAll{now-$0.began>$0.duration}
        let done=age>motion.duration && traces.isEmpty
        if window?.isVisible != true || (!holding && (done || motion.gesture == .resting)) {
            link?.invalidate();link=nil;finished?();return
        }
        if done {
            motion=Motion(start:motion.end,end:motion.end,box:.zero,gesture:.resting,began:now,reduce:motion.reduce)
            age=0;frameRate(resting:true)
        }
        guard bounds.width>0,slots.wait(timeout:.now()) == .success else{return}
        guard let drawable=metal.nextDrawable() else{slots.signal();return}
        let density=CGFloat(drawable.texture.width)/bounds.width
        func paint(_ m:Motion)->PilotFrame{
            var f=m.frame(now-m.began,size:bounds.size,density:density)
            f.tail.z = !m.box.isEmpty && sharedCorners?(m.box)==true ? 1:0
            return f
        }
        let f=paint(motion)
        let echoes=traces.map(paint)
        guard let cb=ink.encode(f,texture:drawable.texture,traces:echoes)else{slots.signal();return}
        if let presented { drawable.addPresentedHandler { d in presented(d.presentedTime) } }
        let gate=slots
        cb.addCompletedHandler{_ in gate.signal()}
        cb.present(drawable)
        cb.commit()
        frames+=1
    }
}
