import Foundation
// swiftc phone/Shared/ZoomCrop.swift phone/Tests/ZoomCropChecks.swift -o /tmp/zoomcrop && /tmp/zoomcrop
@main struct ZoomCropChecks{
    static func main(){
        var bad=0
        func check(_ ok:Bool,_ what:String){if !ok{bad+=1;print("FAILED  "+what)}}
        let screen=CGRect(x:0,y:0,width:1600,height:1000)
        let left=CGRect(x:-1920,y:0,width:1920,height:1080)
        let wide=ZoomCrop.fit(CGRect(x:100,y:100,width:800,height:200),in:screen)!
        check(wide.width==800 && wide.height==500,"a wide strip is padded to the screen's shape: \(wide)")
        check(wide.contains(CGRect(x:100,y:100,width:800,height:200)),"and still holds what was asked for")
        let tall=ZoomCrop.fit(CGRect(x:700,y:100,width:100,height:600),in:screen)!
        check(tall.width==960 && tall.height==600,"a tall one grows sideways: \(tall)")
        let dot=ZoomCrop.fit(CGRect(x:1590,y:990,width:10,height:10),in:screen)!
        check(dot.width==480 && dot.maxX==1600 && dot.maxY==1000,"a tiny corner control gets the smallest size, kept on screen: \(dot)")
        let other=ZoomCrop.fit(CGRect(x:-1900,y:20,width:600,height:300),in:left)!
        check(left.contains(other) && other.minX == -1900,"a monitor left of the main one: \(other)")
        check(ZoomCrop.fit(screen,in:screen)==nil,"nearly everything is just the whole screen")
        check(ZoomCrop.fit(CGRect(x:4000,y:0,width:100,height:100),in:screen)==nil,"off this monitor")
        check(ZoomCrop.fit(CGRect(x:0,y:0,width:0,height:5),in:screen)==nil,"empty")
        let near=ZoomCrop.around(CGRect(x:200,y:200,width:40,height:20),in:screen)!
        check(near.width==800 && near.height==500,"one small mark is shown twice as close: \(near)")
        check(near.contains(CGRect(x:200,y:200,width:40,height:20)),"and stays in view")
        let spread=ZoomCrop.around(CGRect(x:100,y:100,width:700,height:100),in:screen)!
        check(spread.width==1120,"marks far apart get room around all of them: \(spread)")
        check(ZoomCrop.around(CGRect(x:0,y:0,width:1200,height:700),in:screen)==nil,"marks all over show the whole screen")
        check(left.contains(ZoomCrop.around(CGRect(x:-30,y:1050,width:20,height:20),in:left)!),"a corner of a monitor on the left")
        let small=CGRect(x:200,y:200,width:40,height:20),far=CGRect(x:1400,y:850,width:40,height:20)
        let close=Framing.whole.afterMark(small,drawing:false,on:screen)
        check(close == .marked(near),"a mark gets a close-up: \(close)")
        check(close.afterMark(CGRect(x:300,y:250,width:30,height:30),drawing:false,on:screen)==close,"a second one already in view does not move it")
        if case .marked(let part)=close.afterMark(far,drawing:false,on:screen){check(part.contains(far),"one elsewhere moves it")}
        else{check(false,"one elsewhere moves it")}
        let mine=Framing.asked(CGRect(x:0,y:0,width:640,height:400))
        check(mine.afterMark(small,drawing:false,on:screen)==mine,"her zoom stays when the mark is inside it")
        check(mine.afterMark(far,drawing:false,on:screen) != mine,"and gives way when it would hide the mark")
        check(close.afterMark(far,drawing:true,on:screen) == .whole,"a drawing outside the close-up is watched whole")
        check(close.afterWork(at:CGPoint(x:1400,y:850)) == .whole,"work outside a close-up brings the screen back")
        check(close.afterWork(at:CGPoint(x:220,y:210))==close,"work inside it does not")
        check(mine.afterWork(at:CGPoint(x:1400,y:850))==mine,"work never undoes her zoom")
        check(ZoomCrop.rect(["rect":[1,2,3,4]])==CGRect(x:1,y:2,width:3,height:4),"engine rect")
        check(ZoomCrop.rect(["rect":NSNull()])==nil,"zoom off")
        var follow=WindowFollow(at:CGPoint(x:100,y:100))
        check(follow.see(CGPoint(x:100,y:100))==nil,"a still window moves nothing")
        check(follow.see(CGPoint(x:160,y:100))==nil && follow.see(CGPoint(x:220,y:130))==nil,"a drag is waited out")
        check(follow.see(CGPoint(x:220,y:130))==CGVector(dx:120,dy:30),"then the whole shift at once")
        check(follow.see(CGPoint(x:220,y:130))==nil,"and only once")
        print(bad==0 ? "zoom crop checks passed":"\(bad) failed")
        exit(bad==0 ? 0:1)
    }
}
