import Foundation
import Speech
import AVFoundation

enum SpeechIssue: Error, LocalizedError {
    case unavailable, format, permission, interrupted, unfinished, tooLong
    var errorDescription:String?{
        switch self {
        case .unavailable: return "English speech model unavailable"
        case .format: return "Audio format unavailable"
        case .permission: return "Microphone access needed"
        case .interrupted: return "I missed part of that. Please repeat the last instruction."
        case .unfinished: return "I couldn’t confirm the last words. Please say that again."
        case .tooLong: return "That instruction was too long. Please split it into two."
        }
    }
    var needsSetup:Bool{
        switch self {
        case .unavailable,.permission: return true
        default: return false
        }
    }
}

/// One check for phone and Mac. A signed file test never asks for a microphone
/// or downloads anything. Live setup runs only when the user requests voice.
enum VoiceSetup {
    enum Readiness:Equatable { case ready,download,unavailable }
    static let locale=Locale(identifier:"en-US")
    static func recognizer()->SpeechTranscriber{
        SpeechTranscriber(locale:locale,transcriptionOptions:[],reportingOptions:[.volatileResults,.fastResults],attributeOptions:[])
    }
    static func readiness() async -> Readiness{
        guard SpeechTranscriber.isAvailable else{return .unavailable}
        if await SpeechTranscriber.installedLocales.contains(where:{$0.identifier.replacingOccurrences(of:"_",with:"-")=="en-US"}){return .ready}
        let status=await AssetInventory.status(forModules:[recognizer()])
        switch status{
        case .installed:return .ready
        case .supported,.downloading:return .download
        default:return .unavailable
        }
    }
    static func prepare(live:Bool,installing:@Sendable () async ->Void)async throws{
        try Task.checkCancellation()
        if live{
            guard await AVCaptureDevice.requestAccess(for:.audio) else{throw SpeechIssue.permission}
            try Task.checkCancellation()
        }
        switch await readiness(){
        case .ready:break
        case .download where live:
            await installing()
            try Task.checkCancellation()
            if let request=try await AssetInventory.assetInstallationRequest(supporting:[recognizer()]){
                try await request.downloadAndInstall()
            }
            guard await readiness() == .ready else{throw SpeechIssue.unavailable}
        default:throw SpeechIssue.unavailable
        }
        try Task.checkCancellation()
    }
}

/// The realtime tap only copies its transient PCM block. Conversion and
/// recognition use a bounded queue outside the audio callback.
private final class PCMFeed: @unchecked Sendable {
    typealias Blocks=AsyncThrowingStream<AVAudioPCMBuffer,Error>
    let samples:Blocks
    let writer:Blocks.Continuation
    init(){(samples,writer)=Blocks.makeStream(bufferingPolicy:.bufferingOldest(96))}
    func copy(_ b:AVAudioPCMBuffer){
        guard b.frameLength>0 else{return}
        guard let c=AVAudioPCMBuffer(pcmFormat:b.format,frameCapacity:b.frameLength) else{
            writer.finish(throwing:SpeechIssue.interrupted);return
        }
        c.frameLength=b.frameLength
        let source=UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating:b.audioBufferList))
        let dest=UnsafeMutableAudioBufferListPointer(c.mutableAudioBufferList)
        guard source.count==dest.count else{writer.finish(throwing:SpeechIssue.interrupted);return}
        for i in 0..<source.count {
            guard let a=source[i].mData,let o=dest[i].mData,source[i].mDataByteSize<=dest[i].mDataByteSize else{
                writer.finish(throwing:SpeechIssue.interrupted);return
            }
            memcpy(o,a,Int(source[i].mDataByteSize))
        }
        if case .dropped=writer.yield(c) {writer.finish(throwing:SpeechIssue.interrupted)}
    }
}

/// One logical command may include multiple stable recognizer segments.
/// Keep the exact words for each completed segment. Only the newest
/// hypothesis can change. The audio endpoint owns the final dispatch.
struct SpeechTurn {
    private(set) var text=""
    private(set) var end=0.0
    private var committed=""
    private var through=0.0
    // Final segments are immutable. A volatile range may move in either
    // direction many times. Never treat a repetition as a new segment
    // just because the string is equal (e.g. "very very").
    mutating func receive(_ words:String,stable:Bool,from:Double,to:Double)throws->String?{
        guard from.isFinite,to.isFinite,to>=from else{throw SpeechIssue.interrupted}
        var line=words.trimmingCharacters(in:.whitespacesAndNewlines)
        if !committed.isEmpty {
            if to<=through+0.0001{return nil}
            // A hypothesis that reaches back into confirmed words keeps only what is new.
            if from+0.0001<through{line=Self.after(committed,in:line)}
        }
        if line.isEmpty{return nil}
        let value=committed.isEmpty ? line:committed+" "+line
        guard value.utf8.count<3900 else{throw SpeechIssue.tooLong}
        end=to
        if stable{committed=value;through=to}
        guard value != text else{return nil}
        text=value
        return text
    }
    /// The best words heard. A recognizer that never confirmed them must not cost the mic.
    func confirmed()->String?{text.isEmpty ? nil:text}
    /// `line` without the leading words that already end `done`.
    private static func after(_ done:String,in line:String)->String{
        func key(_ w:Substring)->String{w.lowercased().filter{$0.isLetter || $0.isNumber}}
        let said=done.split(separator:" ").map(key),next=line.split(separator:" ")
        var shared=min(said.count,next.count)
        while shared>0 && Array(said.suffix(shared)) != next.prefix(shared).map(key){shared-=1}
        return next.dropFirst(shared).joined(separator:" ")
    }
}

