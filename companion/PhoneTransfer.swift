import AppKit
import Darwin

/// Optional direct installation route for a developer-paired iPhone.
/// A private, one-use file is staged outside the application bundle. The
/// six digit bookmark is not a password and cannot recreate the invitation.
/// The normal Mac controls, lock handling and End link button stay active.
@MainActor extension Controller {
    func preparePairedPhoneIfRequested(){
        let args=CommandLine.arguments
        guard let flag=args.firstIndex(of:"--prepare-paired-iphone"),args.count==flag+3,!phone.pairing.saved else{return}
        let name=args[flag+1]
        let dest=URL(fileURLWithPath:args[flag+2],isDirectory:true).standardizedFileURL
        var info=stat()
        guard name.range(of:"^[a-zA-Z0-9 ]{1,36}$",options:.regularExpression) != nil,
              args[flag+2].hasPrefix("/"),lstat(dest.path,&info)==0,info.st_uid==getuid(),
              info.st_mode & S_IFMT == S_IFDIR,info.st_mode & 0o077 == 0 else{return}
        let output=dest.appendingPathComponent("phone.pilot")
        guard !FileManager.default.fileExists(atPath:output.path) else{return}
        Task{[weak self] in
            for _ in 0..<240{
                try? await Task.sleep(for:.milliseconds(50))
                guard let app=self,!app.presence.held else{return}
                if app.connected,app.companionAttached,app.workSession.phase.available{break}
            }
            guard let app=self,app.companionAttached,app.connected,app.workSession.phase.available,!app.phone.host.open,!app.presence.held else{return}
            app.phone.start(app,mode:.tasks,detail:.responsive,preparedName:name)
            for _ in 0..<200{
                try? await Task.sleep(for:.milliseconds(50))
                guard app.phone.host.open,!app.presence.held else{return}
                if let ticket=app.phone.host.offer,app.phone.host.pairing == .pairedPhone{
                    do{
                        let data=try JSONEncoder().encode([ticket])
                        try data.write(to:output,options:.withoutOverwriting)
                        try FileManager.default.setAttributes([.posixPermissions:0o600],ofItemAtPath:output.path)
                        guard Invitation.delivered(try Data(contentsOf:output)).first?.id==ticket.id else{throw CocoaError(.fileWriteUnknown)}
                        app.status.button?.toolTip="Pilot is ready for your paired iPhone. End the link in Devices."
                        app.update("iPhone ready","Device code "+ticket.displayNumber)
                        app.hud.react(.done)
                        app.idle()
                    }catch{app.phone.end("Couldn’t prepare the iPhone link.")}
                    return
                }
            }
            app.phone.end("No response from Tailscale.")
        }
    }
}
