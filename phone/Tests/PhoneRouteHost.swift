// The Mac side of "on my phone": the real PhoneControl (router, queue, runner processes) behind a
// bare stand-in for the app, with a stand-in `hands` that writes down what would reach the phone.
// Typed, spoken and Pilot Remote asks all arrive at `routePhone` in the app. Not part of any app build.
//
//   swiftc -parse-as-library phone/Shared/PhoneControlState.swift companion/PhoneControl.swift \
//          phone/Tests/PhoneRouteHost.swift -o /tmp/phoneroute && /tmp/phoneroute
import AppKit

enum PilotWire{ static let directory=FileManager.default.temporaryDirectory.appendingPathComponent("pilot-route-host") }
@MainActor final class Controller{
    let phoneControl=PhoneControl()
    let phone=Phone(),replies=Replies()
    var shown=[String]()
    func update(_ title:String,_ words:String){shown.append(title+": "+words)}
}
@MainActor final class Phone{
    var askedWire:UInt64?=7
    var answered=[String]()
    func answer(_ words:String,wire:UInt64?){answered.append(words)}
}
@MainActor final class Replies{
    var said=[String]()
    func present(_ owner:Controller,title:String,text:String,final:Bool){said.append(text)}
}

@main struct PhoneRouteHost{
    @MainActor static func main()async throws{
        // The control class finds its tool and runner inside its own bundle.
        let here=Bundle.main.bundleURL,files=FileManager.default
        let tool=here.appendingPathComponent("Contents/MacOS/PilotHandsCtl")
        let runner=Bundle.main.resourceURL!.appendingPathComponent("PhoneRunner")
        let log=here.appendingPathComponent("hands.log")
        let made=[here.appendingPathComponent("Contents"),runner,log]
        guard !files.fileExists(atPath:made[0].path),!files.fileExists(atPath:runner.path) else{fatalError("run it from an empty folder")}
        defer{for url in made+[PilotWire.directory]{try? files.removeItem(at:url)}}
        try files.createDirectory(at:tool.deletingLastPathComponent(),withIntermediateDirectories:true)
        try files.createDirectory(at:runner,withIntermediateDirectories:true)
        try files.createDirectory(at:PilotWire.directory,withIntermediateDirectories:true)
        try Data().write(to:runner.appendingPathComponent("stand-in.xctestrun"))
        try """
        #!/bin/sh
        echo "$@" >> '\(log.path)'
        case "$1" in
        up) sleep 1; echo "Hands is up on Stand-in iPhone" ;;
        do) echo "Did: $2" ;;
        esac
        """.write(to:tool,atomically:true,encoding:.utf8)
        try files.setAttributes([.posixPermissions:0o755],ofItemAtPath:tool.path)

        var failed=0
        func check(_ ok:Bool,_ what:String){print(ok ? "ok  ":"FAIL",what);if !ok{failed+=1}}
        func reached()->[String]{((try? String(contentsOf:log,encoding:.utf8)) ?? "").split(separator:"\n").map(String.init).filter{$0.hasPrefix("do ")}}
        func settle(_ app:Controller)async{for _ in 0..<80 where app.phoneControl.pending{try? await Task.sleep(for:.milliseconds(100))}}

        let cases:[(String,String,Bool,Bool,Bool)]=[
            ("typed on the Mac","open Notes on my phone",false,false,false),
            ("spoken on the Mac","Open Notes on my phone.",false,false,false),
            ("typed or spoken in Pilot Remote","open Notes on my phone",true,false,false),
            ("Pilot Remote with My iPhone picked","open Notes",true,true,false),
            ("asked while control is already on","hey pilot, on my phone open Notes",false,false,true),
        ]
        for (name,words,fromPhone,picked,alreadyOn) in cases{
            try? files.removeItem(at:log)
            let app=Controller()
            if alreadyOn{app.phoneControl.set(true);try await Task.sleep(for:.seconds(2))}
            let taken=app.routePhone(words,fromPhone:fromPhone,onPhone:picked)
            await settle(app)
            let answers=fromPhone ? app.phone.answered:app.replies.said
            check(taken && reached().count==1 && reached()[0].range(of:"^do open Notes\\.?$",options:[.regularExpression,.caseInsensitive]) != nil && answers.last?.hasPrefix("Did: ")==true,
                  "\(name): \(reached()) answer \(answers.last ?? "none")")
            app.phoneControl.set(false)
        }
        let mac=Controller()
        check(!mac.routePhone("open Notes",fromPhone:false) && !mac.phoneControl.pending,"a plain \"open Notes\" stays on the Mac")
        check(!mac.engineMayHearEarly("open Notes on my phone"),"words naming the phone never start the Mac early")
        check(mac.holdsEarly,"a Pilot that can drive an iPhone opens nothing on unfinished words")
        try? files.removeItem(at:log)
        let picker=Controller()
        check(picker.routePhone("Hey pilot, use my iPhone.",fromPhone:false),"\"use my iPhone\" is taken as a choice")
        try await Task.sleep(for:.seconds(2))
        check(reached().isEmpty && picker.phoneControl.chosen && picker.phoneControl.state.switchedOn,"it turns control on and runs no job")
        check(picker.routePhone("open Notes",fromPhone:false) && !picker.engineMayHearEarly("open Notes"),"a plain ask then goes to the iPhone, not the Mac")
        await settle(picker)
        check(reached().count==1,"and the iPhone got it once: \(reached())")
        check(picker.routePhone("use my Mac",fromPhone:false) && !picker.routePhone("open Notes",fromPhone:false),"\"use my Mac\" comes back")
        _=picker.routePhone("use my phone",fromPhone:false);picker.phoneControl.set(false)
        check(!picker.phoneControl.chosen,"turning control off drops the choice")
        check(PhoneRoute.choice(in:"use my phone number")==nil && PhoneRoute.choice(in:"use my Mac to open Notes")==nil,"longer sentences are not a choice")
        print(failed==0 ? "phone route host passed":"\(failed) failed")
        if failed>0{exit(1)}
    }
}
