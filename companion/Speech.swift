import Foundation
import Speech
import AVFoundation
#if os(macOS)
import CoreAudio
#endif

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
    /// A second, rougher ear. It writes words about four times as often, so
    /// Pilot can start moving while they are still being said. It never decides
    /// what was asked for.
    static func quick()->DictationTranscriber{
        DictationTranscriber(locale:locale,contentHints:[.shortForm],transcriptionOptions:[],
                             reportingOptions:[.volatileResults,.frequentFinalization],attributeOptions:[])
    }
    /// Only a model that is already on this device: nothing is fetched for it.
    static func hasQuickEar() async -> Bool{
        await DictationTranscriber.installedLocales.contains(where:{$0.identifier.replacingOccurrences(of:"_",with:"-")=="en-US"})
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

/// Full-duplex acoustic echo guard and instant mid-speech barge-in (`UF-16`).
/// Preserves music-safe capture (no VoiceProcessingIO ducking) while filtering
/// speaker TTS bleed during playback and a 350 ms reverb tail.
final class AcousticEchoGuard: @unchecked Sendable {
    enum Decision: Equatable, Sendable {
        case passThrough
        case suppressSelfEcho(overlapPct: Int)
        case cutTtsAndExecuteImmediate(command: String)
        case cutTtsAndSteer(hudBadge: String)
    }
    private struct SpokenSegment {
        let tokens: [String]
        var endedAt: Double?
    }
    private static let leadingPierceWords: Set<String> = [
        "stop", "pause", "wait", "cancel", "undo"
    ]
    private static let instantPiercePhrases: [String] = [
        "stop", "stop now", "stop it", "stop right now",
        "pause", "wait", "cancel", "undo", "hold on",
        "no wait", "wait no", "actually", "never mind",
        "scratch that", "shut up"
    ]
    private let lock = NSLock()
    private let reverbTailSeconds: Double
    private let overlapThreshold: Double
    private var ttsActive = false
    private var recentTts: [SpokenSegment] = []

    init(reverbTailSeconds: Double = 0.35, overlapThreshold: Double = 0.65) {
        self.reverbTailSeconds = reverbTailSeconds
        self.overlapThreshold = overlapThreshold
    }

    private static func normTokens(_ text: String) -> [String] {
        text.lowercased()
            .split(whereSeparator: { !$0.isLetter && !$0.isNumber && $0 != "'" })
            .map(String.init)
            .filter { !$0.isEmpty }
    }

    func onTtsStarted(_ spokenText: String) {
        lock.lock(); defer { lock.unlock() }
        ttsActive = true
        if recentTts.count >= 3 { recentTts.removeFirst() }
        recentTts.append(SpokenSegment(tokens: Self.normTokens(spokenText), endedAt: nil))
    }

    func onTtsEnded(at now: Double) {
        lock.lock(); defer { lock.unlock() }
        ttsActive = false
        if !recentTts.isEmpty, recentTts[recentTts.count - 1].endedAt == nil {
            recentTts[recentTts.count - 1].endedAt = now
        }
    }

    func isInEchoWindow(at now: Double) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return inEchoWindowLocked(at: now)
    }

    private func inEchoWindowLocked(at now: Double) -> Bool {
        if ttsActive { return true }
        return recentTts.reversed().contains { seg in
            guard let end = seg.endedAt else { return false }
            return now >= end && (now - end) <= reverbTailSeconds
        }
    }

    private func maxOverlapLocked(_ heard: [String], at now: Double) -> Double {
        guard !heard.isEmpty else { return 0.0 }
        var best = 0.0
        for seg in recentTts {
            let activeOrTail = seg.endedAt == nil || (now >= seg.endedAt! && (now - seg.endedAt!) <= reverbTailSeconds)
            guard activeOrTail, !seg.tokens.isEmpty else { continue }
            let tokenSet = Set(seg.tokens)
            let matched = heard.filter { tokenSet.contains($0) }.count
            let ratio = Double(matched) / Double(heard.count)
            if ratio > best { best = ratio }
        }
        return best
    }

    func evaluate(_ rawTranscript: String, at now: Double, micAboveTtsRatio: Float = 1.0) -> Decision {
        lock.lock(); defer { lock.unlock() }
        let heard = Self.normTokens(rawTranscript)
        guard !heard.isEmpty else { return .passThrough }
        guard inEchoWindowLocked(at: now) else { return .passThrough }

        let joined = heard.joined(separator: " ")
        let leadingControl = heard.first.map { Self.leadingPierceWords.contains($0) } == true
        if leadingControl
            || Self.instantPiercePhrases.contains(joined)
            || Self.instantPiercePhrases.contains(where: { $0.contains(" ") && joined.hasPrefix($0) })
        {
            ttsActive = false
            if !recentTts.isEmpty, recentTts[recentTts.count - 1].endedAt == nil {
                recentTts[recentTts.count - 1].endedAt = now
            }
            return .cutTtsAndExecuteImmediate(command: joined)
        }

        let safeRatio: Float = micAboveTtsRatio.isFinite ? micAboveTtsRatio : 1.0
        let overlap = maxOverlapLocked(heard, at: now)
        if overlap >= overlapThreshold && safeRatio < 2.2 {
            return .suppressSelfEcho(overlapPct: Int((overlap * 100.0).rounded()))
        }
        if heard.count == 1 && safeRatio < 1.6 {
            return .suppressSelfEcho(overlapPct: Int((overlap * 100.0).rounded()))
        }

        ttsActive = false
        if !recentTts.isEmpty, recentTts[recentTts.count - 1].endedAt == nil {
            recentTts[recentTts.count - 1].endedAt = now
        }
        return .cutTtsAndSteer(hudBadge: "Listening...")
    }
}

