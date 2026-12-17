import AppKit
import QuartzCore

/// Freehand strokes on the screen. They are vector layers, not part of the mark
/// bitmap, so the compositor draws each one in smoothly at no cost to the app.
struct InkStroke {
    /// Top-left screen points, like every other mark.
    var path:CGPath
    var color:NSColor
    var width:CGFloat
    var fill:NSColor?
    var length:CGFloat
}

enum Ink {
    /// Points per second for the pen, and the longest a whole drawing may take.
    static let speed:CGFloat=2600
    static let longest=3.0

    static func color(_ code:Any?)->NSColor?{
        guard let code=code as? String,code.count==7,code.hasPrefix("#"),
              let rgb=UInt64(code.dropFirst(),radix:16) else{return nil}
        return NSColor(srgbRed:CGFloat(rgb>>16)/255,green:CGFloat((rgb>>8)&255)/255,blue:CGFloat(rgb&255)/255,alpha:1)
    }

    static func strokes(_ value:Any?,pen:NSColor)->[InkStroke]{
        guard let list=value as? [[String:Any]],list.count<=200 else{return []}
        return list.compactMap{item in
            guard let data=item["d"] as? String,let (path,length)=path(data) else{return nil}
            let width=min(40,max(1,(item["width"] as? NSNumber)?.doubleValue ?? 4))
            return InkStroke(path:path,color:color(item["color"]) ?? pen,width:width,fill:color(item["fill"]),length:length)
        }
    }

    /// The engine sends only absolute M, L, C and Z, with spaces between numbers.
    static func path(_ data:String)->(CGPath,CGFloat)?{
        let path=CGMutablePath()
        var numbers=[CGFloat](),command:Character=" ",word=""
        var at=CGPoint.zero,start=CGPoint.zero,length:CGFloat=0
        func distance(_ a:CGPoint,_ b:CGPoint)->CGFloat{hypot(a.x-b.x,a.y-b.y)}
        func push(){
            if let v=Double(word){numbers.append(CGFloat(v))}
            word=""
        }
        func finish(){
            push()
            let p=stride(from:0,to:numbers.count-1,by:2).map{CGPoint(x:numbers[$0],y:numbers[$0+1])}
            switch command{
            case "M" where p.count==1:path.move(to:p[0]);at=p[0];start=p[0]
            case "L" where p.count==1:path.addLine(to:p[0]);length+=distance(at,p[0]);at=p[0]
            case "C" where p.count==3:
                path.addCurve(to:p[2],control1:p[0],control2:p[1])
                length+=distance(at,p[0])+distance(p[0],p[1])+distance(p[1],p[2]);at=p[2]
            case "Z":path.closeSubpath();length+=distance(at,start);at=start
            default:break
            }
            numbers.removeAll(keepingCapacity:true)
        }
        for c in data{
            if "MLCZ".contains(c){if command != " "{finish()};command=c}
            else if c==" "{push()}
            else{word.append(c)}
        }
        if command != " "{finish()}
        return path.isEmpty ? nil:(path,max(1,length))
    }

    /// Strokes in order, each starting as the one before it ends. `born` is when
    /// the mark arrived, so a layer rebuilt later picks up where it should be.
    private static func one(_ stroke:InkStroke)->Double{min(0.5,max(0.06,Double(stroke.length/speed)))}
    /// How long the pen takes over a whole drawing.
    static func seconds(_ strokes:[InkStroke])->Double{min(longest,strokes.reduce(0){$0+one($1)})}

    static func layer(_ strokes:[InkStroke],born:Double,flip:Bool,animated:Bool,thick:CGFloat=1)->CALayer{
        let group=CALayer()
        group.anchorPoint = .zero
        var mirror=CGAffineTransform(scaleX:1,y:flip ? -1:1)
        let natural=strokes.reduce(0.0){$0+one($1)}
        let pace=min(1,longest/max(0.001,natural))
        var delay=0.0
        for stroke in strokes{
            guard let path=stroke.path.copy(using:&mirror) else{continue}
            let time=one(stroke)*pace
            let begin=born+delay
            delay+=time
            func line(_ color:NSColor,_ width:CGFloat,_ fill:NSColor?)->CAShapeLayer{
                let shape=CAShapeLayer()
                shape.path=path
                shape.strokeColor=color.cgColor
                shape.fillColor=fill?.cgColor ?? NSColor.clear.cgColor
                shape.lineWidth=width
                shape.lineCap = .round;shape.lineJoin = .round
                if animated{
                    let draw=CABasicAnimation(keyPath:"strokeEnd")
                    draw.fromValue=0;draw.toValue=1
                    draw.beginTime=begin;draw.duration=time
                    draw.timingFunction=CAMediaTimingFunction(name:.easeInEaseOut)
                    draw.fillMode = .backwards
                    shape.add(draw,forKey:"draw")
                    if fill != nil{
                        // The colour washes in once its outline is closed.
                        let wash=CABasicAnimation(keyPath:"fillColor")
                        wash.fromValue=NSColor.clear.cgColor;wash.toValue=fill?.cgColor
                        wash.beginTime=begin+time;wash.duration=0.18
                        wash.fillMode = .backwards
                        shape.add(wash,forKey:"wash")
                    }
                }
                return shape
            }
            // A dark edge keeps the stroke readable over any page.
            let width=stroke.width*thick
            group.addSublayer(line(NSColor.black.withAlphaComponent(0.4),width+2.5*thick,nil))
            group.addSublayer(line(stroke.color,width,stroke.fill))
            guard animated else{continue}
            let size=max(12*thick,width+8*thick)
            let tip=CALayer()
            tip.bounds=CGRect(x:0,y:0,width:size,height:size)
            tip.cornerRadius=size/2
            tip.backgroundColor=stroke.color.cgColor
            tip.borderColor=NSColor.white.cgColor;tip.borderWidth=2
            tip.opacity=0
            let travel=CAKeyframeAnimation(keyPath:"position")
            travel.path=path;travel.calculationMode = .paced
            travel.timingFunction=CAMediaTimingFunction(name:.easeInEaseOut)
            let visible=CABasicAnimation(keyPath:"opacity")
            visible.fromValue=1;visible.toValue=1
            let ride=CAAnimationGroup()
            ride.animations=[travel,visible]
            ride.beginTime=begin;ride.duration=time
            tip.add(ride,forKey:"ride")
            group.addSublayer(tip)
        }
        return group
    }
}
