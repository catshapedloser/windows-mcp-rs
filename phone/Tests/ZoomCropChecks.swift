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
        check(ZoomCrop.rect(["rect":[1,2,3,4]])==CGRect(x:1,y:2,width:3,height:4),"engine rect")
        check(ZoomCrop.rect(["rect":NSNull()])==nil,"zoom off")
        print(bad==0 ? "zoom crop checks passed":"\(bad) failed")
        exit(bad==0 ? 0:1)
    }
}
