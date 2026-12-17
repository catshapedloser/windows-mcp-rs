import AppKit
import ScreenCaptureKit
import CoreMedia
import CoreVideo

enum RemoteScreen:Equatable,Sendable{
    case display(CGDirectDisplayID)
    case window(CGWindowID,pid_t)
}
enum PictureDetail:Int,CaseIterable,Sendable{
    case responsive,sharp,saver
    var name:String{switch self{case .responsive:return "Smooth";case .sharp:return "Sharp";case .saver:return "Save data"}}
    var fps:Int{self == .saver ? 20:60}
    var longest:Int{switch self{case .responsive:return 2240;case .sharp:return 2880;case .saver:return 960}}
}

/// Apple's capture queue feeds native video buffers directly to VideoToolbox.
/// Retain one buffer for a new random access point when the desktop is still.
final class MacStream:NSObject,SCStreamOutput,SCStreamDelegate,@unchecked Sendable{
    enum Failure:Error{case noScreen,noPermission,invalid}
    struct Stats:Sendable{
        let frames:Int,skipped:Int,failed:Int,captured:Int
        let median:Double?,hardware:Bool,mb:Int
        let requested:Int,recovered:Int
        let width:Int,height:Int
    }
    let screen:RemoteScreen
    let detail:PictureDetail
    /// What the picture shows, in global points: the monitor, window, or zoomed part.
    let bounds:CGRect
    var zoomed=false
    /// Set only when the phone asked to hear this computer.
    private var heard:((Data)->Void)?
    let width:Int,height:Int
    let queue=DispatchQueue(label:"app.circuitpaw.desktop",qos:.userInteractive)
    // SCStreamConfiguration borrows this color for the whole stream.
    private static let windowMatte=CGColor(red:0.06,green:0.06,blue:0.095,alpha:1)
    private var stream:SCStream?
    private var encoder:DesktopEncoder?
    private var current:CVPixelBuffer?
    private var down:((Failure)->Void)?
    #if PILOT_STREAM_CHECK
    var probe:((SCFrameStatus,CVPixelBuffer?)->Void)?
    #endif
    // Serialized with capture, so a late still never overwrites a newer frame.
    private var windowSource:(SCContentFilter,SCStreamConfiguration)?
    private enum CatchUp{case idle, waiting(UInt64), reading(UInt64)}
    private var catchUp=CatchUp.idle
    private var actionSerial:UInt64=0
    private var lastInput=0.0,lastFrame=0.0,lastCatchUp=0.0
    private var requested=0,recovered=0
    private var captured=0,bytes=0
    private var interaction:NSObjectProtocol?
    private let lock=NSLock()
    private var active=true
    private var newest:UInt64=0
    private var newestAt:Double=0
    private var confirmed:UInt64=0
    private var lastEmit:Double=0
    private init(_ screen:RemoteScreen,detail:PictureDetail,bounds:CGRect,scale:CGFloat){
        self.screen=screen;self.detail=detail;self.bounds=bounds
        let ratio=min(max(1,scale),CGFloat(detail.longest)/max(bounds.width,bounds.height))
        self.width=max(2,Int(bounds.width*ratio/2)*2);self.height=max(2,Int(bounds.height*ratio/2)*2)
    }
    var isActive:Bool{lock.withLock{active}}
    var aspect:Double{Double(width)/Double(height)}
    var quality:String{"\(width) × \(height) · up to \(detail.fps) fps"}
    func recent(_ frame:UInt64)->Bool{
        lock.withLock{
            active && newest>0 && frame>0 && frame<=confirmed && frame<=newest && newest-frame<=UInt64(detail.fps)
            && ProcessInfo.processInfo.systemUptime-newestAt<4
        }
    }
    @MainActor static func prepare(_ screen:RemoteScreen,detail:PictureDetail,
                                 selection:SCContentFilter?=nil,crop:CGRect?=nil,sound:((Data)->Void)?=nil,deliver:@escaping(VideoPacket)->Void,down:@escaping(Failure)->Void)async throws->MacStream{
        let filter:SCContentFilter,frame:CGRect
        if let selection{
            // Never substitute a display or recreate the user's grant. A
            // stale selection can only close the view, not expand its scope.
            guard case .window(let id,let pid)=screen,selection.style == .window,
                  selection.includedWindows.count==1,let picked=selection.includedWindows.first,
                  picked.windowID==id,picked.owningApplication?.processID==pid,
                  let info=(CGWindowListCopyWindowInfo(.optionIncludingWindow,id) as? [[String:Any]])?.first,
                  info[kCGWindowOwnerPID as String] as? Int32==pid,
                  info[kCGWindowIsOnscreen as String] as? Bool==true,
                  let raw=info[kCGWindowBounds as String] as? NSDictionary,
                  let actual=CGRect(dictionaryRepresentation:raw) else{throw Failure.noScreen}
            filter=selection;frame=actual
        }else{
            try await DirectCapture.requireReady()
            let source=try await SCShareableContent.excludingDesktopWindows(false,onScreenWindowsOnly:false)
            switch screen{
            case .display(let id):
                guard let display=source.displays.first(where:{$0.displayID==id}) else{throw Failure.noScreen}
                filter=SCContentFilter(display:display,excludingWindows:[])
                frame=CGDisplayBounds(id)
            case .window(let id,let pid):
                guard let window=source.windows.first(where:{$0.windowID==id && $0.owningApplication?.processID==pid && $0.isOnScreen}) else{throw Failure.noScreen}
                filter=SCContentFilter(desktopIndependentWindow:window)
                frame=window.frame
            }
        }
        guard frame.width>=32,frame.height>=32,frame.width<24000,frame.height<24000 else{throw Failure.invalid}
        // Zooming crops at the source, so the pixels are the monitor's own.
        var part:CGRect?
        if case .display=screen,let crop{part=ZoomCrop.fit(crop,in:frame)}
        let result=MacStream(screen,detail:detail,bounds:part ?? frame,scale:CGFloat(filter.pointPixelScale))
        result.down=down;result.zoomed=part != nil
        let opt=SCStreamConfiguration()
        opt.width=result.width;opt.height=result.height
        // Leave room for the retained refresh image, the encoder and the
        // compositor. With just three surfaces an occluded window could stall.
        opt.queueDepth=5
        opt.pixelFormat=kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        opt.minimumFrameInterval=CMTime(value:1,timescale:CMTimeScale(detail.fps))
        opt.capturesAudio=sound != nil
        opt.sampleRate=ViewSound.rate;opt.channelCount=1;opt.excludesCurrentProcessAudio=true
        opt.showsCursor=true;opt.scalesToFit=true;opt.preservesAspectRatio=true
        opt.ignoreShadowsSingleWindow=true;opt.shouldBeOpaque=true
        if case .window=screen{opt.backgroundColor=Self.windowMatte}
        opt.captureResolution = .best
        if let part{opt.sourceRect=part.offsetBy(dx:-frame.minX,dy:-frame.minY)}
        let stream=SCStream(filter:filter,configuration:opt,delegate:result)
        try stream.addStreamOutput(result,type:.screen,sampleHandlerQueue:result.queue)
        if let sound{result.heard=sound;try stream.addStreamOutput(result,type:.audio,sampleHandlerQueue:result.queue)}
        // For system-picked windows use the granted stream exclusively.
        if selection==nil,case .window=screen{result.windowSource=(filter,opt)}
        result.stream=stream
        result.encoder=try DesktopEncoder(width:result.width,height:result.height,fps:detail.fps,queue:result.queue,
            sequenceBase:UInt64(UInt32.random(in:1..<UInt32.max)) << 32){[weak result] sample in
            guard let result else{return}
            result.lock.lock()
            defer{result.lock.unlock()}
            guard result.active else{return}
            result.newest=sample.sequence;result.newestAt=ProcessInfo.processInfo.systemUptime
            result.bytes+=sample.body.count
            deliver(sample)
        }
        return result
    }
    func begin()async throws{
        guard isActive,let stream else{throw Failure.invalid}
        try await stream.startCapture()
        if !isActive{try? await stream.stopCapture();return}
        queue.async{[self] in
            guard isActive,interaction==nil else{return}
            interaction=ProcessInfo.processInfo.beginActivity(options:[.userInitiatedAllowingIdleSystemSleep,.latencyCritical],reason:"Live iPhone preview")
        }
    }
    func stream(_ stream:SCStream,didStopWithError error:any Error){
        queue.async{[weak self] in self?.fail(.noScreen)}
    }
    private func fail(_ reason:Failure){
        guard isActive else{return}
        down?(reason);end()
    }
    func stream(_ stream:SCStream,didOutputSampleBuffer sample:CMSampleBuffer,of type:SCStreamOutputType){
        if type == .audio{hear(sample);return}
        guard type == .screen,isActive,sample.isValid,
              let info=(CMSampleBufferGetSampleAttachmentsArray(sample,createIfNecessary:false) as? [[SCStreamFrameInfo:Any]])?.first,
              let num=info[.status] as? Int,let status=SCFrameStatus(rawValue:num) else{return}
        #if PILOT_STREAM_CHECK
        probe?(status,sample.imageBuffer)
        #endif
        switch status{
        case .idle:return
        case .blank,.suspended,.stopped:fail(.noScreen);return
        case .complete,.started:break
        default:return
        }
        guard let image=sample.imageBuffer else{return}
        captured+=1
        offer(image)
    }
    private func hear(_ sample:CMSampleBuffer){
        guard isActive,sample.isValid,let heard else{return}
        try? sample.withAudioBufferList{list,_ in
            guard let first=list.first,let data=first.mData else{return}
            let floats=UnsafeBufferPointer(start:data.assumingMemoryBound(to:Float32.self),count:Int(first.mDataByteSize)/4)
            for piece in ViewSound.pack(floats){heard(piece)}
        }
    }
    private func offer(_ image:CVPixelBuffer){
        current=image;lastFrame=ProcessInfo.processInfo.systemUptime;lastEmit=lastFrame
        encoder?.encode(image)
    }
    /// An obscured AppKit window can commit accessibility changes without
    /// waking its SCStream. Coalesce nearby edits and allow one still using
    /// exactly that window's filter. A fresh stream frame wins the race.
    func inputChanged(){
        guard case .window=screen else{return}
        queue.async{[weak self] in
            guard let self,isActive,windowSource != nil else{return}
            actionSerial &+= 1
            lastInput=ProcessInfo.processInfo.systemUptime
            if case .reading=catchUp{return}
            scheduleCatchUp()
        }
    }
    private func scheduleCatchUp(){
        let serial=actionSerial
        catchUp = .waiting(serial)
        let delay=max(0.072,lastCatchUp+0.26-ProcessInfo.processInfo.systemUptime)
        queue.asyncAfter(deadline:.now()+delay){[weak self] in
            guard let self,isActive,case .waiting(let n)=catchUp,n==serial,let source=windowSource else{return}
            guard lastFrame<lastInput+0.012 else{catchUp = .idle;return}
            catchUp = .reading(n)
            let before=lastFrame
            lastCatchUp=ProcessInfo.processInfo.systemUptime
            requested+=1
            Task{@MainActor [weak self] in
                guard let self,isActive else{return}
                let scope=RemoteInput()
                guard await DirectCapture.check() == .ready,isActive,
                      scope.visibleBounds(self) != nil else{finishCatchUp(n,before,nil);return}
                let sample=try? await SCScreenshotManager.captureSampleBuffer(contentFilter:source.0,configuration:source.1)
                guard isActive,scope.visibleBounds(self) != nil else{finishCatchUp(n,before,nil);return}
                finishCatchUp(n,before,sample?.imageBuffer)
            }
        }
    }
    private func finishCatchUp(_ n:UInt64,_ before:Double,_ image:CVPixelBuffer?){
        queue.async{[weak self] in
            guard let self,isActive,case .reading(let token)=catchUp,token==n else{return}
            catchUp = .idle
            if actionSerial != n{scheduleCatchUp();return}
            guard lastFrame==before,let image,
                  CVPixelBufferGetWidth(image)==width,CVPixelBufferGetHeight(image)==height,
                  CVPixelBufferGetPixelFormatType(image)==kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange else{return}
            #if PILOT_STREAM_CHECK
            probe?(.complete,image)
            #endif
            recovered+=1;offer(image)
        }
    }
    func confirm(_ id:UInt64,submitted:Bool){
        queue.async{[weak self] in
            guard let self,self.encoder?.acknowledge(id,submitted:submitted)==true else{return}
            self.lock.withLock{self.confirmed=max(self.confirmed,id)}
        }
    }
    func refresh(onlyIfIdle:Bool=false){
        queue.async{[weak self] in
            guard let self,self.isActive else{return}
            let t=ProcessInfo.processInfo.systemUptime
            if onlyIfIdle && t-self.lastEmit<1.5{return}
            self.encoder?.keyframe()
            if let buffer=self.current{self.lastEmit=t;self.encoder?.encode(buffer)}
        }
    }
    func snapshot()async->Stats?{
        await withCheckedContinuation{continuation in
            queue.async{[self] in
                guard let encoder else{continuation.resume(returning:nil);return}
                continuation.resume(returning:Stats(frames:encoder.sent,skipped:encoder.skipped,failed:encoder.failed,
                    captured:captured,median:encoder.medianMs,hardware:encoder.hardware,
                    mb:bytes,requested:requested,recovered:recovered,width:width,height:height))
            }
        }
    }
    func end(){
        let wasOpen=lock.withLock{let prior=active;active=false;return prior}
        guard wasOpen else{return}
        queue.async{ [self] in
            if let interaction{ProcessInfo.processInfo.endActivity(interaction);self.interaction=nil}
            stream?.stopCapture(completionHandler:nil)
            stream=nil;down=nil;heard=nil;current=nil;windowSource=nil;catchUp = .idle
            encoder?.close();encoder=nil
        }
    }
}
