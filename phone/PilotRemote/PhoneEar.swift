import AVFoundation
import SwiftUI

/// The mic for this phone itself. While Hands controls the phone, what is said here goes out as
/// it is heard, and `hands voice` on the Mac acts on it. It keeps listening behind other apps.
@MainActor final class PhoneEar:ObservableObject{
    enum State:Equatable{ case unused,off,starting,listening }
    @Published private(set) var state=State.unused
    /// The Mac's `hands voice` is there: without it nothing would act on what is said.
    @Published private(set) var heardByMac=false
    /// What the Mac is doing with the words: listening, heard, working, done.
    @Published private(set) var stage="listening"
    private var quiet:Task<Void,Never>?
    private var speech:PilotSpeech?
    private var task:Task<Void,Never>?
    private var take=0

    init(){
        NotificationCenter.default.addObserver(forName:.handsSays,object:nil,queue:.main){[weak self] note in
            let gone=note.userInfo?["phase"] as? String == "gone"
            MainActor.assumeIsolated{
                guard let self else{return}
                if gone{self.stop();self.state = .unused}else if self.state == .unused{self.state = .off}
            }
        }
        NotificationCenter.default.addObserver(forName:.handsVoice,object:nil,queue:.main){[weak self] note in
            let state=note.userInfo?["state"] as? String
            MainActor.assumeIsolated{self?.macHere(state)}
        }
        NotificationCenter.default.addObserver(forName:.handsStop,object:nil,queue:.main){[weak self] _ in
            MainActor.assumeIsolated{self?.stop()}
        }
    }

    private func macHere(_ state:String?){
        if let state,["listening","heard","working","done"].contains(state){stage=state}
        heardByMac=true
        quiet?.cancel()
        quiet=Task{[weak self] in
            try? await Task.sleep(for:.seconds(4))
            guard !Task.isCancelled,let self else{return}
            self.heardByMac=false
            self.stop()
        }
    }

    func toggle(){
        if state == .off{start()}else{stop()}
    }

    private func start(){
        take+=1
        let id=take
        state = .starting
        let speech=PilotSpeech(result:{segment,final,text,_ in
            guard !text.isEmpty else{return}
            NotificationCenter.default.post(name:.handsHeard,object:nil,
                userInfo:["id":Int(segment)+id*1_000_000,"text":String(text.prefix(2000)),"final":final])
        },state:{[weak self] name in
            DispatchQueue.main.async{ [weak self] in
                guard let self,self.take==id,name=="Listening" else{return}
                self.state = .listening
            }
        })
        self.speech=speech
        task=Task{[weak self] in
            do{
                try await VoiceSetup.prepare(live:true){}
                // The floating card plays through the same session, so this mixes with it.
                let session=AVAudioSession.sharedInstance()
                try session.listenBesideOthers()
                try await speech.run(prepared:true)
            }catch{ NSLog("Pilot ear: %@","\(error)") }
            guard let self,self.take==id else{return}
            self.stop()
        }
    }

    func stop(){
        guard state == .starting || state == .listening else{return}
        take+=1
        speech?.stop();speech=nil
        task?.cancel();task=nil
        state = .off
        NotificationCenter.default.post(name:.handsHeard,object:nil,userInfo:["over":true,"stop":true])
    }
}

struct TalkToPhone:View{
    @ObservedObject var ear:PhoneEar
    /// One session: a pause ends a phrase, not the session. Tapping stops it.
    static func words(_ stage:String)->String{
        switch stage{
        case "heard":"Heard. Tap to stop"
        case "working":"Working. Tap to stop"
        case "done":"Done. Still listening, tap to stop"
        default:"Listening. Tap to stop"
        }
    }
    var body:some View{
        if ear.state != .unused && ear.heardByMac{
            let on=ear.state != .off
            Button{ear.toggle()}label:{
                Label(ear.state == .listening ? Self.words(ear.stage):on ? "Starting":"Talk to this phone",
                      systemImage:on ? "waveform":"mic.fill")
                    .font(.headline).padding(.horizontal,20).frame(minHeight:50)
                    .foregroundStyle(Ink.paper).background(on ? Ink.petal:Ink.sky,in:Capsule())
            }.accessibilityIdentifier("pilot.talkphone")
        }
    }
}

extension AVAudioSession {
    /// Every way Pilot listens. The owner's music keeps playing at its own level, and Bluetooth
    /// headphones stay on their listening profile: the phone's own microphone does the hearing.
    /// Measurement mode and the call profile would both change how that music sounds.
    func listenBesideOthers() throws {
        try setCategory(.playAndRecord, mode: .default, options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP])
        try setActive(true)
    }
}
