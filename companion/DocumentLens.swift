import AppKit
import ScreenCaptureKit
import Vision

/// A highlight must come from both the local document and the pixels of the
/// very same open file. Do not guess a line's screen position from PDF bounds.
struct DocumentLens {
    static func trace(_ stage:String){
        #if PILOT_DOCUMENT_TEST
        fputs("LENS "+String(format:"%.3f",CACurrentMediaTime())+" "+stage+"\n",stderr)
        #endif
    }
    struct Site:Sendable{
        let window:CGWindowID,origin:CGPoint,box:CGRect,quote:String
        let index:Int
        let occupied:[CGRect]
    }
    private static func words(_ s:String)->Set<String>{
        Set(s.folding(options:[.diacriticInsensitive,.caseInsensitive],locale:.current).split(whereSeparator:{!$0.isLetter && !$0.isNumber}).map(String.init).filter{$0.count>2 || $0.allSatisfy(\.isNumber)})
    }
    static func match(_ s:String,_ quote:String)->Double{
        let observed=words(s),requested=words(quote)
        let overlap=observed.intersection(requested)
        guard overlap.count>=3,overlap.count*4>=observed.count*3,
              Set(requested.filter{$0.allSatisfy(\.isNumber)}).isSubset(of:observed),
              overlap.count*2>=requested.count else{return 0}
        return Double(2*overlap.count)/Double(observed.count+requested.count)
    }
    static func find(_ file:URL,viewer:pid_t,highlights:[String],after:Int)async throws->Site?{
        trace("begin")
        guard viewer>0,await DirectCapture.check() == .ready,!Task.isCancelled,
              DocumentViewer.observed(file,pid:viewer) else{return nil}
        trace("observed")
        let list=try await SCShareableContent.current
        let matches=list.windows.filter{$0.owningApplication?.processID==viewer && $0.windowLayer==0 && $0.isOnScreen && $0.frame.width>200 && $0.frame.height>150}
        let stem=file.deletingPathExtension().lastPathComponent
        let exact=matches.filter{($0.title ?? "").localizedCaseInsensitiveContains(stem)}
        let choices=exact.isEmpty ? matches:exact
        trace("windows "+String(choices.count))
        guard choices.count==1,let window=choices.first,!Task.isCancelled else{return nil}
        let frame=window.frame
        let config=SCStreamConfiguration()
        config.showsCursor=false
        config.ignoreShadowsSingleWindow=true
        let filter=SCContentFilter(desktopIndependentWindow:window)
        // A 1× screen can leave the extra pixels transparent if the output is
        // sized at 2×. Project the OCR boxes from the window's native scale.
        let ratio=min(CGFloat(filter.pointPixelScale),2300/max(frame.width,frame.height))
        config.scalesToFit=true
        config.width=Int(frame.width*ratio)
        config.height=Int(frame.height*ratio)
        try await DirectCapture.requireReady()
        let image=try await SCScreenshotManager.captureImage(contentFilter:filter,configuration:config)
        trace("frame \(image.width) x \(image.height) scale \(ratio)")
        let request=VNRecognizeTextRequest()
        // Match against known document text. The fast recognizer plus a
        // strict numeric cross-check avoids a multi-second cold model load.
        request.recognitionLevel = .fast
        request.usesLanguageCorrection=false
        try Task.checkCancellation()
        try VNImageRequestHandler(cgImage:image,options:[:]).perform([request])
        trace("ocr "+String(request.results?.count ?? 0))
        guard let lines=request.results,!Task.isCancelled else{return nil}
        guard DocumentViewer.observed(file,pid:viewer) else{return nil}
        func map(_ r:CGRect)->CGRect{
            CGRect(x:frame.minX+r.minX*frame.width,y:frame.minY+(1-r.maxY)*frame.height,width:r.width*frame.width,height:r.height*frame.height)
        }
        let visible=lines.prefix(150).map{map($0.boundingBox)}
        let candidates=highlights.indices.filter{$0>after}
        for idx in candidates{
            let quote=highlights[idx]
            let found=lines.compactMap{line->(CGRect,Double)? in
                guard let reading=line.topCandidates(1).first else{return nil}
                let score=match(reading.string,quote)
                return score>0.68 ? (line.boundingBox,score):nil
            }.sorted{$0.1>$1.1}
            trace("matches "+String(found.count))
            guard let (r,score)=found.first,!found.dropFirst().contains(where:{$0.1==score}) else{continue}
            let box=map(r)
            return Site(window:window.windowID,origin:frame.origin,box:box.insetBy(dx:-6,dy:-5),quote:quote,index:idx,occupied:visible)
        }
        return nil
    }
}
