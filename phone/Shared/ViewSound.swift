import Foundation

/// The computer's sound on the phone: mono 16-bit samples, about 48 KB a second.
enum ViewSound{
    static let rate=24_000
    static let most=16_384
    /// Silence is not sent. Long buffers go in pieces the link accepts.
    static func pack(_ samples:UnsafeBufferPointer<Float32>)->[Data]{
        let pcm=samples.map{Int16(max(-1,min(1,$0.isFinite ? $0:0))*32767).littleEndian}
        guard pcm.contains(where:{$0 != 0}) else{return []}
        let all=pcm.withUnsafeBufferPointer{Data(buffer:$0)}
        return stride(from:0,to:all.count,by:most).map{all.subdata(in:$0..<min($0+most,all.count))}
    }
    static func unpack(_ bytes:Data)->[Float32]{
        let count=bytes.count/2
        return bytes.withUnsafeBytes{raw in
            (0..<count).map{Float32(Int16(littleEndian:raw.loadUnaligned(fromByteOffset:$0*2,as:Int16.self)))/32767}
        }
    }
}
