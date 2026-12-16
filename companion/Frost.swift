import AppKit

/// Liquid Glass behind a Pilot surface. Whatever a surface draws goes in
/// `face`: the material is only promised behind a glass view's own content.
final class Frost:NSGlassEffectView {
    let face=Face()
    init(radius:CGFloat,tint:NSColor?=nil,holding body:NSView?=nil){
        super.init(frame:.zero)
        cornerRadius=radius
        tintColor=tint
        appearance=NSAppearance(named:.darkAqua)
        contentView=body ?? face
    }
    required init?(coder:NSCoder){fatalError()}
}

/// A drawing surface with no state of its own.
final class Face:NSView {
    var paint:((CGRect)->Void)?
    override var isFlipped:Bool{true}
    override func draw(_ dirtyRect:NSRect){paint?(bounds)}
}
