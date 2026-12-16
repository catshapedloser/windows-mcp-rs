import AppKit
import Foundation
@main struct SessionProbe{
    @MainActor static func main(){
        NSApplication.shared.setActivationPolicy(.accessory)
        Task { @MainActor in
            do {try await run();NSApp.terminate(nil)}catch{print("session test failed",error.localizedDescription);exit(1)}
        }
        NSApp.run()
    }
    @MainActor static func run()async throws{
        let dir=PilotWire.directory
        let peers=Peer.read(from:dir)
        guard let profile=peers.first else{throw CocoaError(.fileReadNoSuchFile)}
        try Peer.writeIndex(peers,to:dir)
        let link=PeerLink(profile,dir:dir)
        link.changed={ state in print("peer",String(describing:state));fflush(stdout) }
        link.toggle()
        for _ in 0..<160 where link.state == .connecting{try await Task.sleep(for:.milliseconds(100))}
        guard link.state == .online else{throw CocoaError(.executableNotLoadable)}
        let wire=PilotWire()
        guard wire.connect() else{link.close();throw CocoaError(.executableNotLoadable)}
        wire.send(["kind":"refresh_peers"])
        for _ in 0..<500 {
            let exists={ (name:String) in FileManager.default.fileExists(atPath:dir.appendingPathComponent(name).path) }
            if exists("brake"){ link.control("stop");try? FileManager.default.removeItem(at:dir.appendingPathComponent("brake")) }
            if exists("resume"){link.control("resume");try? FileManager.default.removeItem(at:dir.appendingPathComponent("resume")) }
            if exists("finish"){break}
            try await Task.sleep(for:.milliseconds(30))
        }
        link.close()
        for _ in 0..<50 where link.state == .closing{try await Task.sleep(for:.milliseconds(100))}
        wire.close()
        guard link.state == .offline else{throw CocoaError(.userCancelled)}
    }
}
