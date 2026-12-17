import AVFoundation

/// Plays the watched computer's sound beside whatever the phone already plays:
/// it mixes, so music is neither stopped nor turned down.
@MainActor final class SoundPlayer{
    private let engine=AVAudioEngine(),node=AVAudioPlayerNode()
    private let format=AVAudioFormat(standardFormatWithSampleRate:Double(ViewSound.rate),channels:1)!
    private var wired=false,queued=0
    func play(_ bytes:Data){
        let samples=ViewSound.unpack(bytes)
        // More than half a second waiting means the link stalled; skip ahead.
        guard !samples.isEmpty,queued<ViewSound.rate/2,start(),
              let buffer=AVAudioPCMBuffer(pcmFormat:format,frameCapacity:AVAudioFrameCount(samples.count)),
              let out=buffer.floatChannelData?[0] else{return}
        buffer.frameLength=AVAudioFrameCount(samples.count)
        samples.withUnsafeBufferPointer{out.update(from:$0.baseAddress!,count:$0.count)}
        queued+=samples.count
        node.scheduleBuffer(buffer){[weak self,count=samples.count] in
            Task{@MainActor in if let self{self.queued=max(0,self.queued-count)}}
        }
    }
    private func start()->Bool{
        if engine.isRunning && node.isPlaying{return true}
        let audio=AVAudioSession.sharedInstance()
        do{
            try audio.setCategory(.playback,options:[.mixWithOthers])
            try audio.setActive(true)
            if !wired{engine.attach(node);engine.connect(node,to:engine.mainMixerNode,format:format);wired=true}
            queued=0
            try engine.start()
        }catch{return false}
        node.play()
        return true
    }
    func stop(){
        guard wired else{return}
        node.stop();engine.stop();queued=0
    }
}