/// Adaptive Quiet/Verbose Voice Pacing & Instant Confirmation Rhythm (`UF-21`).
/// Keeps rapid command chains, fast speaking tempos, active media, and Focus mode quiet via
/// `silentChimeOnly`, while unconditionally preserving `urgentSpokenAlert` for Committing
/// countdowns, step failures, and ambiguities.
final class VoicePacingArbiter: @unchecked Sendable {
    enum SafetyClass: Equatable, Sendable {
        case free
        case undoable
        case committing
    }

    struct Context: Sendable {
        var nowMs: UInt64
        var safety: SafetyClass
        var outcomeFailed: Bool = false
        var ambiguous: Bool = false
        var mediaPlaying: Bool = false
        var focusQuietMode: Bool = false
        var gapSinceLastCmdMs: UInt64 = 8_000
        var userWordsPerMin: Int = 130
        var isGoalMilestone: Bool = false
        var countdownSeconds: Int? = nil
        var draftMessage: String
    }

    enum Directive: Equatable, Sendable {
        case silentChimeOnly(reason: String)
        case terseSpoken(text: String)
        case urgentSpokenAlert(countdownSeconds: Int?, text: String)
    }

    private static let danglingTails: Set<String> = [
        "for", "to", "in", "on", "at", "of", "the", "a", "an", "and", "or", "with", "by", "from"
    ]

    private let lock = NSLock()
    private let rapidChainMs: UInt64
    private let antiNagCooldownMs: UInt64
    private let fastTempoWpm: Int
    private var lastNonUrgentSpokenMs: UInt64?

    init(rapidChainMs: UInt64 = 4_000, antiNagCooldownMs: UInt64 = 2_500, fastTempoWpm: Int = 175) {
        self.rapidChainMs = rapidChainMs
        self.antiNagCooldownMs = antiNagCooldownMs
        self.fastTempoWpm = fastTempoWpm
    }

    static func clampWordsAscii(_ raw: String, maxWords: Int) -> String {
        var words: [String] = raw
            .split(whereSeparator: { $0.isWhitespace })
            .map { tok in
                String(tok.unicodeScalars.filter { $0.isASCII && $0.value >= 32 })
            }
            .filter { !$0.isEmpty }
        let truncated = words.count > maxWords
        if truncated {
            words = Array(words.prefix(maxWords))
            while words.count > 2 {
                let lastClean = words.last!
                    .trimmingCharacters(in: CharacterSet.alphanumerics.inverted)
                    .lowercased()
                if danglingTails.contains(lastClean) {
                    words.removeLast()
                } else {
                    break
                }
            }
        }
        return words.joined(separator: " ")
    }

