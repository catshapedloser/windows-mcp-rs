import Foundation

/// "Pilot stop": the kill switch. Work stops and the microphone closes, the
/// wait for "Hey Pilot" included, until she turns it on again. A plain "stop"
/// only stops the work, so it is not here.
enum KillSwitch{
    private static let phrases:Set<String>=[
        "pilot stop","stop pilot","pilot stop listening","stop listening","pilot off",
        "pilot go to sleep","go to sleep pilot","pilot mic off","mic off","kill switch",
    ]

    /// True only when the whole sentence is one of the phrases.
    static func heard(_ text:String)->Bool{
        var words=text.lowercased().split{!$0.isLetter}.map(String.init)
        while let first=words.first,["hey","ok","okay","hi"].contains(first){words.removeFirst()}
        while let last=words.last,["now","please"].contains(last){words.removeLast()}
        return phrases.contains(words.joined(separator:" "))
    }
}
