import CoreGraphics

/// The mouse events one touch turns into on a shared desktop.
enum PointerPlan{
    struct Event:Equatable{let type:CGEventType;let button:CGMouseButton;let click:Int64}
    static func events(_ spot:RemotePoint)->[Event]{
        func left(_ type:CGEventType,_ click:Int64=1)->Event{.init(type:type,button:.left,click:click)}
        func clicked(_ n:Int64)->[Event]{[left(.leftMouseDown,n),left(.leftMouseUp,n)]}
        switch spot.act{
        case nil:return (1...spot.count).flatMap{clicked(Int64($0))}
        case .second:return clicked(2)
        case .menu:return [.init(type:.rightMouseDown,button:.right,click:1),.init(type:.rightMouseUp,button:.right,click:1)]
        case .down:return [left(.leftMouseDown)]
        case .drag:return [left(.leftMouseDragged)]
        case .up:return [left(.leftMouseUp)]
        }
    }
}
