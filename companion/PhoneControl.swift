import AppKit

/// Owns "Control my iPhone": the one `PhoneControlState` on this Mac, and the
/// bundled runner behind it. The pill, the menu and Settings only read it.
///
/// The app carries `hands` as PilotHandsCtl and a runner already built and
/// signed for the owner's iPhone in Resources/PhoneRunner, so nothing is built
/// here and no terminal is needed.
@MainActor final class PhoneControl{
    private(set) var state=PhoneControlState.off{didSet{if state != oldValue{changed?()}}}
    var changed:(()->Void)?
    private var up:Process?,job:Process?,watch:Timer?
    private var checking=false
    /// "Use my iPhone": everything asked on this Mac goes there until "use my
    /// Mac", or until phone control goes off.
    var chosen=false
    /// The linked Macs, and the one of them that can reach the iPhone this one cannot.
    var linked:()->[(name:String,ssh:String)]={[]}
    private(set) var via:String?
    // Settings has two lines for this, so naming the other Mac replaces the advice.
    var summary:String{via.map{"This Mac can’t reach your iPhone. \($0) can: turn it on there."} ?? state.line}
    /// Whoever is waiting to hear how turning control on came out.
    private var waiting:((PhoneControlState)->Void)?
    private struct Ask{
        let task:String
        let began:@MainActor()->Void,done:@MainActor(Bool,String)->Void
    }
    /// The one running job and the one behind it, including asks made before control was up.
    private var line=PhoneLine<Ask>()
    var working:Bool{line.running}
    /// Something was asked of the phone and is not finished.
    var pending:Bool{line.running || line.next != nil}

