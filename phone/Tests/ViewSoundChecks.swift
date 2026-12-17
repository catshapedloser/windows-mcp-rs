import Foundation
// swiftc phone/Shared/ViewSound.swift phone/Tests/ViewSoundChecks.swift -o /tmp/viewsound && /tmp/viewsound
@main struct ViewSoundChecks{
    static func main(){
        var bad=0
        func check(_ ok:Bool,_ what:String){if !ok{bad+=1;print("FAILED  "+what)}}
        func pack(_ s:[Float32])->[Data]{s.withUnsafeBufferPointer{ViewSound.pack($0)}}
        check(pack([0,0,0]).isEmpty,"silence is not sent")
        let back=ViewSound.unpack(pack([0.5,-1,2,.nan])[0])
        check(back.count==4 && abs(back[0]-0.5)<0.001 && back[1] == -1 && back[2]==1 && back[3]==0,"samples survive, clipped: \(back)")
        let long=pack([Float32](repeating:0.1,count:ViewSound.most))
        check(long.count==2 && long.allSatisfy{$0.count<=ViewSound.most},"long buffers are split: \(long.map(\.count))")
        print(bad==0 ? "view sound checks passed":"\(bad) failed");exit(bad==0 ? 0:1)
    }
}