/// The recognizer can finalize before the speaker has finished a clause.
/// Only join confirmed segments within the same microphone session. The
/// display still receives every hypothesis, including unfinished phrases.
final class SpeechSequence: @unchecked Sendable {
    struct Segment:Sendable {
        let id:UInt64
        let words:String
        let end:Double
    }
    private enum State {
        case ready
        case paused(Segment)
        case joining(Segment)
    }
    private static let links:Set<Substring>=["and","or","then","the","a","an","if","when","than","to","from","of","before","after","at","for","into","in","on","with","between","by","as","that","which","who","whose","because","about","i","we","he","she","they","saying","says","named","called","is","are","was","were","can","will","would","could","should","actually","also"]
    static func incomplete(_ words:String)->Bool{
        let original=words.split(whereSeparator:{!$0.isLetter && !$0.isNumber})
        guard let last=original.last else{return false}
        // A preposition can end a question. In a short imperative "that"
        // is often the selected item, not the start of a relative clause.
        // Recognition can punctuate an unfinished question at a breath.
        // “Can you find a?” is still waiting for its object. Preserve a
        // literal dictated letter (“type A”) and standalone questions.
        let article=last.lowercased()
        if original.count>=3,["a","an","the"].contains(article),last != "A" {return true}
        if words.trimmingCharacters(in:.whitespacesAndNewlines).last=="?" {return false}
        if last.lowercased()=="that", original.count==2,
           !["says","saying","write","remember","ensure","check","confirm","verify","explain","say","note"].contains(original[0].lowercased()) {return false}
        if links.contains(Substring(last.lowercased())){return true}
        let ending=original.suffix(2).joined(separator:" ").lowercased()
        if ["tell me","show me","give me","find me","make me","write down","looking for"].contains(ending){return true}
        // Abbreviated application names are often followed by a
        // conjunction. An early, reversible launch may already be in flight.
        return original.count<=3 && ["open","launch","start"].contains(original.first?.lowercased() ?? "")
            && last.count<=4 && last.allSatisfy(\.isUppercase)
    }
    /// Nobody ends a request on these, so a pause after one is her thinking.
    private static let trailing:Set<Substring>=["and","or","but","so","because","then","um","uh","to","the","a","an","of","can","could","would","should","will"]
    private let lock=NSLock()
    private var state=State.ready
    private var latest=""
    /// Seconds of quiet after which an unfinished phrase is sent anyway.
    var patience:Double{
        let last=heard.split(whereSeparator:{!$0.isLetter}).last.map{Substring($0.lowercased())}
        return last.map(Self.trailing.contains)==true ? 2.4:0.95
    }
    /// The words still waiting for their end.
    var heard:String{lock.lock();defer{lock.unlock()};return latest}
    private let result:PilotSpeech.Message
    init(_ result:@escaping PilotSpeech.Message){self.result=result}
    func deliver(_ item:Segment,final:Bool)throws {
        lock.lock();defer{lock.unlock()}
        // A standalone stop or pause from the next breath belongs to the
        // transport, not to the sentence we were waiting to finish.
        if case .ready=state {} else {
            let command=item.words.lowercased().split(whereSeparator:{!$0.isLetter}).joined(separator:" ")
            if ["stop","cancel","stop now","please stop","stop please","stop everything","hold it","wait stop","pause","pause please","pause that","hold on"].contains(command){
                state = .ready
            }
        }
        var value=item
        switch state {
        case .ready:break
        case .paused(let start),.joining(let start):
            let prefix=start.words.last.map({".?".contains($0)}) == true ? String(start.words.dropLast()):start.words
            let words=prefix+" "+item.words
            guard words.utf8.count<3900 else{throw SpeechIssue.tooLong}
            value=Segment(id:start.id,words:words,end:item.end)
            state = .joining(start)
        }
        latest=value.words
        if final {
            if Self.incomplete(value.words) {
                state = .paused(value)
                return
            }
            state = .ready
            latest=""
        }
        result(value.id,final,value.words,value.end)
    }
    func finishPause(){
        lock.lock();defer{lock.unlock()}
        if case .paused(let segment)=state{
            state = .ready
            latest=""
            result(segment.id,true,segment.words,segment.end)
        }
    }
}

