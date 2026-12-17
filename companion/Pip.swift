import AppKit
import QuartzCore

// Pip only watches Pilot's current target. No global mouse or keyboard monitor.
enum Expression: Int, CaseIterable {
    case ready, listening, thinking, following, pouncing, carrying, reading, paused, done, puzzled

    var duration: Double {
        switch self {
        case .ready: return 0.22
        case .listening: return 0.32
        case .thinking, .reading: return 1.45
        case .done: return 0.88
        case .carrying,.pouncing:return 0.66
        default: return 0.48
        }
    }
}

struct Pip {
    var mode: Expression = .ready
    var gaze = CGPoint.zero
    var began = CACurrentMediaTime()
    var blink = -10.0
    var motion = true

    // A single vector master, drawn in the pill, in the menu and on the app icon.
    // Local coordinate system is 40 points wide, measured down from the top.
    func draw(in box:CGRect, time:Double, volume:CGFloat=0, template:Bool=false,
              saturation:CGFloat=1, edge:Bool=false, wear:(()->Void)?=nil) {
        guard let ctx=NSGraphicsContext.current?.cgContext else {return}
        ctx.saveGState()
        defer { ctx.restoreGState() }
        let t=motion ? max(0,time-began) : 10
        let spring=motion ? sin(min(1,t/0.32) * .pi)*exp(-3.2*t) : 0
        let alert=mode == .listening ? 1.0:0
        let level=motion ? min(1,max(0,volume))*alert : 0
        let flat=mode == .paused
        let smile=mode == .done
        let jump=smile && t<0.42 ? sin(t * .pi/0.42)*3.3 : 0
        let squish=mode == .pouncing ? spring*0.23 : smile ? -0.06*spring:0
        let tilt=(mode == .puzzled ? -0.16 : mode == .thinking ? 0.13 : mode == .carrying ? -0.075 : 0) + 0.04*spring
        let paper=template ? NSColor.black:NSColor.pilotText
        func muted(_ color:NSColor)->NSColor {
            color.blended(withFraction:1-saturation,of:NSColor(white:0.72,alpha:1)) ?? color
        }
        let blue=muted(.pilotSky)
        let pink=muted(.pilotRose)
        let purple=muted(.pilotViolet)
        let ink=NSColor(srgbRed:0.077,green:0.068,blue:0.148,alpha:1)
        let coolShade=NSColor(srgbRed:0.82,green:0.83,blue:0.98,alpha:1)
        ctx.translateBy(x:box.midX,y:box.midY)
        ctx.scaleBy(x:box.width/40,y:box.height/40)
        ctx.translateBy(x:0,y:(flat ? 2:0)-jump-level*1.4)
        ctx.rotate(by:tilt)
        ctx.scaleBy(x:1+squish*0.34,y:1-squish)
        ctx.translateBy(x:-20,y:-20)
        func pt(_ x:CGFloat,_ y:CGFloat)->CGPoint{.init(x:x,y:y)}
        func line(_ points:[CGPoint],_ color:NSColor,_ width:CGFloat) {
            let p=NSBezierPath()
            p.move(to:points[0])
            for point in points.dropFirst(){p.line(to:point)}
            p.lineCapStyle = .round
            p.lineJoinStyle = .round
            p.lineWidth=width
            color.setStroke();p.stroke()
        }
        func dot(_ x:CGFloat,_ y:CGFloat,_ w:CGFloat,_ h:CGFloat,_ color:NSColor){
            color.setFill();NSBezierPath(ovalIn:CGRect(x:x-w/2,y:y-h/2,width:w,height:h)).fill()
        }
        let tip=flat ? 11.7 : 4.8-alert*1.35-level*1.75
        let ear=flat ? 1.8 : 5.4
        let earTime = motion && t<0.52 ? max(0,sin(t*2*Double.pi/0.52)) : 0
        let flick=(mode == .thinking || mode == .puzzled || mode == .listening) ? spring*2.8+earTime*1.5 : 0
        let head=NSBezierPath()
        head.move(to:pt(4.2,20))
        head.line(to:pt(ear-1,tip+2+flick))
        head.curve(to:pt(ear+2.5,tip+0.3+flick),controlPoint1:pt(ear-1,tip-0.3+flick),controlPoint2:pt(ear+0.1,tip-1.1+flick))
        head.line(to:pt(14,10.3))
        head.curve(to:pt(26,10.3),controlPoint1:pt(18,9.5),controlPoint2:pt(22,9.5))
        head.line(to:pt(37.5-ear,tip+0.3))
        head.curve(to:pt(41-ear,tip+2),controlPoint1:pt(39.9-ear,tip-1.1),controlPoint2:pt(41-ear,tip-0.3))
        head.line(to:pt(35.8,20))
        head.curve(to:pt(20,35.2),controlPoint1:pt(40.4,31),controlPoint2:pt(31,35.2))
        head.curve(to:pt(4.2,20),controlPoint1:pt(9,35.2),controlPoint2:pt(-0.4,31))
        head.close()
        paper.setFill();head.fill()
        if !template {
            ctx.saveGState();head.addClip()
            // The two patches follow the ears. Use a broad, cool contact
            // shadow along the jaw so the white face reads at menu size.
            coolShade.setFill()
            let shadow=NSBezierPath()
            shadow.move(to:pt(0,19))
            shadow.curve(to:pt(40,19),controlPoint1:pt(6,38),controlPoint2:pt(34,38))
            shadow.line(to:pt(40,40));shadow.line(to:pt(0,40));shadow.close();shadow.fill()
            let patch=NSBezierPath()
            patch.move(to:pt(0,0));patch.line(to:pt(17.7,0))
            patch.curve(to:pt(5.5,18.6),controlPoint1:pt(19.6,12.2),controlPoint2:pt(14.2,18.1))
            patch.line(to:pt(0,19));patch.close()
            blue.setFill();patch.fill()
            let right=NSBezierPath()
            right.move(to:pt(25,0));right.line(to:pt(40,0));right.line(to:pt(40,21.6))
            right.curve(to:pt(25,0),controlPoint1:pt(28.7,20),controlPoint2:pt(23,15.4))
            right.close();pink.setFill();right.fill()
            line([pt(18.7,9),pt(19.6,13.7)],purple,1.7)
            line([pt(22.2,9),pt(21.95,12.6)],coolShade,1.5)
            ctx.restoreGState()
            // A white face needs a line around it on a light ground.
            if edge{ink.withAlphaComponent(0.7).setStroke();head.lineWidth=1.3;head.stroke()}
            if !flat{
                for side in [-1.0,1.0]{
                    let inner=NSBezierPath()
                    inner.move(to:pt(20+side*13.2,tip+3.65+(side<0 ? flick:0)))
                    inner.line(to:pt(20+side*13,15.5))
                    inner.line(to:pt(20+side*8.25,12.3))
                    inner.close()
                    NSColor(srgbRed:0.33,green:0.23,blue:0.57,alpha:1).setFill()
                    inner.fill()
                }
            }
            for side in [-1.0,1.0]{
                dot(20+side*10.85,25.75,4.7,2.35,side<0 ? blue.withAlphaComponent(0.65):pink.withAlphaComponent(0.78))
            }
        }
        let scan=mode == .reading && t<1.44 ? -1.45*cos(t*8.7):0
        let lookUp=mode == .thinking ? -1.7 : mode == .reading ? 1:0
        let gx=min(2,max(-2,gaze.x*1.9+scan))
        let gy=min(1.8,max(-1.8,gaze.y*1.35+lookUp))
        let eyelid=motion ? min(1,abs(time-blink-0.075)/0.067) : 1
        if template{ctx.setBlendMode(.clear)}
        for side in [-1.0,1.0]{
            let x=20+side*8+gx
            let y=20.6+gy
            if smile {
                let p=NSBezierPath()
                p.move(to:pt(x-2.75,y+0.8))
                p.curve(to:pt(x+2.75,y+0.8),controlPoint1:pt(x-2.4,y-2.8),controlPoint2:pt(x+2.4,y-2.8))
                ink.setStroke();p.lineWidth=2.1;p.lineCapStyle = .round;p.stroke()
            }else if flat{
                line([pt(x-2.3,y),pt(x+2.3,y)],ink,2.2)
            }else{
                let h=1.6+eyelid*(5.95+alert*0.85)
                dot(x,y,template ? 5.9:5.5,h,ink)
                if !template && h>5.4{
                    dot(x-0.67,y-1.42,1.97,2.1,paper)
                    dot(x+0.94,y+1.4,1.04,1.09,purple)
                }
            }
            if !template {
                for i in 0...1 {
                    line([pt(20+side*13.5,25+CGFloat(i)*2.35),pt(20+side*18.5,24.2+CGFloat(i)*4.2)],ink,1.0)
                }
            }
        }
        if mode == .reading && !template{
            let y=21.3+gy
            for side in [-1.0,1.0]{
                let rim=NSBezierPath(roundedRect:.init(x:20+side*8-5.45,y:y-4.3,width:10.9,height:8.6),xRadius:3.8,yRadius:3.8)
                NSColor(srgbRed:0.33,green:0.22,blue:0.65,alpha:1).setStroke()
                rim.lineWidth=1.1;rim.stroke()
            }
            line([pt(17.4,y),pt(22.6,y)],ink,1.15)
        }
        let nx=20+gx*0.52,ny=25+gy*0.65
        line([pt(nx-1.23,ny-0.6),pt(nx+1.23,ny-0.6),pt(nx,ny+0.67),pt(nx-1.23,ny-0.6)],ink,template ? 2:1.48)
        if !template {
            if mode == .puzzled || (level>0.42 && mode == .listening) {
                dot(nx,ny+3.4,2.5,2.4+level*1.9,ink)
            } else {
                for x in [-1.0,1.0]{
                    let p=NSBezierPath()
                    p.move(to:pt(nx,ny+0.9))
                    p.curve(to:pt(nx+x*3.05,ny+2.05),controlPoint1:pt(nx,ny+2.95),controlPoint2:pt(nx+x*2.57,ny+3.3))
                    ink.setStroke();p.lineWidth=1.3;p.lineCapStyle = .round;p.stroke()
                }
            }
            if box.width>=35 && !flat {
                // Tiny paws follow the key rhythm. They settle when the burst ends.
                for side in [-1.0,1.0] {
                    let x=20+side*9.4
                    let beat=mode == .carrying && t<0.64 ? sin(t*Double.pi/0.64)*max(0,side*sin(t*Double.pi*10))*3.9:0.0
                    let y=33.25-beat-(mode == .pouncing ? spring*3:0)
                    dot(x,y+0.56,8.7,6.3,ink)
                    dot(x,y,7.5,5.5,coolShade)
                    dot(x,y-0.5,7.25,4.7,paper)
                    for d in [-1.2,1.2]{line([pt(x+d,y+0.6),pt(x+d,y+2.2)],side<0 ? blue:pink,0.82)}
                }
            }
            if mode == .thinking && t<1.4{
                for i in 0..<3{
                    let wave=Double(i)*0.77+t*5.4
                    let r=1.5+0.5*sin(wave)
                    dot(23.5+3.7*Double(i),5.5-0.65*Double(i)+0.8*cos(wave),r,r,i==0 ? blue:i==1 ? purple:pink)
                }
            }
            if smile && t<0.82 {
                let s=3.7*sin(.pi*t/0.82)
                for (x,y,k) in [(36.5,5.0,1.0),(2.5,11.0,0.6)]{
                    let r=k*s
                    line([pt(x-r,y),pt(x+r,y)],x>15 ? pink:blue,1.45)
                    line([pt(x,y-r),pt(x,y+r)],x>15 ? pink:blue,1.45)
                }
            }
            // What the cat has on moves with her: it draws in her own space.
            wear?()
        }
    }

    @MainActor static func menuIcon() ->NSImage {
        let image=NSImage(size:.init(width:20,height:20),flipped:true){ r in
            Pip().draw(in:r,time:0,template:true)
            return true
        }
        image.isTemplate=true
        image.accessibilityDescription="CircuitPaw Pilot"
        return image
    }
}
