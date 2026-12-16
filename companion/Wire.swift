import Foundation
import Darwin

/// Local duplex socket only. Neither cloud audio nor a bearer token is needed by the panel.
final class PilotWire: @unchecked Sendable {
    private let lock = NSLock()
    private var fd: Int32 = -1
    private let reads = DispatchQueue(label: "pilot.ui.read", qos: .userInitiated)
    var receive: ([String:Any]) -> Void = { _ in }
    var disconnected: () -> Void = {}
    static var phoneOnly:Bool{ Bundle.main.object(forInfoDictionaryKey:"CPPhoneCompanion") as? Bool == true }
    static let directory:URL = {
        if let dir=ProcessInfo.processInfo.environment["PILOT_STATE_DIR"],dir.hasPrefix("/") {
            return URL(fileURLWithPath:dir,isDirectory:true)
        }
        let folder=FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/CircuitPaw Pilot", isDirectory:true)
        return phoneOnly ? folder.appendingPathComponent("Phone",isDirectory:true):folder
    }()
    static let path = ProcessInfo.processInfo.environment["PILOT_SOCKET"] ?? directory.appendingPathComponent("live.sock").path

    @discardableResult func connect(_ path: String = PilotWire.path) -> Bool {
        var address = sockaddr_un()
        let bytes = Array(path.utf8CString)
        guard bytes.count <= MemoryLayout.size(ofValue:address.sun_path) else {return false}
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of:&address.sun_path){ $0.copyBytes(from:bytes.map{UInt8(bitPattern:$0)}) }
        let sock = socket(AF_UNIX,SOCK_STREAM,0)
        guard sock >= 0 else {return false}
        var yes:Int32=1
        setsockopt(sock,SOL_SOCKET,SO_NOSIGPIPE,&yes,socklen_t(MemoryLayout.size(ofValue:yes)))
        let ok = withUnsafePointer(to:&address){ p in
            p.withMemoryRebound(to:sockaddr.self,capacity:1){Darwin.connect(sock,$0,socklen_t(MemoryLayout<sockaddr_un>.size))}
        }
        var uid:uid_t=0, gid:gid_t=0
        guard ok==0, getpeereid(sock,&uid,&gid)==0, uid==getuid() else {Darwin.close(sock);return false}
        lock.lock()
        guard fd < 0 else {lock.unlock();Darwin.close(sock);return true}
        fd=sock
        lock.unlock()
        reads.async { [weak self] in self?.readLoop(sock) }
        return true
    }
    private func readLoop(_ sock:Int32) {
        defer {
            lock.lock()
            if fd==sock {fd = -1}
            Darwin.close(sock)
            lock.unlock()
            disconnected()
        }
        var incoming=Data()
        var chunk=[UInt8](repeating:0,count:4096)
        while true {
            let n=Darwin.read(sock,&chunk,chunk.count)
            if n<0 && errno==EINTR {continue}
            if n<=0 {return}
            incoming.append(contentsOf:chunk.prefix(n))
            while let end=incoming.firstIndex(of:10){
                let line=incoming.prefix(upTo:end)
                if let packet=try? JSONSerialization.jsonObject(with:line) as? [String:Any] {receive(packet)}
                incoming.removeSubrange(...end)
            }
            if incoming.count>65536{return}
        }
    }
    func send(_ packet:[String:Any]){
        guard var data=try? JSONSerialization.data(withJSONObject:packet),data.count<8192 else{return}
        data.append(10)
        lock.lock();defer{lock.unlock()}
        guard fd>=0 else{return}
        data.withUnsafeBytes{bytes in
            var pos=0
            while pos<bytes.count {
                let n=Darwin.send(fd,bytes.baseAddress!.advanced(by:pos),bytes.count-pos,MSG_DONTWAIT)
                if n<0 && errno==EINTR {continue}
                if n<=0 {shutdown(fd,SHUT_RDWR);return}
                pos+=n
            }
        }
    }
    func close(){lock.lock();if fd>=0{shutdown(fd,SHUT_RDWR)};lock.unlock()}
}
