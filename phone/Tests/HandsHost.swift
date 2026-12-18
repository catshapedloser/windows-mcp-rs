// End to end check for phone gestures. It runs the shipping link, screen stream
// and input code against a Simulator, without the Pilot app around them, so no
// saved pairing is read or changed. Not part of any app build.
//
//   clang -O2 -fobjc-arc -c native/direct_capture.m -o /tmp/direct_capture.o
//   swiftc -parse-as-library phone/Shared/*.swift phone/Mac/*.swift phone/Tests/HandsHost.swift /tmp/direct_capture.o -o /tmp/handshost
//   /tmp/handshost "$(xcrun simctl get_app_container booted app.circuitpaw.PilotRemote data)/Library/Caches"
//
// Then type the printed number under "Enter device code". The shell that runs it
// needs Screen Recording and Accessibility.
//
// With the macOS firewall on, this unsigned host is blocked on the mesh address.
// Stay on loopback instead: add -D PILOT_REMOTE_PROOF to the swiftc line, build
// the Simulator app with OTHER_SWIFT_FLAGS='$(inherited) -D PILOT_REMOTE_PROOF',
// and run the host with PILOT_LOOPBACK=1.
import AppKit
import Foundation

@main struct HandsHost{
    static func main(){
        guard CommandLine.arguments.count==2 else{print("usage: handshost <app caches folder>");exit(64)}
        let app=NSApplication.shared
        app.setActivationPolicy(.prohibited)
        Task{@MainActor in await Bench.shared.run(inbox:CommandLine.arguments[1])}
        app.run()
    }
}

@MainActor final class Bench{
    static let shared=Bench()
    private let host=PhoneHost()
    private let control=RemoteInput()
    private var stream:MacStream?
    private var said="Gesture test"
    private let drawn=ProcessInfo.processInfo.environment["PILOT_FAKE_SCREEN"]=="1" ? DrawnDesktop():nil
    private var zoomed=false
    private var asked=[String]()
    private var ticket:UUID?
    private var viewing=false
    private let conversation=UUID()