    func decide(_ ctx: Context) -> Directive {
        lock.lock(); defer { lock.unlock() }
        if ctx.safety == .committing || ctx.outcomeFailed || ctx.ambiguous {
            let text = Self.clampWordsAscii(ctx.draftMessage, maxWords: 16)
            let fallback: String
            if ctx.safety == .committing {
                fallback = "Confirming action shortly. Say stop to cancel."
            } else if ctx.outcomeFailed {
                fallback = "That step did not complete. Check the screen."
            } else {
                fallback = "Multiple matches found. Please clarify."
            }
            return .urgentSpokenAlert(
                countdownSeconds: ctx.countdownSeconds,
                text: text.isEmpty ? fallback : text
            )
        }
        if ctx.focusQuietMode {
            return .silentChimeOnly(reason: "focus_quiet_mode")
        }
        if ctx.mediaPlaying && !ctx.isGoalMilestone {
            return .silentChimeOnly(reason: "media_playing_non_urgent")
        }
        if ctx.gapSinceLastCmdMs < rapidChainMs
            || (ctx.userWordsPerMin >= fastTempoWpm && !ctx.isGoalMilestone)
        {
            return .silentChimeOnly(reason: "rapid_tempo_chime")
        }
        if let last = lastNonUrgentSpokenMs, ctx.nowMs >= last, (ctx.nowMs - last) < antiNagCooldownMs {
            return .silentChimeOnly(reason: "anti_nag_cooldown")
        }
        lastNonUrgentSpokenMs = ctx.nowMs
        let terse = Self.clampWordsAscii(ctx.draftMessage, maxWords: 8)
        return .terseSpoken(text: terse.isEmpty ? "Done." : terse)
    }
}