/// Music, a fan or other talk can keep a room from ever going quiet. When the
/// words themselves stop changing, the phrase is over. Times are audio time.
struct Settle {
    private var words="",since=0.0,done=false
    mutating func over(_ heard:String,at now:Double)->Bool{
        if heard != words{words=heard;since=now;done=false;return false}
        guard !done,let last=words.last else{return false}
        let wait=SpeechSequence.incomplete(words) ? 3.0 : ".?!".contains(last) ? 1.3 : 1.8
        done=now-since>=wait
        return done
    }
}

/// Audio-clock endpoints. No timers, source timestamps or
/// retained audio. Reset only on a voiced to quiet transition. Adapt the
/// floor slowly to continuous noise and quickly when the room grows quieter.
private struct PhraseBoundary {
    var floor:Float=0.0007
    var voiced=0.0,quiet=0.0
    var active=false
    mutating func settled(){active=false;voiced=0}
    mutating func process(_ b:AVAudioPCMBuffer)->Bool {
        guard let p=b.floatChannelData?[0],b.frameLength>0 else{return false}
        var energy:Float=0
        for i in stride(from:0,to:Int(b.frameLength),by:4){energy+=p[i]*p[i]}
        let rms=sqrt(energy*4/Float(b.frameLength))
        let duration=Double(b.frameLength)/b.format.sampleRate
        let threshold=min(0.04,max(0.0038,3.2*floor))
        if rms<threshold{floor += (rms-floor)*(rms<floor ? 0.12 : 0.018)}
        if rms>threshold{
            voiced+=duration; quiet=0
            if voiced>=0.08{active=true}
        } else{
            quiet+=duration
            if quiet>=0.10 {voiced=0}
            // A natural comma can span 200 to 300 ms. Reversible actions
            // still start from partial results as speech comes in.
            if active && quiet>=0.42 {active=false;return true}
        }
        return false
    }
}

