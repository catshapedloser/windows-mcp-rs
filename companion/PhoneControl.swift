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
    private(set) var working=false
    private var up:Process?,job:Process?,watch:Timer?
    private var checking=false
    /// Said before control was up: done as soon as it is, unless that takes too long.
    private var waiting:(task:String,by:Date,began:@MainActor()->Void,done:@MainActor(Bool,String)->Void)?

    private var tool:URL{Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/PilotHandsCtl")}
    private var runner:URL?{Bundle.main.url(forResource:"PhoneRunner",withExtension:nil)}
    var installed:Bool{FileManager.default.isExecutableFile(atPath:tool.path) && runner != nil}

    private func take(_ event:PhoneControlState.Event){
        state=state.after(event)
        if !state.switchedOn{watch?.invalidate();watch=nil}
        settle()
    }

    func queue(_ task:String,began:@escaping @MainActor()->Void,done:@escaping @MainActor(Bool,String)->Void){
        waiting=(task,Date().addingTimeInterval(90),began,done)
        set(true)
        settle()
    }
    private func settle(){
        guard let next=waiting else{return}
        switch state{
        case .starting,.locked:return
        case .off,.stopped:waiting=nil;next.done(false,state.line)
        case .on:
            waiting=nil
            guard Date()<next.by else{return next.done(false,"That took too long to start, so I left it. Say it again.")}
            next.began()
            perform(next.task,done:next.done)
        }
    }

    func set(_ on:Bool){on ? start():stop()}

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
        cancelTask()
        let starting=up;up=nil
        starting?.terminate()
        take(.turnedOff)
        // `up` records its runner as soon as it launches, so `down` finds it.
        _=run(["down"])
    }

    /// Stops what the phone is doing, without turning control off.
    func cancelTask(){
        waiting=nil
        let running=job;job=nil;working=false
        running?.terminate()
    }

    func perform(_ task:String,done:@escaping @MainActor(Bool,String)->Void){
        guard case .on=state,!working else{return}
        working=true
        var said=[String](),wrong=""
        let process=run(["do",task]){line in
            if line.hasPrefix("hands: "){wrong=String(line.dropFirst(7))}else{said.append(line)}
        }finished:{ [weak self] process,status in
            guard let self,self.job===process else{return}
            self.job=nil;self.working=false
            let answer=said.joined(separator:" ").trimmingCharacters(in:.whitespacesAndNewlines)
            if status==0,!answer.isEmpty{done(true,answer)}
            else{done(false,wrong.isEmpty ? "That did not work on your iPhone.":PhoneControlState.reason(wrong))}
        }
        job=process
        if process==nil{working=false;done(false,"The iPhone runner could not be started.")}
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
        if run(["status"],finished:{ [weak self] _,status in
            guard let self else{return}
            self.checking=false
            if status != 0,case .on=self.state{self.take(.ended)}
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
    /// "On my phone …" goes to the iPhone. False when the words are for this Mac.
    func routePhone(_ text:String,fromPhone:Bool)->Bool{
        func tell(_ title:String,_ words:String){
            update(title,words)
            if fromPhone{phone.answer(words)}
        }
        switch PhoneRoute.read(text,state:phoneControl.state,busy:phoneControl.working){
        case .mac:return false
        case .turn(let on):
            let was=phoneControl.state.switchedOn
            phoneControl.set(on)
            tell("iPhone",!on ? "Phone control is off.":was ? phoneControl.state.line:
                 phoneControl.state.switchedOn ? "Turning on phone control. Keep your iPhone unlocked.":phoneControl.state.line)
        case .tell(let words):tell("iPhone",words)
        case .start(let task):
            phoneControl.queue(task){[weak self] in self?.update("On your iPhone",task)}done:{ok,words in tell(ok ? "Done on your iPhone":"iPhone",words)}
            if phoneControl.state.switchedOn{
                tell("iPhone",phoneControl.state == .locked ? "Unlock your iPhone and I’ll do it.":"Turning on phone control, then I’ll do it.")
            }
        case .phone(let task):
            update("On your iPhone",task)
            phoneControl.perform(task){ok,words in tell(ok ? "Done on your iPhone":"iPhone",words)}
        }
        return true
    }
    @objc func togglePhoneControl(){phoneControl.set(!phoneControl.state.switchedOn)}
}