    private func log(_ line:String){
        print(String(format:"%.2f",ProcessInfo.processInfo.systemUptime),line);fflush(stdout)
    }
    func run(inbox:String)async{
        host.changed={[weak self] phase in
            self?.log("phase \(phase)")
            // PILOT_PHONE_CONTROL=off (or on, locked, cable...) sends only that, with no screen capture.
            if phase == .joined,ProcessInfo.processInfo.environment["PILOT_PHONE_CONTROL"]==nil{Task{@MainActor in await self?.share()}}
            if phase == .reconnect{self?.control.clear();self?.stream?.end();self?.stream=nil}
        }
        host.receive={[weak self] kind,body in self?.got(kind,body)}
        host.begin(name:"Gesture test",pairing:.scan)
        for _ in 0..<100 where host.offer==nil{try? await Task.sleep(for:.milliseconds(100))}
        guard let card=host.offer else{log("no invitation: \(host.phase)");exit(2)}
        do{
            try JSONEncoder().encode([card]).write(to:URL(fileURLWithPath:inbox)
                .appendingPathComponent("PilotDevice"+card.number+".pilot"),options:.atomic)
        }catch{log("could not leave the card: \(error.localizedDescription)");exit(3)}
        log("number \(card.displayNumber)")
        for _ in 0..<900{
            try? await Task.sleep(for:.seconds(1))
            publish()
        }
        control.clear();host.end();exit(0)
    }
    private func share()async{
        guard stream==nil,let deliver=host.frames() else{return}
        do{
            let next=try await MacStream.prepare(.display(CGMainDisplayID()),detail:.responsive,deliver:deliver){[weak self] why in
                Task{@MainActor in self?.log("stream stopped: \(why)")}
            }
            stream=next;publish()
            try await next.begin()
            publish();log("streaming \(next.quality)")
        }catch{log("stream failed: \(error)")}
    }
    private func publish(){
        guard host.linked else{return}
        if let drawn,let frames=host.frames(){
            drawn.start(frames:frames,sound:host.sounds())
            var status=RemoteStatus(device:"Stand-in Mac",state:"Connected",activity:"Ready",note:said,
                prompt:"",reply:"",canSave:false,canShorten:false,tasksOnly:!viewing,model:"",
                canDirect:true,canControl:viewing,aspect:1.6,quality:"Stand-in",media:viewing,agents:[],models:[])
            status.viewState=viewing ? .live:.control;status.pairing = .saved
            // Each ask is answered at once, so history has something in it.
            status.conversation=conversation;status.turn=asked.count
            if let last=asked.last{status.prompt=last;status.completed=RemoteAnswer(id:asked.count,question:last,text:"Done.",result:.applied,ticket:ticket)}
            status.numbered=true;status.ticket=ticket
            status.screen="Built-in Display";status.zoomed=zoomed ? true:nil
            status.phoneControl=ProcessInfo.processInfo.environment["PILOT_PHONE_CONTROL"];status.phoneTarget=true
            host.publish(status);return
        }
        if let control=ProcessInfo.processInfo.environment["PILOT_PHONE_CONTROL"]{
            var status=RemoteStatus(device:"Stand-in Mac",state:"Connected",activity:"Ready",note:said,
                prompt:"",reply:"",canSave:false,canShorten:false,tasksOnly:true,model:"",
                canDirect:true,canControl:false,aspect:1.6,quality:"Stand-in",media:false,agents:[],models:[])
            status.phoneControl=control;status.phoneTarget=true
            // With the screen view closed an ask is answered too, as a Mac does.
            status.conversation=conversation;status.turn=asked.count
            if let last=asked.last{status.prompt=last;status.completed=RemoteAnswer(id:asked.count,question:last,text:"Done.",result:.applied,ticket:ticket)}
            status.numbered=true;status.ticket=ticket
            host.publish(status);return
        }
        guard let stream else{return}
        var status=RemoteStatus(device:"Gesture test",state:"Connected",activity:"Gesture test",note:said,
            prompt:"",reply:"",canSave:false,canShorten:false,tasksOnly:false,model:"",
            canDirect:false,canControl:true,aspect:stream.aspect,quality:stream.quality,media:true,
            agents:[],models:[])
        status.hands=true
        host.publish(status)
    }
    private func got(_ kind:LinkPacket,_ body:Data){
        if let drawn{
            if kind == .credit,(8...9).contains(body.count),let n=body.pilotRead(UInt64.self,0){drawn.confirm(n,submitted:body.count==8 || body.last==1);return}
            if kind == .refresh{drawn.refresh();return}
            if kind == .view,let op=body.first.flatMap(RemoteViewRequest.init(rawValue:)){
                if op == .soundOn || op == .soundOff{drawn.sounding=op == .soundOn}
                if op == .whole{zoomed=false;publish()}
                if op == .start || op == .finish{viewing=op == .start;drawn.refresh();publish()}
                log("view \(op)");return
            }
        }
        switch kind{
        case .credit:
            if (8...9).contains(body.count),let n=body.pilotRead(UInt64.self,0){
                stream?.confirm(n,submitted:body.count==8 || body.last==1)
            }
        case .refresh:stream?.refresh()
        case .point:
            guard let stream,let spot=try? JSONDecoder().decode(RemotePoint.self,from:body) else{return}
            let reply=control.point(spot,in:stream)
            log("point \(spot.act?.rawValue ?? "tap") \(String(format:"%.3f %.3f",spot.x,spot.y)) count \(spot.count): \(reply ?? "held")")
            if let reply{said=reply;stream.inputChanged();publish()}
        case .scroll:
            guard let stream,let distance=try? JSONDecoder().decode(Int.self,from:body) else{return}
            if control.scroll(distance,in:stream){stream.inputChanged();log("scroll \(distance)")}
        case .request,.instruction:
            let numbered=kind == .instruction ? try? JSONDecoder().decode(RemoteInstruction.self,from:body):nil
            ticket=numbered?.ticket
            let words=numbered?.text ?? String(data:body,encoding:.utf8) ?? ""
            log("request: \(words) -> \(PhoneRoute.read(words,state:.off,busy:false))")
            asked.append(words);publish()
        default:log("packet \(kind)")
        }
    }
}
