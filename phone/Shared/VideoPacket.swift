import Foundation

/// A single AVCC sample. Include parameter sets on each random access point.
/// No timestamps from different machines are ever subtracted for latency.
struct VideoPacket:Sendable{
    let sequence:UInt64
    let width:Int,height:Int
    let sps:Data,pps:Data,body:Data
    var keyframe:Bool{!sps.isEmpty}
    var size:Int{16+sps.count+pps.count+body.count}
    var bytes:Data{
        var result=Data(capacity:size)
        append(to:&result)
        return result
    }
    func append(to result:inout Data){
        result.pilotAppend(sequence)
        result.pilotAppend(UInt16(width));result.pilotAppend(UInt16(height))
        result.pilotAppend(UInt16(sps.count));result.pilotAppend(UInt16(pps.count))
        result.append(sps);result.append(pps);result.append(body)
    }
    static func read(_ data:Data)->VideoPacket?{
        guard data.count>20,data.count<=LinkPacket.frame.maxLength,
              let seq=data.pilotRead(UInt64.self,0),
              let width=data.pilotRead(UInt16.self,8),let height=data.pilotRead(UInt16.self,10),
              (2...4096).contains(width),(2...4096).contains(height),
              let a=data.pilotRead(UInt16.self,12),let b=data.pilotRead(UInt16.self,14),
              (a==0)==(b==0),a<=4096,b<=4096 else{return nil}
        let cut=16+Int(a),start=cut+Int(b)
        guard start+4<data.count else{return nil}
        let i=data.startIndex
        return .init(sequence:seq,width:Int(width),height:Int(height),
            sps:data[(i+16)..<(i+cut)],pps:data[(i+cut)..<(i+start)],body:data[(i+start)...])
    }
}
