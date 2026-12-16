import UIKit
import QuartzCore

/// Follow is local to this phone and never moves the Mac's cursor.
enum LensMode {case follow,fit,manual}

@MainActor final class ActionLens:NSObject {
    typealias Receipt=ActionSequence
    private enum Step {
        case still
        case moving(ActionPose,ActionPose,TimeInterval,TimeInterval)
        case holding(TimeInterval)
        case returning(ActionPose,TimeInterval)
    }
    private weak var scroll:UIScrollView?
    private weak var surface:UIView?
    private var motion=Step.still
    private var mode=LensMode.follow
    private var last:Receipt?
    private var tick:CADisplayLink?
    private var afterHold:DispatchWorkItem?
    private var changing=false
    private var marks:CALayer?
    // Drawing lives in fitted content coordinates, so the scroll view applies
    // the same pinch, pan and Follow transforms as it does to the video.
    private var guides=[RemoteMark]()
    private var ink=[UUID:CALayer]()
    func updateGuides(_ latest:[RemoteMark],resized:Bool=false){
        let next=Array(latest.prefix(8).filter(\.valid))
        guard resized || next != guides else{return}
        CATransaction.begin();CATransaction.setDisableActions(true)
        defer{CATransaction.commit()}
        let unchanged=resized ? []:guides.filter{next.contains($0)}
        let keep=Set(unchanged.map(\.id))
        for id in Array(ink.keys) where !keep.contains(id) {
            ink.removeValue(forKey:id)?.removeFromSuperlayer()
        }
        guides=next
        guard let surface else{return}
        for mark in next where ink[mark.id]==nil{
            guard let frame=mark.frame(in:surface.bounds.size) else{continue}
            let box=frame.insetBy(dx:-2,dy:-2).intersection(surface.bounds.insetBy(dx:1.5,dy:1.5))
            guard !box.isNull,box.width>2,box.height>2 else{continue}
            let sheet=CALayer();sheet.frame=surface.bounds
            sheet.zPosition=1
            draw(box,on:sheet,ring:mark.shape == .ring,unit:1,begins:CACurrentMediaTime(),animate:!resized)
            surface.layer.addSublayer(sheet);ink[mark.id]=sheet
        }
    }
    private var viewport=ActionViewport.unit
    func resize(to viewport:ActionViewport){
        self.viewport=viewport
        resetMotion()
        updateGuides(guides,resized:true)
    }
    private var handingOff=false
    var onManual:(()->Void)?
    #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
    var observe:((String)->Void)?
    #endif
    func attach(_ scroll:UIScrollView,to surface:UIView){
        self.scroll=scroll;self.surface=surface
    }
    func release(){
        resetMotion()
        updateGuides([])
    }
    private func resetMotion(){
        pause();last=nil
        marks?.removeFromSuperlayer();marks=nil
    }
    private func pause(){
        tick?.invalidate();tick=nil
        afterHold?.cancel();afterHold=nil;motion = .still
    }
    func manual(){
        guard !changing,!handingOff else{return}
        pause()
        marks?.removeFromSuperlayer();marks=nil
        mode = .manual
        handingOff=true
        onManual?()
        handingOff=false
    }
    private var pose:ActionPose{
        guard let scroll,scroll.bounds.width>1,scroll.bounds.height>1 else{return .fit}
        return .init(scale:scroll.zoomScale,dx:scroll.contentOffset.x/scroll.bounds.width,dy:scroll.contentOffset.y/scroll.bounds.height)
    }
    private func apply(_ proposed:ActionPose){
        let p=viewport.bounded(proposed)
        guard let scroll,scroll.bounds.width>1,scroll.bounds.height>1 else{return}
        changing=true
        defer{changing=false}
        if abs(scroll.zoomScale-p.scale)>0.00001 {scroll.setZoomScale(p.scale,animated:false)}
        let to=CGPoint(x:p.dx*scroll.bounds.width,y:p.dy*scroll.bounds.height)
        if scroll.contentOffset != to{scroll.setContentOffset(to,animated:false)}
    }
    func update(mode requested:LensMode,receipt:Receipt?){
        guard let scroll,scroll.bounds.width>1,scroll.bounds.height>1 else{return}
        let now=CACurrentMediaTime()
        if requested != mode{
            mode=requested
            pause()
            marks?.removeFromSuperlayer();marks=nil
            if requested == .fit{
                if UIAccessibility.isReduceMotionEnabled{apply(.fit)}
                else{motion = .returning(pose,now);start()}
            }
            if requested == .follow{last=nil}
        }
        guard let receipt,receipt.cue.valid,receipt.cue.id != last?.cue.id,now-receipt.time<1.3 else{return}
        last=receipt
        guard !scroll.isDragging,!scroll.isZooming,!scroll.isDecelerating,!scroll.isTracking else{return}
        let cue=receipt.cue
        let goal=ActionPose.target(cue,in:viewport)
        let travel=mode == .follow && !UIAccessibility.isReduceMotionEnabled
        paint(receipt,scale:travel ? goal.scale:pose.scale)
        guard travel else{return}
        pause()
        if !receipt.earlier.isEmpty{
            // Show the fields together before settling on the last control.
            // This animates only the lens. Work on the Mac has already run.
            if pose.scale>1.01{motion = .returning(pose,now);start()}
            let finish=DispatchWorkItem{[weak self] in
                guard let self,self.mode == .follow,self.last?.cue.id==cue.id,
                      let scope=self.scroll,!scope.isTracking,!scope.isZooming,!scope.isDecelerating else{return}
                self.move(to:goal)
            }
            afterHold=finish
            DispatchQueue.main.asyncAfter(deadline:.now()+0.49,execute:finish)
        }else{move(to:goal)}
    }
    private func move(to goal:ActionPose){
        let now=CACurrentMediaTime(),initial=pose
        pause()
        let distance=hypot(goal.dx-initial.dx,goal.dy-initial.dy)
        let duration=min(0.42,0.21+0.09*distance)
        motion = .moving(initial,goal,now,duration)
        start()
    }
    private func start(){
        guard tick==nil else{return}
        let link=CADisplayLink(target:self,selector:#selector(step(_:)))
        let fps=Float(scroll?.window?.windowScene?.screen.maximumFramesPerSecond ?? 60)
        link.preferredFrameRateRange = .init(minimum:min(30,fps),maximum:fps,preferred:fps)
        link.add(to:.main,forMode:.common)
        tick=link
    }
    @objc private func step(_ link:CADisplayLink){
        guard let scroll,scroll.window != nil else{pause();return}
        if scroll.isDragging || scroll.isDecelerating || scroll.isZooming{manual();return}
        if scroll.isTracking {return}
        let now=link.targetTimestamp
        switch motion{
        case .moving(let from,let goal,let began,let duration):
            let t=(now-began)/duration
            apply(from.towards(goal,t))
            if t>=1{
                #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
                observe?("settled "+String(Int(scroll.zoomScale*100))+"%")
                #endif
                // A still target needs no display link while we wait for work.
                link.invalidate();tick=nil
                motion = .holding(now)
                let work=DispatchWorkItem{[weak self] in
                    guard let self,case .holding(let since)=self.motion,since==now else{return}
                    self.motion = .returning(self.pose,CACurrentMediaTime());self.start()
                }
                afterHold=work
                DispatchQueue.main.asyncAfter(deadline:.now()+1.1,execute:work)
            }
        case .returning(let from,let began):
            let t=(now-began)/0.38
            apply(from.towards(.fit,t))
            if t>=1{
                apply(.fit)
                #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
                observe?("fit "+String(Int(scroll.zoomScale*100))+"%")
                #endif
                link.invalidate();tick=nil;motion = .still
            }
        case .still,.holding:link.invalidate();tick=nil
        }
    }
    private func draw(_ r:CGRect,on layer:CALayer,ring:Bool,unit:CGFloat,begins:TimeInterval,animate:Bool){
        let pink=UIColor(red:1,green:0.64,blue:0.8,alpha:1).cgColor
        let sky=UIColor(red:0.38,green:0.82,blue:1,alpha:1).cgColor
        func stroke(_ path:UIBezierPath,_ color:CGColor) {
            let segment=CAShapeLayer()
            segment.path=path.cgPath;segment.lineWidth=2.2*unit;segment.lineCap = .round
            segment.fillColor=nil;segment.strokeColor=color
            segment.shadowColor=UIColor.black.cgColor;segment.shadowRadius=unit;segment.shadowOpacity=0.75
            segment.shadowOffset=CGSize(width:0,height:unit)
            if animate && !UIAccessibility.isReduceMotionEnabled {
                let ink=CABasicAnimation(keyPath:"strokeEnd")
                ink.fromValue=0;ink.toValue=1;ink.duration=ring ? 0.23:0.16;ink.beginTime=begins;ink.fillMode = .backwards
                segment.add(ink,forKey:"ink")
            }
            layer.addSublayer(segment)
        }
        if ring{stroke(UIBezierPath(ovalIn:r),pink);return}
        let side=min(12*unit,min(r.width,r.height)*0.36)
        let curve=min(side*0.69,5*unit)
        for (i,s) in [(1.0,1.0),(-1.0,1.0),(-1.0,-1.0),(1.0,-1.0)].enumerated(){
            let x=s.0>0 ? r.minX:r.maxX,y=s.1>0 ? r.minY:r.maxY
            let line=UIBezierPath()
            line.move(to:.init(x:x+s.0*side,y:y))
            line.addLine(to:.init(x:x+s.0*curve,y:y))
            line.addQuadCurve(to:.init(x:x,y:y+s.1*curve),controlPoint:.init(x:x,y:y))
            line.addLine(to:.init(x:x,y:y+s.1*side))
            stroke(line,i<2 ? sky:pink)
        }
    }
    private func paint(_ receipt:Receipt,scale:Double){
        guard let surface else{return}
        CATransaction.begin();CATransaction.setDisableActions(true)
        marks?.removeFromSuperlayer()
        let sheet=CALayer();sheet.frame=surface.bounds
        surface.layer.addSublayer(sheet);marks=sheet
        let duringBatch = !receipt.earlier.isEmpty
        for (i,target) in receipt.earlier.enumerated(){
            paint(target,scale:max(1,pose.scale),on:sheet,delay:Double(i)*0.056,tail:true,batch:true)
        }
        paint(receipt.cue,scale:scale,on:sheet,delay:Double(receipt.earlier.count)*0.056,tail:false,batch:duringBatch)
        CATransaction.commit()
    }
    private func paint(_ cue:ActionFocus,scale:Double,on sheet:CALayer,delay:Double,tail:Bool,batch:Bool){
        guard let surface else{return}
        let size=surface.bounds.size
        let unit=CGFloat(1/max(scale,1))
        let box=CGRect(x:cue.x*size.width,y:cue.y*size.height,width:cue.width*size.width,height:cue.height*size.height)
        let r=box.insetBy(dx:-4*unit,dy:-4*unit).intersection(surface.bounds.insetBy(dx:1.6*unit,dy:1.6*unit))
        guard !r.isNull,r.width>2,r.height>2 else{return}
        let layer=CALayer();layer.frame=surface.bounds
        let begins=CACurrentMediaTime()+(UIAccessibility.isReduceMotionEnabled ? 0:delay)
        let pink=UIColor(red:1,green:0.64,blue:0.8,alpha:1).cgColor
        draw(r,on:layer,ring:false,unit:unit,begins:begins,animate:true)
        if cue.kind == .click && !UIAccessibility.isReduceMotionEnabled{
            let center=CGPoint(x:cue.pointX*size.width,y:cue.pointY*size.height)
            let wave=CAShapeLayer()
            wave.frame=CGRect(x:center.x-15*unit,y:center.y-15*unit,width:30*unit,height:30*unit)
            wave.path=UIBezierPath(ovalIn:wave.bounds).cgPath
            wave.strokeColor=pink;wave.fillColor=nil;wave.lineWidth=2.4*unit
            let expand=CABasicAnimation(keyPath:"transform.scale")
            expand.fromValue=0.3;expand.toValue=1.4
            let dissolve=CABasicAnimation(keyPath:"opacity")
            dissolve.fromValue=0.94;dissolve.toValue=0
            let pulse=CAAnimationGroup()
            pulse.animations=[expand,dissolve];pulse.duration=0.34
            pulse.timingFunction=CAMediaTimingFunction(name:.easeOut)
            pulse.beginTime=begins;pulse.fillMode = .backwards
            wave.opacity=0;wave.add(pulse,forKey:"press")
            layer.addSublayer(wave)
        }
        if cue.kind == .typing && !tail {
            let caret=CAShapeLayer()
            let p=CGPoint(x:cue.pointX*size.width,y:cue.pointY*size.height)
            let h=min(15*unit,r.height*0.67)
            caret.path=UIBezierPath(roundedRect:.init(x:p.x+2*unit,y:p.y-h/2,width:2*unit,height:h),cornerRadius:unit).cgPath
            caret.fillColor=pink
            if !UIAccessibility.isReduceMotionEnabled{
                let blink=CABasicAnimation(keyPath:"opacity")
                blink.fromValue=1;blink.toValue=0.22;blink.autoreverses=true;blink.repeatCount=3;blink.duration=0.21
                caret.add(blink,forKey:"blink")
            }
            layer.addSublayer(caret)
        }
        sheet.addSublayer(layer)
        let fade=CAKeyframeAnimation(keyPath:"opacity")
        fade.values=[1,1,0];fade.keyTimes=[0,0.78,1];fade.duration=tail ? 0.68:(batch ? 1.88:1.43)
        fade.isRemovedOnCompletion=false;fade.fillMode = .forwards
        layer.add(fade,forKey:"end")
    }
}
