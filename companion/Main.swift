import AppKit
import AVFoundation
import Speech
@main
struct Pilot {
    @MainActor static func main(){
        if CommandLine.arguments.contains("--self-test"){
            // Never attach a diagnostic run to a live session.
            guard let base=ProcessInfo.processInfo.environment["PILOT_STATE_DIR"],base.hasPrefix("/"),
                  ProcessInfo.processInfo.environment["PILOT_SOCKET"]==base+"/live.sock",
                  !FileManager.default.fileExists(atPath:base+"/live.sock"),
                  !FileManager.default.fileExists(atPath:base+"/config.toml"),
                  !FileManager.default.fileExists(atPath:base+"/sample"),
                  !FileManager.default.fileExists(atPath:base+"/exports"),
                  let attrs=try? FileManager.default.attributesOfItem(atPath:base),
                  (attrs[.type] as? FileAttributeType) == .typeDirectory,
                  (attrs[.posixPermissions] as? NSNumber)?.intValue == 0o700 else{
                fputs("Self test needs an empty, private PILOT_STATE_DIR and its own PILOT_SOCKET.\n",stderr)
                exit(64)
            }
        }
        let app=NSApplication.shared
        app.setActivationPolicy(.accessory)
        if CommandLine.arguments.contains("--recent-run-health"){
            Task{@MainActor in
                guard let data=await RunHealth.report() else{exit(2)}
                FileHandle.standardOutput.write(data+Data([10]));exit(0)
            }
            app.run()
            return
        }
        if let flag=CommandLine.arguments.firstIndex(of:"--recent-runs-export"),flag+1<CommandLine.arguments.count{
            let file=URL(fileURLWithPath:CommandLine.arguments[flag+1])
            Task{@MainActor in
                guard let data=await RunHealth.export(),
                      FileManager.default.createFile(atPath:file.path,contents:data,attributes:[.posixPermissions:0o600])
                else{exit(2)}
                exit(0)
            }
            app.run()
            return
        }
        if CommandLine.arguments.contains("--phone-health") {
            // One account-free result for support. Never print a name,
            // address, port, invitation or keychain identifier.
            let pairing=PhoneBookmark(PilotWire.directory)
            var state=pairing.readiness
            if pairing.enabled {
                if let saved=pairing.read(){
                    state=PhoneHost.meshAddress()==saved.address ? .ready:.waitingForNetwork
                }else{state=pairing.readiness}
            }
            print(state.rawValue)
            return
        }
        if CommandLine.arguments.contains("--preflight") {
            // One read-only check. Never ask the OS to grant a permission or
            // install a model. No windows, background process, or user data.
            Task { @MainActor in
                let locales = await SpeechTranscriber.installedLocales
                let screen = NSScreen.screens.first
                let result: [String: Any] = [
                    "capture": CGPreflightScreenCaptureAccess(),
                    "accessibility": AXIsProcessTrusted(),
                    "microphone": AVCaptureDevice.authorizationStatus(for: .audio) == .authorized,
                    "speech": SpeechTranscriber.isAvailable && locales.contains {
                        $0.identifier.replacingOccurrences(of: "_", with: "-") == "en-US"
                    },
                    "writing": LocalWriter.available,
                    "width": Int(screen?.frame.width ?? 0),
                    "height": Int(screen?.frame.height ?? 0),
                    "refresh": screen?.maximumFramesPerSecond ?? 0
                ]
                guard let bytes = try? JSONSerialization.data(withJSONObject: result, options: [.sortedKeys]) else {exit(1)}
                FileHandle.standardOutput.write(bytes + Data([10]))
                exit(0)
            }
            app.run()
            return
        }
        let delegate=Controller()
        app.delegate=delegate
        withExtendedLifetime(delegate){app.run()}
    }
}