    private var tool:URL{Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/PilotHandsCtl")}
    private var runner:URL?{Bundle.main.url(forResource:"PhoneRunner",withExtension:nil)}
    var installed:Bool{FileManager.default.isExecutableFile(atPath:tool.path) && runner != nil}

    private func take(_ event:PhoneControlState.Event){
        state=state.after(event)
        if state == .stopped(PhoneControlState.unreachable){findOtherMac()}else{via=nil}
        if state != .starting && state != .locked,let tell=waiting{waiting=nil;tell(state)}
        if !state.switchedOn{chosen=false}
        if !state.switchedOn{watch?.invalidate();watch=nil}
        settle()
    }

    /// Does this as soon as control is up and the phone is free. A newer ask
    /// takes the place of one still waiting, and that one is told.
    func ask(_ task:String,began:@escaping @MainActor()->Void,done:@escaping @MainActor(Bool,String)->Void){
        line.ask(Ask(task:task,began:began,done:done),at:Date())?.done(false,"Dropped for your newer ask.")
        set(true)
        settle()
    }
    private func settle(){
        switch state{
        case .starting,.locked:return
        case .off,.stopped:
            if !line.running{line.clear()?.done(false,state.line)}
        case .on:
            switch line.take(at:Date()){
            case .none:break
            case .stale(let ask):ask.done(false,"That waited too long, so I left it. Say it again.")
            case .run(let ask):
                ask.began()
                perform(ask.task){[weak self] ok,words in
                    ask.done(ok,words)
                    self?.line.finished();self?.settle()
                }
            }
        }
    }

    /// Asks each linked Mac, over the SSH link already set up, whether it sees the iPhone.
    private func findOtherMac(){
        let remote="p=$(cat \"$HOME/Library/Application Support/CircuitPaw Pilot/engine-path\" 2>/dev/null); "
            + "t=\"$(dirname \"$p\")/PilotHandsCtl\"; [ -x \"$t\" ] || t=\"$HOME/Applications/CircuitPaw Pilot.app/Contents/MacOS/PilotHandsCtl\"; \"$t\" reach"
        for mac in linked(){
            let process=Process(),pipe=Pipe()
            process.executableURL=URL(fileURLWithPath:"/usr/bin/ssh")
            process.arguments=["-T","-o","BatchMode=yes","-o","StrictHostKeyChecking=yes","-o","ConnectTimeout=6",mac.ssh,remote]
            process.standardOutput=pipe;process.standardError=FileHandle.nullDevice;process.standardInput=FileHandle.nullDevice
            process.terminationHandler={ [weak self] _ in
                // An older helper prints its help here, so only its own words count.
                let said=String(decoding:pipe.fileHandleForReading.readDataToEndOfFile(),as:UTF8.self)
                guard said.hasPrefix("reachable: ") else{return}
                DispatchQueue.main.async{MainActor.assumeIsolated{
                    guard let self,self.state == .stopped(PhoneControlState.unreachable),self.via==nil else{return}
                    self.via=mac.name;self.changed?()
                }}
            }
            try? process.run()
        }
    }
    func set(_ on:Bool){on ? start():stop()}

    /// "My Mac" or "My iPhone" picked on this Mac: one choice, nothing else to do.
    func choose(_ phone:Bool){
        set(phone)
        chosen=phone && state.switchedOn
        changed?()
    }

    /// Calls back once control is up or has failed, so nothing says "turning on" for good.
    func settled(_ then:@escaping (PhoneControlState)->Void){
        if state != .starting && state != .locked{return then(state)}
        waiting=then
    }

    private func start(){
        guard !state.switchedOn else{return}
        take(.turnedOn)
        guard installed,let runner else{return take(.failed("This copy of Pilot was built without the iPhone runner."))}
        // The test plan is edited where it lies, which the signed app does not allow.
        let copy=PilotWire.directory.appendingPathComponent("phone-runner",isDirectory:true)
        do{
            try? FileManager.default.removeItem(at:copy)
            try FileManager.default.copyItem(at:runner,to:copy)
        }catch{return take(.failed("The iPhone runner could not be unpacked."))}
        guard let plan=(try? FileManager.default.contentsOfDirectory(at:copy,includingPropertiesForKeys:nil))?
            .first(where:{$0.pathExtension=="xctestrun"}) else{return take(.failed("The iPhone runner is incomplete."))}
        let process=run(["up","--one-app","--port","8791","--prebuilt",plan.path]){ [weak self] line in
            guard let self,let event=PhoneControlState.event(said:line) else{return}
            self.take(event)
            if case .on=self.state{self.follow()}
        }finished:{ [weak self] process,status in
            guard let self,self.up===process else{return}
            self.up=nil
            if status != 0{self.take(.ended)}
        }
        up=process
        if process==nil{take(.failed("The iPhone runner could not be started."))}
    }

    func stop(){
        guard state.switchedOn || up != nil else{return take(.turnedOff)}
        line.clear()?.done(false,"Phone control is off, so I did not do that.")
        cancelTask()
        let starting=up;up=nil
        starting?.terminate()
        take(.turnedOff)
        // `up` records its runner as soon as it launches, so `down` finds it.
        _=run(["down"])
    }

    /// Stops what the phone is doing, without turning control off.
    func cancelTask(){
        line.clear()
        let running=job;job=nil
        running?.terminate()
    }

    private func perform(_ task:String,done:@escaping @MainActor(Bool,String)->Void){
        var said=[String](),wrong=""
        let process=run(["do",task]){line in
            if line.hasPrefix("hands: "){wrong=String(line.dropFirst(7))}else{said.append(line)}
        }finished:{ [weak self] process,status in
            guard let self,self.job===process else{return}
            self.job=nil
            let answer=said.joined(separator:" ").trimmingCharacters(in:.whitespacesAndNewlines)
            if status==0,!answer.isEmpty{done(true,answer)}
            else{done(false,wrong.isEmpty ? "That did not work on your iPhone.":PhoneControlState.reason(wrong))}
        }
        job=process
        if process==nil{done(false,"The iPhone runner could not be started.")}
    }

    private func follow(){
        guard watch==nil else{return}
        watch=Timer.scheduledTimer(withTimeInterval:8,repeats:true){ [weak self] _ in
            MainActor.assumeIsolated{self?.check()}
        }
    }
    private func check(){
        guard !checking,!working,case .on=state else{return}
        checking=true
        var why=""
        if run(["status"],line:{if $0.hasPrefix("hands: "){why=String($0.dropFirst(7))}},finished:{ [weak self] _,status in
            guard let self else{return}
            self.checking=false
            if status != 0,case .on=self.state{self.take(why.isEmpty ? .ended:.failed(PhoneControlState.reason(why)))}
        })==nil{checking=false}
    }

    /// Runs the bundled tool, handing over what it prints a line at a time.
    private func run(_ arguments:[String],line:(@MainActor(String)->Void)?=nil,
                     finished:(@MainActor(Process,Int32)->Void)?=nil)->Process?{
        let process=Process(),pipe=Pipe()
        process.executableURL=tool
        process.arguments=arguments
        process.standardOutput=pipe;process.standardError=pipe
        process.standardInput=FileHandle.nullDevice
        do{try process.run()}catch{return nil}
        // One reader to the end, so the last line arrives before the exit status.
        DispatchQueue.global(qos:.utility).async{
            var rest=Data()
            let deliver={(bytes:Data) in
                let text=String(decoding:bytes,as:UTF8.self)
                DispatchQueue.main.async{MainActor.assumeIsolated{line?(text)}}
            }
            while true{
                let chunk=pipe.fileHandleForReading.availableData
                if chunk.isEmpty{break}
                rest.append(chunk)
                while let end=rest.firstIndex(of:10){
                    deliver(rest.subdata(in:rest.startIndex..<end))
                    rest.removeSubrange(rest.startIndex...end)
                }
            }
            if !rest.isEmpty{deliver(rest)}
            process.waitUntilExit()
            let status=process.terminationStatus
            DispatchQueue.main.async{MainActor.assumeIsolated{finished?(process,status)}}
        }
        return process
    }
}

@MainActor extension Controller{
    /// Whether words still being spoken may reach the engine, which starts on
    /// them early. Never when they may be meant for the phone.
    func engineMayHearEarly(_ text:String,onPhone:Bool=false)->Bool{
        !onPhone && !phoneControl.chosen && !phoneControl.state.switchedOn && PhoneRoute.task(in:text)==nil
    }
    /// "Open Notes on my phone" says which device last. Where this Pilot can
    /// drive an iPhone, the engine only warms up until the sentence is whole.
    var holdsEarly:Bool{phoneControl.installed}
    /// "On my phone …", or anything asked with My iPhone picked, goes to the
    /// iPhone. False when the words are for this Mac. Every finished request
    /// passes here, typed or spoken, from this Mac or from Pilot Remote.
    func routePhone(_ text:String,fromPhone:Bool,onPhone:Bool=false)->Bool{
        let route=PhoneRoute.read(text,state:phoneControl.state,busy:phoneControl.pending,picked:onPhone || (!fromPhone && phoneControl.chosen))
        if route == .mac{return false}
        // The answer belongs to this question, even if another is asked meanwhile.
        let wire=fromPhone ? phone.askedWire:nil
        func answer(_ title:String,_ words:String){
            update(title,words)
            if fromPhone{phone.answer(words,wire:wire)}
            else{replies.present(self,title:title,text:words,final:true)}
        }
        func ask(_ task:String){
            let busy=phoneControl.working
            phoneControl.ask(task){[weak self] in self?.update("On your iPhone",task)}
                done:{ok,words in answer(ok ? "Done on your iPhone":"iPhone",words)}
            switch phoneControl.state{
            case .on:if busy{update("Queued next","After what I’m doing on your iPhone.")}
            case .starting:update("Starting phone control","Then I’ll do it. Keep your iPhone unlocked.")
            case .locked:update("Unlock your iPhone","Then I’ll do it.")
            case .off,.stopped:break
            }
        }
        switch route{
        case .mac:break
        case .choose(let onto):
            // Pilot Remote keeps its own pick.
            if onto{phoneControl.set(true)}
            phoneControl.chosen=onto && !fromPhone && phoneControl.state.switchedOn
            answer("iPhone",!onto ? "Back to this Mac.":!phoneControl.state.switchedOn ? phoneControl.state.line:
                 fromPhone ? "Asks now go to your iPhone.":"Asks now go to your iPhone. Say “use my Mac” to come back.")
        case .turn(let on):
            let was=phoneControl.state.switchedOn
            phoneControl.set(on)
            if !on{answer("iPhone","Phone control is off.")}
            else if was{answer("iPhone",phoneControl.state.line)}
            else{
                update("iPhone","Turning on phone control. Keep your iPhone unlocked.")
                phoneControl.settled{answer("iPhone",$0.line)}
            }
        case .cancel:
            phoneControl.cancelTask()
            // A bare "stop" or "never mind" still has to reach this Mac's work too.
            if !onPhone && PhoneRoute.task(in:text)==nil{update("iPhone","Dropped what was asked of your iPhone.");return false}
            answer("iPhone","Dropped what was asked of your iPhone.")
        case .tell(let words):answer("iPhone",words)
        case .start(let task),.phone(let task):ask(task)
        }
        return true
    }
    @objc func togglePhoneControl(){phoneControl.set(!phoneControl.state.switchedOn)}
    @objc func askMyMac(){phoneControl.choose(false)}
    @objc func askMyPhone(){phoneControl.choose(true)}
}