/// The recognizer can finalize before the speaker has finished a clause.
/// Only join confirmed segments within the same microphone session. The
/// display still receives every hypothesis, including unfinished phrases.
final class SpeechSequence: @unchecked Sendable {
    let echoGuard = AcousticEchoGuard()
    let voicePacing = VoicePacingArbiter()
    private var streamClockSeconds: Double = 0.0
    /// Advances the single aligned audio-stream timebase matching `turn.end`.
    func advanceClock(to seconds: Double) {
        lock.lock(); defer { lock.unlock() }
        if seconds.isFinite && seconds > streamClockSeconds {
            streamClockSeconds = seconds
        }
    }
    var currentStreamTime: Double {
        lock.lock(); defer { lock.unlock() }
        return streamClockSeconds
    }
    func notifyTtsStarted(_ spokenText: String) {
        echoGuard.onTtsStarted(spokenText)
    }
    func notifyTtsEnded() {
        let now = currentStreamTime
        echoGuard.onTtsEnded(at: now)
    }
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
    private static let links:Set<Substring>=["and","or","then","the","a","an","if","when","than","to","from","of","before","after","at","for","into","in","on","with","between","by","as","that","which","who","whose","because","about","i","we","he","she","they","saying","says","named","called","is","are","was","were","can","will","would","could","should","actually","also","my","your","his","their","our","its","just","theres","whats","heres","some","any","top","first","next","last","every"]
    private static let noises:Set<Substring>=["um","uh","uhm","umm","hmm","hm","er","erm","ah","oh","huh","so","well"]
    /// Thinking out loud, with nothing asked yet. It is never a request.
    static func filler(_ words:String)->Bool{
        let said=words.lowercased().split(whereSeparator:{!$0.isLetter && !$0.isNumber})
        return !said.isEmpty && said.allSatisfy(noises.contains)
    }
    /// "Click." or "open up" names nothing yet. "send", "go", "stop", "close"
    /// and "scroll" stand alone, so they are not here.
    private static let needsObject:Set<Substring>=["click","tap","press","open","launch","type","write","highlight","circle","underline","draw","find","search","select","show","tell","put","move","make","pick","choose","email","add","remove","delete","set","change","compare","summarize","check","read","save","export","copy","paste","drag"]
    private static let continuationStarters:Set<Substring>=["for","and","or","but","then","to","with","on","in","from","that","which","actually","instead","except","without","before","after","into","about"]
    private static let instantCommands:Set<String>=["stop","cancel","stop now","please stop","stop please","stop everything","hold it","wait stop","pause","pause please","pause that","hold on","undo","undo that","resume","ok resume","keep going"]
    static func startsWithContinuation(_ words:String)->Bool{
        guard let first=words.lowercased().split(whereSeparator:{!$0.isLetter && !$0.isNumber}).first else{return false}
        return continuationStarters.contains(first)
    }
    static func bareVerb(_ words:String)->Bool{
        let said=words.lowercased().split(whereSeparator:{!$0.isLetter && !$0.isNumber}).filter{!noises.contains($0) && $0 != "up"}
        return said.count==1 && needsObject.contains(said[0])
    }
    /// Stopped on a word nobody ends a request on, so more is coming.
    static func trailingOff(_ words:String)->Bool{
        if bareVerb(words){return true}
        let end=words.trimmingCharacters(in:.whitespacesAndNewlines)
        // The recognizer writes dots where a voice trails off.
        if end.hasSuffix("..") || end.hasSuffix("\u{2026}"){return true}
        let last=end.filter{$0 != "'" && $0 != "\u{2019}"}.split(whereSeparator:{!$0.isLetter}).last.map{Substring($0.lowercased())}
        return last.map(trailing.contains)==true
    }
    static func incomplete(_ words:String)->Bool{
        if filler(words) || bareVerb(words){return true}
        if trailingOff(words),words.contains("..") || words.contains("\u{2026}"){return true}
        let original=words.filter{$0 != "'" && $0 != "\u{2019}"}.split(whereSeparator:{!$0.isLetter && !$0.isNumber})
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
    private static let trailing:Set<Substring>=["and","or","but","so","because","then","um","uh","to","the","a","an","of","can","could","would","should","will","my","your","his","their","our","with","from","just","actually","theres","some","any"]
    private let lock=NSLock()
    private var state=State.ready
    private var lastDispatched:Segment?
    private var latest=""
    /// Seconds of quiet after which an unfinished phrase is sent anyway.
    /// Only unfinished sentences are held. One that clearly stopped partway
    /// waits out a thinking pause; "turn it on" goes after a short one.
    var patience:Double{Self.trailingOff(heard) ? 6:1.5}
    /// The fast ear's latest words for the phrase now being heard.
    var early:String{lock.lock();defer{lock.unlock()};return quickWords}
    private var quickWords="",quickID:UInt64=0
    /// A new phrase is being listened to: late guesses about the last one are dropped.
    func opened(_ id:UInt64){lock.lock();defer{lock.unlock()};quickID=id;quickWords=""}
    /// The words still waiting for their end.
    var heard:String{lock.lock();defer{lock.unlock()};return latest}
    private let result:PilotSpeech.Message
    private let ahead:@Sendable (String)->Void
    /// The phrase whose sure words already ended. A late guess must not reopen it.
    private var spent:UInt64=0
    init(_ result:@escaping PilotSpeech.Message,ahead:@escaping @Sendable (String)->Void = {_ in}){
        self.result=result;self.ahead=ahead
    }
    /// A rough, early guess is only passed on while it runs ahead of the sure words.
    func glance(_ words:String,id:UInt64){
        lock.lock();defer{lock.unlock()}
        guard id != spent else{return}
        // Every guess says she is still talking, shown or not.
        if id==quickID{quickWords=words}
        guard case .ready=state,
              words.split(separator:" ").count>latest.split(separator:" ").count else{return}
        ahead(words)
    }
    func deliver(_ item:Segment,final:Bool)throws {
        lock.lock();defer{lock.unlock()}
        // A standalone stop, pause, undo or resume belongs to the transport,
        // not to a previous sentence or paused continuation buffer.
        let command=item.words.lowercased().split(whereSeparator:{!$0.isLetter}).joined(separator:" ")
        let isInstant=Self.instantCommands.contains(command)
        if isInstant {
            state = .ready
            lastDispatched = nil
        }
        var value=item
        switch state {
        case .ready:
            if !isInstant, let prev=lastDispatched,
               item.end >= prev.end, item.end - prev.end <= 0.90,
               Self.startsWithContinuation(item.words) {
                let prefix=prev.words.last.map({".?".contains($0)}) == true ? String(prev.words.dropLast()):prev.words
                let words=prefix+" "+item.words
                guard words.utf8.count<3900 else{throw SpeechIssue.tooLong}
                value=Segment(id:prev.id,words:words,end:item.end)
                state = .joining(prev)
                lastDispatched = nil
            }
        case .paused(let start),.joining(let start):
            let prefix=start.words.last.map({".?".contains($0)}) == true ? String(start.words.dropLast()):start.words
            // An "um" before the sentence is not part of it.
            let words=Self.filler(start.words) ? item.words : prefix+" "+item.words
            guard words.utf8.count<3900 else{throw SpeechIssue.tooLong}
            value=Segment(id:start.id,words:words,end:item.end)
            state = .joining(start)
        }
        latest=value.words
        if final {
            spent=item.id
            if !isInstant && Self.incomplete(value.words) {
                state = .paused(value)
                return
            }
            state = .ready
            latest=""
            lastDispatched = isInstant ? nil : value
        }
        result(value.id,final,value.words,value.end)
    }
    func deliverGuarded(
        _ item: Segment,
        final: Bool,
        micAboveTtsRatio: Float = 1.0,
        onCutTts: (() -> Void)? = nil,
        onBargeIn: ((String) -> Void)? = nil
    ) throws -> AcousticEchoGuard.Decision {
        advanceClock(to: item.end)
        let decision = echoGuard.evaluate(item.words, at: item.end, micAboveTtsRatio: micAboveTtsRatio)
        switch decision {
        case .suppressSelfEcho:
            return decision
        case .cutTtsAndExecuteImmediate:
            onCutTts?()
            onBargeIn?("Listening...")
            try deliver(item, final: final)
            return decision
        case .cutTtsAndSteer(let badge):
            onCutTts?()
            onBargeIn?(badge)
            try deliver(item, final: final)
            return decision
        case .passThrough:
            try deliver(item, final: final)
            return decision
        }
    }
    func finishPause(){
        lock.lock();defer{lock.unlock()}
        if case .paused(let segment)=state{
            state = .ready
            latest=""
            if Self.filler(segment.words){return}
            lastDispatched = segment
            result(segment.id,true,segment.words,segment.end)
        }
    }
}

#if os(macOS)
/// Opening a Bluetooth headset's mic drops its music to phone call quality, so
/// when that mic is the default Pilot listens on the Mac's own one instead.
enum MicChoice{
    private static func address(_ selector:AudioObjectPropertySelector,_ scope:AudioObjectPropertyScope=kAudioObjectPropertyScopeGlobal)->AudioObjectPropertyAddress{
        AudioObjectPropertyAddress(mSelector:selector,mScope:scope,mElement:kAudioObjectPropertyElementMain)
    }
    private static func number(_ object:AudioObjectID,_ selector:AudioObjectPropertySelector)->UInt32{
        var at=address(selector),value=UInt32(0),size=UInt32(MemoryLayout<UInt32>.size)
        return AudioObjectGetPropertyData(object,&at,0,nil,&size,&value)==noErr ? value:0
    }
    private static func devices()->[AudioDeviceID]{
        let system=AudioObjectID(kAudioObjectSystemObject)
        var at=address(kAudioHardwarePropertyDevices),size=UInt32(0)
        guard AudioObjectGetPropertyDataSize(system,&at,0,nil,&size)==noErr else{return []}
        var all=[AudioDeviceID](repeating:0,count:Int(size)/MemoryLayout<AudioDeviceID>.size)
        return AudioObjectGetPropertyData(system,&at,0,nil,&size,&all)==noErr ? all:[]
    }
    private static func listens(_ device:AudioDeviceID)->Bool{
        var at=address(kAudioDevicePropertyStreams,kAudioDevicePropertyScopeInput),size=UInt32(0)
        return AudioObjectGetPropertyDataSize(device,&at,0,nil,&size)==noErr && size>0
    }
    /// The device to capture from instead of the default, or nil to keep the default.
    static func instead()->AudioDeviceID?{
        let current=number(AudioObjectID(kAudioObjectSystemObject),kAudioHardwarePropertyDefaultInputDevice)
        let kind=number(current,kAudioDevicePropertyTransportType)
        guard kind==kAudioDeviceTransportTypeBluetooth || kind==kAudioDeviceTransportTypeBluetoothLE else{return nil}
        return devices().first{number($0,kAudioDevicePropertyTransportType)==kAudioDeviceTransportTypeBuiltIn && listens($0)}
    }
}
#endif

/// Music, a fan or other talk can keep a room from ever going quiet. When the
/// words themselves stop changing, the phrase is over. Times are audio time.
struct Settle {
    private var words="",early="",since=0.0,done=false
    /// The wait for an unfinished sentence ran out, so it goes as it is.
    private(set) var gaveUp=false
    /// `heard` is the sure words, `early` the fast ear's ("" without one). The fast ear
    /// keeps pace with speech, so its silence says she stopped even in a noisy room.
    mutating func over(_ heard:String,early guess:String="",at now:Double)->Bool{
        gaveUp=false
        if heard != words || guess != early{words=heard;early=guess;since=now;done=false;return false}
        let said=guess.count>heard.count ? guess:heard
        guard !done,let last=said.last else{return false}
        let still=now-since
        if SpeechSequence.incomplete(said){
            done=still>=(SpeechSequence.trailingOff(said) ? 6:2)
            gaveUp=done
        }else{
            done=still>=(!guess.isEmpty ? 0.7 : ".?!".contains(last) ? 1.3:1.8)
        }
        return done
    }
}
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

/// Optional voice reply synthesizer wired cleanly to `PilotSpeech` echo guard
/// so active TTS never triggers self-echo and cuts immediately on human barge-in.
final class PilotVoiceReply: NSObject, AVSpeechSynthesizerDelegate, @unchecked Sendable {
    private let synthesizer = AVSpeechSynthesizer()
    private let lock = NSLock()
    private var endHandler: (() -> Void)?