final class PilotSpeech: @unchecked Sendable {
    typealias Message = @Sendable (UInt64, Bool, String, Double) -> Void
    private let result: Message
    private let level: @Sendable (Float)->Void
    private let state: @Sendable (String)->Void
    private let mic=AVAudioEngine()
    private let feed=PCMFeed()
    private var tap=false
    private let lock=NSLock()
    private var done=false
    init(result:@escaping Message, level:@escaping @Sendable(Float)->Void = {_ in}, state:@escaping @Sendable(String)->Void = {_ in}) {
        self.result=result; self.level=level; self.state=state
    }
    func stop(){
        lock.lock();defer{lock.unlock()}
        done=true; feed.writer.finish()
        if tap {mic.inputNode.removeTap(onBus:0);tap=false;mic.stop()}
    }
    private func startCapture() throws {
        lock.lock();defer{lock.unlock()}
        if done {throw CancellationError()}
        let f=mic.inputNode.outputFormat(forBus:0)
        guard f.channelCount>0 && f.sampleRate>0 else{throw SpeechIssue.format}
        let q=feed
        mic.inputNode.installTap(onBus:0,bufferSize:1024,format:f){pcm,_ in q.copy(pcm)}
        tap=true
        try mic.start()
    }
    private func convert(_ pcm:AVAudioPCMBuffer,using converter:AVAudioConverter,into target:AVAudioFormat)throws->AVAudioPCMBuffer{
        let cap=AVAudioFrameCount(ceil(Double(pcm.frameLength)*target.sampleRate/pcm.format.sampleRate))+64
        guard let converted=AVAudioPCMBuffer(pcmFormat:target,frameCapacity:cap) else{throw SpeechIssue.format}
        var failure:NSError?
        var used=false
        let status=converter.convert(to:converted,error:&failure){_,state in
            if used {state.pointee = .noDataNow;return nil}
            used=true;state.pointee = .haveData;return pcm
        }
        guard status != .error else{throw failure ?? SpeechIssue.format}
        return converted
    }
    /// File replay follows the same converter, stream, recognizer and socket as
    /// the microphone. Pace at the source clock, never feed an entire file in one burst.
    func run(file:URL?=nil,prepared:Bool=false) async throws {
        defer {stop()}
        if !prepared{
            try await VoiceSetup.prepare(live:file == nil){[state] in state("Getting English speech")}
        }
        try Task.checkCancellation()
        func makeRecognizer()->SpeechTranscriber{VoiceSetup.recognizer()}
        let source=try file.map {try AVAudioFile(forReading:$0)}
        let inputFormat=source?.processingFormat ?? mic.inputNode.outputFormat(forBus:0)
        // Capture as soon as access is granted. Initialization of the
        // analyzer must not throw away the user's first syllables.
        if source==nil {try startCapture();state("Listening")}
        let first=makeRecognizer()
        guard let fmt=await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith:[first]),
              let converter=AVAudioConverter(from:inputFormat,to:fmt) else {throw SpeechIssue.format}
        let sequence=SpeechSequence(result)
        typealias Phrase=(engine:SpeechAnalyzer,feed:AsyncStream<AnalyzerInput>.Continuation,read:Task<Void,Error>)
        func open(_ transcriber:SpeechTranscriber,offset:Double) async throws -> Phrase {
            let options=SpeechAnalyzer.Options(priority:.userInitiated,modelRetention:.lingering)
            let analyzer=SpeechAnalyzer(modules:[transcriber],options:options)
            let context=AnalysisContext()
            context.contextualStrings[.general]=["Hey Pilot","OK Pilot","Hi Pilot","CircuitPaw Pilot","Tailscale","Microsoft Excel","Open Excel","pixel art","spreadsheet","Google Drive","unsent reply","Save draft","temporary files","free space","ChatGPT","Codex","Claude","Gemini"]
            try? await analyzer.setContext(context)
            try await analyzer.prepareToAnalyze(in:fmt)
            try Task.checkCancellation()
            let (stream,writer)=AsyncStream<AnalyzerInput>.makeStream(bufferingPolicy:.bufferingOldest(96))
            try await analyzer.start(inputSequence:stream)
            let consume=Task {
                let id=DispatchTime.now().uptimeNanoseconds
                var turn=SpeechTurn()
                for try await r in transcriber.results {
                    try Task.checkCancellation()
                    if let text=try turn.receive(String(r.text.characters),stable:r.isFinal,
                        from:offset+CMTimeGetSeconds(r.range.start),to:offset+CMTimeGetSeconds(r.range.end)){
                        try sequence.deliver(.init(id:id,words:text,end:turn.end),final:false)
                    }
                }
                try Task.checkCancellation()
                if let text=turn.confirmed(){try sequence.deliver(.init(id:id,words:text,end:turn.end),final:true)}
            }
            return (analyzer,writer,consume)
        }
        func finish(_ session:Phrase) async throws{
            session.feed.finish()
            try await session.engine.finalizeAndFinishThroughEndOfInput()
            try await session.read.value
        }
        var session=try await open(first,offset:0)
        defer {session.feed.finish();session.read.cancel()}
        var boundary=PhraseBoundary()
        var settle=Settle()
        var samples:Int64=0
        func submit(_ b:AVAudioPCMBuffer) async throws{
            if let p=b.floatChannelData?[0] {
                var peak:Float=0
                for i in stride(from:0,to:Int(b.frameLength),by:8){peak=max(peak,abs(p[i]))}
                level(min(peak*6,1))
            }
            let block=try convert(b,using:converter,into:fmt)
            samples+=Int64(block.frameLength)
            if block.frameLength>0 {
                guard case .enqueued=session.feed.yield(AnalyzerInput(buffer:block)) else{
                    throw SpeechIssue.interrupted
                }
            }
            let quiet=boundary.process(b)
            let settled=settle.over(sequence.heard,at:Double(samples)/fmt.sampleRate)
            if quiet || settled {
                try await finish(session)
                session=try await open(makeRecognizer(),offset:Double(samples)/fmt.sampleRate)
                if !quiet{boundary.settled();sequence.finishPause()}
            } else if !boundary.active,case let wait=sequence.patience,boundary.quiet>=wait && boundary.quiet-Double(b.frameLength)/b.format.sampleRate<wait{
                sequence.finishPause()
            }
        }
        if let src=source {
            let count=AVAudioFrameCount(max(1,inputFormat.sampleRate/50))
            var time=ContinuousClock.now
            state("Listening")
            while src.framePosition<src.length {
                try Task.checkCancellation()
                guard let b=AVAudioPCMBuffer(pcmFormat:inputFormat,frameCapacity:count)else{throw SpeechIssue.format}
                try src.read(into:b,frameCount:count)
                if b.frameLength==0 {break}
                time += .seconds(Double(b.frameLength)/inputFormat.sampleRate)
                try await Task.sleep(until:time,clock:.continuous)
                try await submit(b)
            }
            state("End of recording")
        }else{
            for try await b in feed.samples{
                try Task.checkCancellation()
                try await submit(b)
            }
        }
        try await finish(session)
        try Task.checkCancellation()
        sequence.finishPause()
    }
}
