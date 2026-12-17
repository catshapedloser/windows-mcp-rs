// A stand-in phone for the Remote view. It joins with a short-lived test
// invitation from stdin, decodes the real picture and keeps one frame a second
// in the folder it is given, so the view can be looked at without a phone.
import Network
import Foundation
import VideoToolbox
import CoreImage
import UniformTypeIdentifiers
import ImageIO

private final class Eyes{
    private let folder:URL
    private var format:CMVideoFormatDescription?
    private var session:VTDecompressionSession?
    private var saved=Set<Int>()
    private(set) var frames=0
    private let began=ProcessInfo.processInfo.systemUptime
    init(_ folder:URL){self.folder=folder}

    func see(_ packet:VideoPacket){
        if packet.keyframe{open(packet)}
        guard let session,let format else{return}
        var block:CMBlockBuffer?
        let count=packet.body.count
        guard CMBlockBufferCreateWithMemoryBlock(allocator:nil,memoryBlock:nil,blockLength:count,blockAllocator:nil,customBlockSource:nil,offsetToData:0,dataLength:count,flags:0,blockBufferOut:&block)==noErr,
              let block,packet.body.withUnsafeBytes({CMBlockBufferReplaceDataBytes(with:$0.baseAddress!,blockBuffer:block,offsetIntoDestination:0,dataLength:count)})==noErr else{return}
        var sample:CMSampleBuffer?,size=count
        guard CMSampleBufferCreateReady(allocator:nil,dataBuffer:block,formatDescription:format,sampleCount:1,sampleTimingEntryCount:0,sampleTimingArray:nil,sampleSizeEntryCount:1,sampleSizeArray:&size,sampleBufferOut:&sample)==noErr,let sample else{return}
        VTDecompressionSessionDecodeFrame(session,sampleBuffer:sample,flags:[],infoFlagsOut:nil){status,_,image,_,_ in
            guard status==noErr,let image else{return}
            self.keep(image)
        }
    }
    private func open(_ packet:VideoPacket){
        let sps=[UInt8](packet.sps),pps=[UInt8](packet.pps)
        var made:CMVideoFormatDescription?
        let status=sps.withUnsafeBufferPointer{a in pps.withUnsafeBufferPointer{b->OSStatus in
            var pointers=[a.baseAddress!,b.baseAddress!],sizes=[sps.count,pps.count]
            return CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator:nil,parameterSetCount:2,parameterSetPointers:&pointers,parameterSetSizes:&sizes,nalUnitHeaderLength:4,formatDescriptionOut:&made)
        }}
        guard status==noErr,let made else{return}
        if let session,VTDecompressionSessionCanAcceptFormatDescription(session,formatDescription:made){format=made;return}
        session=nil
        var fresh:VTDecompressionSession?
        VTDecompressionSessionCreate(allocator:nil,formatDescription:made,decoderSpecification:nil,imageBufferAttributes:[kCVPixelBufferPixelFormatTypeKey:kCVPixelFormatType_32BGRA] as CFDictionary,outputCallback:nil,decompressionSessionOut:&fresh)
        session=fresh;format=made
    }
    private func keep(_ image:CVPixelBuffer){
        frames+=1
        let second=Int(ProcessInfo.processInfo.systemUptime-began)
        // The newest picture of each second stands for it.
        let picture=CIImage(cvPixelBuffer:image)
        guard let drawn=CIContext().createCGImage(picture,from:picture.extent),
              let file=CGImageDestinationCreateWithURL(folder.appendingPathComponent(String(format:"view-%02d.png",second)) as CFURL,UTType.png.identifier as CFString,1,nil) else{return}
        CGImageDestinationAddImage(file,drawn,nil)
        if CGImageDestinationFinalize(file),saved.insert(second).inserted{
            print("second",second,"picture",CVPixelBufferGetWidth(image),"x",CVPixelBufferGetHeight(image))
        }
    }
}

@main struct ViewProbe{
    static func main(){
        setvbuf(stdout,nil,_IOLBF,0)
        guard CommandLine.arguments.count>1,
              let envelope=try? JSONSerialization.jsonObject(with:FileHandle.standardInput.readDataToEndOfFile()) as? [String:Any],
              let code=envelope["invitation"] as? String,let ticket=Invitation.decode(code),
              ticket.name=="Pilot Lab" else{exit(3)}
        let eyes=Eyes(URL(fileURLWithPath:CommandLine.arguments[1],isDirectory:true))
        let client=PilotLink.phone(ticket)
        var said="",answer="",sounds=0,samples=0
        let ask=CommandLine.arguments.count>2 ? CommandLine.arguments[2]:""
        client.start(state:{state in
            switch state{
            case .online:
                client.send(.join,Data("pilot/1".utf8))
                // The computer's sound, turned on the way the phone's button does.
                DispatchQueue.main.asyncAfter(deadline:.now()+7){client.send(.view,Data([RemoteViewRequest.soundOn.rawValue]))}
                // A request typed on the phone, once the picture is up.
                if ask.count>0{DispatchQueue.main.asyncAfter(deadline:.now()+4){print("asking:",ask);client.send(.request,Data(ask.utf8))}}
            case .closed:print("closed");exit(0)
            default:break
            }
        },receive:{kind,body in
            if kind == .status,let s=try? JSONDecoder().decode(RemoteStatus.self,from:body){
                let line="media \(s.media) screen \(s.screen ?? "only one") aspect \(s.aspect)"
                if line != said{said=line;print("status",line)}
                let heard="\(s.state) | \(s.activity) | \(s.model) | \(s.reply.prefix(160))"
                if !ask.isEmpty,heard != answer{answer=heard;print("agent",heard)}
            }
            if kind == .sound{sounds+=1;samples+=ViewSound.unpack(body).count;if sounds==1{print("sound arrived")}}
            if kind == .frame,let packet=VideoPacket.read(body){
                var reply=Data();reply.pilotAppend(packet.sequence);client.send(.credit,reply)
                eyes.see(packet)
            }
        })
        DispatchQueue.main.asyncAfter(deadline:.now()+(ask.isEmpty ? 36:80)){print("frames",eyes.frames,"sound packets",sounds,"seconds of sound",Double(samples)/Double(ViewSound.rate));exit(0)}
        dispatchMain()
    }
}