    override init() {
        super.init()
        synthesizer.delegate = self
    }

    func speak(_ text: String, onStart: (String) -> Void, onEnd: @escaping () -> Void) {
        let clean = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        stop()
        lock.lock()
        endHandler = onEnd
        lock.unlock()
        onStart(clean)
        let utterance = AVSpeechUtterance(string: clean)
        synthesizer.speak(utterance)
    }

    func stop() {
        let handler: (() -> Void)?
        lock.lock()
        handler = endHandler
        endHandler = nil
        lock.unlock()
        if synthesizer.isSpeaking {
            synthesizer.stopSpeaking(at: .immediate)
        }
        handler?()
    }

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        let handler: (() -> Void)?
        lock.lock()
        handler = endHandler
        endHandler = nil
        lock.unlock()
        handler?()
    }

    func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        let handler: (() -> Void)?
        lock.lock()
        handler = endHandler
        endHandler = nil
        lock.unlock()
        handler?()
    }
}

final class PilotSpeech: @unchecked Sendable {
    typealias Message = @Sendable (UInt64, Bool, String, Double) -> Void
    private let result: Message
    private let glance: @Sendable (String)->Void
    private let eager: @Sendable ()async->Bool
    private let level: @Sendable (Float)->Void
    private let state: @Sendable (String)->Void
    private let onCutTts: @Sendable () -> Void
    private let onBargeIn: @Sendable (String) -> Void
    private let mic=AVAudioEngine()
    private let feed=PCMFeed()
    private var tap=false
    private let lock=NSLock()
    private var done=false
    private var activeSequence: SpeechSequence?
    init(result:@escaping Message, level:@escaping @Sendable(Float)->Void = {_ in}, state:@escaping @Sendable(String)->Void = {_ in},
         glance:@escaping @Sendable(String)->Void = {_ in}, eager:@escaping @Sendable()async->Bool = {true},
         onCutTts:@escaping @Sendable () -> Void = {}, onBargeIn:@escaping @Sendable (String) -> Void = {_ in}) {
        self.result=result; self.level=level; self.state=state; self.glance=glance; self.eager=eager
        self.onCutTts=onCutTts; self.onBargeIn=onBargeIn
    }
    private func setActiveSequence(_ seq: SpeechSequence?) {
        lock.lock(); activeSequence = seq; lock.unlock()
    }
    func notifyTtsStarted(_ spokenText: String) {
        lock.lock(); let seq = activeSequence; lock.unlock()
        seq?.notifyTtsStarted(spokenText)
    }
    func notifyTtsEnded() {
        lock.lock(); let seq = activeSequence; lock.unlock()
        seq?.notifyTtsEnded()
    }
    func stop(){
        lock.lock();defer{lock.unlock()}
        done=true; feed.writer.finish()
        if tap {mic.inputNode.removeTap(onBus:0);tap=false;mic.stop()}
    }
    private func startCapture() throws {
        lock.lock();defer{lock.unlock()}
        if done {throw CancellationError()}
        // No voice processing: it turns other apps' sound down while it listens.
        #if os(macOS)
        if let device=MicChoice.instead(){try? mic.inputNode.auAudioUnit.setDeviceID(device)}
        #endif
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
        // Capture as soon as access is granted. Initialization of the
        // analyzer must not throw away the user's first syllables.
        if source==nil {try startCapture();state("Listening")}
        let inputFormat=source?.processingFormat ?? mic.inputNode.outputFormat(forBus:0)
        let first=makeRecognizer()
        let quickEar=await VoiceSetup.hasQuickEar()
        var ears:[any SpeechModule]=[first]
        if quickEar{ears.append(VoiceSetup.quick())}
        guard let fmt=await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith:ears),
              let converter=AVAudioConverter(from:inputFormat,to:fmt) else {throw SpeechIssue.format}
        let sequence=SpeechSequence(result,ahead:glance)
        setActiveSequence(sequence)
        defer { setActiveSequence(nil) }
        typealias Phrase=(engine:SpeechAnalyzer,feed:AsyncStream<AnalyzerInput>.Continuation,read:Task<Void,Error>)
        func open(_ transcriber:SpeechTranscriber,offset:Double) async throws -> Phrase {
            let options=SpeechAnalyzer.Options(priority:.userInitiated,modelRetention:.lingering)
            // Asked as each phrase opens: no fast ear while nothing has woken Pilot.
            let wanted=quickEar ? await eager():false
            let second=wanted ? VoiceSetup.quick():nil
            var modules:[any SpeechModule]=[transcriber]
            if let second{modules.append(second)}
            let analyzer=SpeechAnalyzer(modules:modules,options:options)
            let context=AnalysisContext()
            context.contextualStrings[.general]=["Hey Pilot","OK Pilot","Hi Pilot","CircuitPaw Pilot","CircuitPaw","CircuitPaw admin","Cloudflare","Tailscale","Microsoft Excel","Open Excel","pixel art","spreadsheet","Google Drive","unsent reply","Save draft","temporary files","free space","ChatGPT","Codex","Claude","Gemini"]
            try? await analyzer.setContext(context)
            try await analyzer.prepareToAnalyze(in:fmt)
            try Task.checkCancellation()
            let (stream,writer)=AsyncStream<AnalyzerInput>.makeStream(bufferingPolicy:.bufferingOldest(96))
            try await analyzer.start(inputSequence:stream)
            let id=DispatchTime.now().uptimeNanoseconds
            sequence.opened(id)
            if let second{
                // Its failures cost the head start, never the microphone.
                Task {
                    var turn=SpeechTurn()
                    do{
                        for try await r in second.results {
                            if let text=try turn.receive(String(r.text.characters),stable:r.isFinal,
                                from:offset+CMTimeGetSeconds(r.range.start),to:offset+CMTimeGetSeconds(r.range.end)){
                                sequence.glance(text,id:id)
                            }
                        }
                    }catch{}
                }
            }
            let consume=Task {
                var turn=SpeechTurn()
                for try await r in transcriber.results {
                    try Task.checkCancellation()
                    if let text=try turn.receive(String(r.text.characters),stable:r.isFinal,
                        from:offset+CMTimeGetSeconds(r.range.start),to:offset+CMTimeGetSeconds(r.range.end)){
                        _ = try sequence.deliverGuarded(.init(id:id,words:text,end:turn.end),final:false,onCutTts:onCutTts,onBargeIn:onBargeIn)
                    }
                }
                try Task.checkCancellation()
                if let text=turn.confirmed(){_ = try sequence.deliverGuarded(.init(id:id,words:text,end:turn.end),final:true,onCutTts:onCutTts,onBargeIn:onBargeIn)}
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
            let streamSec = Double(samples)/fmt.sampleRate
            sequence.advanceClock(to: streamSec)
            let settled=settle.over(sequence.heard,early:sequence.early,at:streamSec)
            if quiet || settled {
                let gaveUp=settle.gaveUp
                try await finish(session)
                session=try await open(makeRecognizer(),offset:Double(samples)/fmt.sampleRate)
                if !quiet{boundary.settled();if gaveUp{sequence.finishPause()}}
                // A sentence still held is timed again from here.
                settle=Settle()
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
