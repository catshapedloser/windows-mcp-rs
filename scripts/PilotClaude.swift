// Only invoked from an explicit button in the companion. The interactive
// terminal runs the official client and owns all authentication and messages.
import Foundation
import Darwin
let executable=URL(fileURLWithPath:CommandLine.arguments[0]).resolvingSymlinksInPath()
let core=executable.deletingLastPathComponent().appendingPathComponent("PilotCore").path
let params=[core,"--open-claude"].map{strdup($0)}+[nil]
params.withUnsafeBufferPointer{args in
    _=execv(core,UnsafeMutablePointer(mutating:args.baseAddress!))
}
fputs("Open CircuitPaw Pilot again.\n",stderr)
exit(1)
