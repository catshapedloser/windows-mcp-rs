import AppKit

/// Standalone preview of the production card. Doesn't start an engine,
/// record a screen, click another app, or request system permission.
@main struct AccessPreview{
    @MainActor static func main() throws{
        let args=CommandLine.arguments
        let ns=NSApplication.shared
        ns.setActivationPolicy(.accessory)
        guard args.count>=2 else{exit(64)}
        let target=URL(fileURLWithPath:args[1],isDirectory:true)
        guard let bundle=Bundle(url:target),["com.circuitpaw.pilot.phone","com.circuitpaw.pilot"].contains(bundle.bundleIdentifier ?? "") else{exit(65)}
        let card=AccessCard()
        card.configure(target,heading:"Screen Recording")
        card.onDismiss={ns.terminate(nil)}
        let file=(card.badge.item().item as? URL)?.standardizedFileURL.path
        guard file==target.standardizedFileURL.path,card.level == .floating,!card.hidesOnDeactivate,!card.canBecomeKey else{exit(66)}
        if args.count==3{
            let b=card.face.bounds
            let rep=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:Int(b.width)*2,pixelsHigh:Int(b.height)*2,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0)!
            rep.size=b.size;card.face.displayIfNeeded();card.face.cacheDisplay(in:b,to:rep)
            try rep.representation(using:.png,properties:[:])!.write(to:URL(fileURLWithPath:args[2]))
            print("Verified app URL and nonactivating panel")
            return
        }
        guard bundle.bundleIdentifier=="com.circuitpaw.pilot.phone",target.standardizedFileURL.path==FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Applications/Pilot for iPhone.app").path else{exit(67)}
        let settings=NSRunningApplication.runningApplications(withBundleIdentifier:"com.apple.systempreferences")
        guard settings.contains(where:{$0.isActive}) else{exit(68)}
        card.present()
        Timer.scheduledTimer(withTimeInterval:2,repeats:true){_ in
            Task{@MainActor in
                if !card.isVisible || !settings.contains(where:{!$0.isTerminated && !$0.isHidden}){ns.terminate(nil);return}
                card.followSettings()
            }
        }
        withExtendedLifetime(card){ns.run()}
    }
}
