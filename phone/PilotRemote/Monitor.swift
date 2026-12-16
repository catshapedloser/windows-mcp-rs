import SwiftUI
import UIKit
import AVFoundation

private final class TouchCanvas:UIScrollView,UIScrollViewDelegate{
    let surface=UIView()
    let lens=ActionLens()
    var video:AVSampleBufferDisplayLayer?
    var touch:((CGPoint,Int)->Void)?
    var wheel:((Int)->Void)?
    var aspect:Double=1.6{didSet{if oldValue != aspect{setNeedsLayout()}}}
    private var viewport:ActionViewport?
    private func alignImage(){
        guard let viewport else{return}
        let center=viewport.center(at:zoomScale)
        if surface.center != center{surface.center=center}
    }
    func scrollViewDidZoom(_ scrollView:UIScrollView){alignImage()}
    private var lastWheel:CGFloat=0
    override init(frame:CGRect){
        super.init(frame:frame)
        minimumZoomScale=1;maximumZoomScale=6
        showsHorizontalScrollIndicator=false;showsVerticalScrollIndicator=false
        bounces=false;bouncesZoom=false;scrollsToTop=false
        delegate=self
        contentInsetAdjustmentBehavior = .never
        addSubview(surface)
        lens.attach(self,to:surface)
        let tap=UITapGestureRecognizer(target:self,action:#selector(click))
        surface.addGestureRecognizer(tap)
        let hold=UILongPressGestureRecognizer(target:self,action:#selector(doubleClick))
        hold.minimumPressDuration=0.42;surface.addGestureRecognizer(hold)
        let swipe=UIPanGestureRecognizer(target:self,action:#selector(wheelPan))
        swipe.maximumNumberOfTouches=1
        addGestureRecognizer(swipe)
        panGestureRecognizer.require(toFail:swipe)
        isAccessibilityElement=true
        accessibilityLabel="Live Mac display"
        accessibilityHint="Pinch to zoom."
    }
    required init?(coder:NSCoder){fatalError()}
    func attach(_ display:RemoteDisplay){
        guard video !== display.output else{return}
        video?.removeFromSuperlayer()
        display.output.removeFromSuperlayer()
        video=display.output
        surface.layer.addSublayer(display.output)
        setNeedsLayout()
    }
    func viewForZooming(in scrollView:UIScrollView)->UIView?{surface}
    func scrollViewWillBeginDragging(_ scrollView:UIScrollView){lens.manual()}
    func scrollViewWillBeginZooming(_ scrollView:UIScrollView,with view:UIView?){
        if [.began,.changed].contains(pinchGestureRecognizer?.state ?? .possible){lens.manual()}
    }
    override func didMoveToWindow(){
        super.didMoveToWindow()
        if window == nil{lens.release()}
    }
    override func gestureRecognizerShouldBegin(_ gesture:UIGestureRecognizer)->Bool{
        if let pan=gesture as? UIPanGestureRecognizer,pan !== panGestureRecognizer {
            return zoomScale<=1.001 && wheel != nil && abs(pan.velocity(in:self).y)>abs(pan.velocity(in:self).x)
        }
        return super.gestureRecognizerShouldBegin(gesture)
    }
    @objc private func wheelPan(_ sender:UIPanGestureRecognizer){
        if sender.state == .began{lastWheel=0}
        let y=sender.translation(in:self).y
        let delta=Int((y-lastWheel)/10)
        if delta != 0{wheel?(delta);lastWheel+=CGFloat(delta)*10}
    }
    @objc private func click(_ sender:UITapGestureRecognizer){point(sender.location(in:surface),1)}
    @objc private func doubleClick(_ sender:UILongPressGestureRecognizer){
        if sender.state == .began{point(sender.location(in:surface),2)}
    }
    private func point(_ p:CGPoint,_ n:Int){
        guard let touch,surface.bounds.contains(p),!isZooming,!isDragging,!isDecelerating else{return}
        touch(CGPoint(x:p.x/surface.bounds.width,y:p.y/surface.bounds.height),n)
    }
    private var displayed:UUID?
    func mark(_ touch:RemoteSession.Press?){
        guard let touch,displayed != touch.id, CACurrentMediaTime()-touch.time<0.35,
              surface.bounds.width>0,surface.bounds.height>0 else{return}
        displayed=touch.id
        let p=CGPoint(x:touch.point.x*surface.bounds.width,y:touch.point.y*surface.bounds.height)
        let circle=CAShapeLayer(),d:CGFloat=(touch.double ? 34:28)/zoomScale
        circle.bounds=CGRect(x:0,y:0,width:d,height:d)
        circle.path=UIBezierPath(ovalIn:circle.bounds).cgPath
        circle.fillColor=UIColor(red:1,green:0.66,blue:0.81,alpha:0.21).cgColor
        circle.strokeColor=UIColor(red:0.48,green:0.86,blue:1,alpha:1).cgColor
        circle.lineWidth=2.5/zoomScale;circle.position=p
        let dot=CAShapeLayer()
        dot.path=UIBezierPath(ovalIn:circle.bounds.insetBy(dx:d*0.38,dy:d*0.38)).cgPath
        dot.fillColor=UIColor(red:1,green:0.56,blue:0.76,alpha:1).cgColor
        circle.addSublayer(dot)
        surface.layer.addSublayer(circle)
        let spring=CABasicAnimation(keyPath:"transform.scale")
        spring.fromValue=UIAccessibility.isReduceMotionEnabled ? 1:0.5
        spring.toValue=UIAccessibility.isReduceMotionEnabled ? 1:1.6
        let fade=CABasicAnimation(keyPath:"opacity")
        fade.fromValue=1;fade.toValue=0
        let group=CAAnimationGroup();group.animations=[spring,fade]
        group.duration=UIAccessibility.isReduceMotionEnabled ? 0.1:0.32
        group.isRemovedOnCompletion=false;group.fillMode = .forwards
        CATransaction.begin()
        CATransaction.setCompletionBlock{circle.removeFromSuperlayer()}
        circle.add(group,forKey:"press")
        CATransaction.commit()
    }
    override func layoutSubviews(){
        super.layoutSubviews()
        guard bounds.width>1,bounds.height>1 else{return}
        let current=ActionViewport(size:bounds.size,aspect:aspect)
        if viewport != current{
            viewport=current
            setZoomScale(1,animated:false)
            surface.frame=CGRect(origin:.zero,size:current.fitted)
            contentSize=current.fitted
            contentOffset = .zero
            alignImage()
            lens.resize(to:current)
        }
        CATransaction.begin();CATransaction.setDisableActions(true)
        video?.frame=surface.bounds
        CATransaction.commit()
    }
}
private struct LiveSurface:UIViewRepresentable{
    @ObservedObject var session:RemoteSession
    func makeUIView(context:Context)->UIScrollView{
        let view=TouchCanvas();view.attach(session.video)
        view.lens.onManual={ [weak session] in session?.lensMode = .manual }
        #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
        view.lens.observe={ [weak session] label in
            if let session,session.trialStart>0{session.recordTrial(label)}
        }
        #endif
        return view
    }
    func updateUIView(_ view:UIScrollView,context:Context){
        guard let view=view as? TouchCanvas else{return}
        view.aspect=session.status?.aspect ?? 1.6
        view.attach(session.video)
        view.layoutIfNeeded()
        view.accessibilityHint=session.canControl ? "Pinch to zoom. Tap to click. Hold to double click. Swipe to scroll when zoomed out.":"View only. Pinch to zoom."
        view.touch=session.canControl ? {p,n in session.tap(p,count:n)}:nil
        view.wheel=session.canControl ? {delta in session.scroll(delta)}:nil
        if session.canControl{view.mark(session.press)}
        if session.hasPicture{
            view.lens.updateGuides(session.status?.marks ?? [])
            view.lens.update(mode:session.lensMode,receipt:session.lensEvent)
        }else{view.lens.release()}
    }
    static func dismantleUIView(_ view:UIScrollView,coordinator:()){
        (view as? TouchCanvas)?.lens.release()
    }
}

struct Monitor:View{
    @ObservedObject var session:RemoteSession
    var body:some View{
        GeometryReader{geo in
            ZStack{
                Ink.paper
                LiveSurface(session:session)
                    .frame(maxWidth:.infinity,maxHeight:.infinity)
                    .clipped()
                if !session.hasPicture{
                    VStack(spacing:12){
                        ProgressView().tint(Ink.sky)
                        Text(session.status?.media==true ? "Waiting for the first frame":"Starting the Mac view").font(.headline)
                    }.multilineTextAlignment(.center).padding()
                }
            }.frame(width:geo.size.width,height:geo.size.height)
            .overlay(alignment:.topLeading){
                if session.hasPicture,let screen=session.status?.screen{
                    Label(screen,systemImage:"display")
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal,10).padding(.vertical,6)
                        .background(.ultraThinMaterial,in:Capsule())
                        .padding(10).id(screen).transition(.opacity)
                        .allowsHitTesting(false)
                }
            }
            .animation(.easeOut(duration:0.25),value:session.status?.screen)
        }
    }
}
