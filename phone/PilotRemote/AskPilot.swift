import AppIntents
import Foundation

/// "Hey Siri, ask Pilot", the Action button and Shortcuts. With no words it opens Pilot
/// already listening; a shortcut may hand it the words.
struct AskPilot:AppIntent{
    static let title:LocalizedStringResource="Ask Pilot"
    static let description=IntentDescription("Open Pilot and say what you want done.")
    static let supportedModes:IntentModes = .foreground
    @Parameter(title:"Request") var request:String?

    @MainActor func perform() async throws -> some IntentResult{
        Asked.waiting=(request ?? "",Date())
        NotificationCenter.default.post(name:.pilotAsked,object:nil)
        return .result()
    }
}

struct PilotShortcuts:AppShortcutsProvider{
    static var appShortcuts:[AppShortcut]{
        AppShortcut(intent:AskPilot(),
                    phrases:["Ask \(.applicationName)","Talk to \(.applicationName)",
                             "Hey \(.applicationName)","OK \(.applicationName)","Hi \(.applicationName)"],
                    shortTitle:"Ask Pilot",systemImageName:"mic.fill")
    }
}
