import AppKit

/// Local choices and status only. No provider passwords, prompt history or
/// login files are stored here. A warm route does not receive user input.
@MainActor final class Providers {
    enum Startup:String,Codable {case ask,local,automatic}
    enum State:Equatable {case idle,checking,available,unavailable(String)}
    enum Offer {case none, invitation, held(String, Date)}
    struct Choice:Codable {
        var startup:Startup = .automatic
        var model="",effort="",priority="speed",billing="auto",provider=""
        var modeRevision:Int?=1
        var preference:[String:Any]{
            var dict:[String:Any]=["model":model,"effort":effort,"priority":priority,"billing":billing]
            if !provider.isEmpty{dict["provider"]=provider}
            return dict
        }
        enum CodingKeys:String,CodingKey{case startup,model,effort,priority,billing,provider,modeRevision}
        init(){}
        init(from decoder:Decoder) throws {
            let c=try decoder.container(keyedBy:CodingKeys.self)
            startup=(try? c.decode(Startup.self,forKey:.startup)) ?? .automatic
            model=(try? c.decode(String.self,forKey:.model)) ?? ""
            effort=(try? c.decode(String.self,forKey:.effort)) ?? ""
            priority=(try? c.decode(String.self,forKey:.priority)) ?? "speed"
            billing=(try? c.decode(String.self,forKey:.billing)) ?? "auto"
            provider=(try? c.decode(String.self,forKey:.provider)) ?? ""
            modeRevision=try? c.decode(Int.self,forKey:.modeRevision)
        }
    }
    private static var url:URL {PilotWire.directory.appendingPathComponent("provider-choice.json")}
    private(set) var choice: Choice
    private(set) var state = State.idle
    private(set) var offer = Offer.none
    private var invitation:DispatchWorkItem?
    var hasOffer:Bool{if case .none=offer{return false};return true}
    var currentName="Auto"
    init(){
        if let bytes=try? Data(contentsOf:Self.url),bytes.count<8192,let saved=try? JSONDecoder().decode(Choice.self,from:bytes){
            choice=saved
            // Preview 6402 persisted the provider's balanced default during
            // first connection even if the user never touched the picker.
            if saved.modeRevision==nil && saved.startup == .automatic && saved.model.isEmpty && saved.effort.isEmpty && saved.priority=="balanced"{
                choice.priority="speed"
            }
            choice.modeRevision=1
        }else{
            choice=Choice()
            let args=CommandLine.arguments
            if args.contains("--self-test") && args.contains("--provider-test"){choice.startup = .ask}
        }
    }
    @discardableResult
    func save(_ mode:Startup?=nil,model:[String:Any]?=nil)->Bool{
        var next=choice
        if let mode{next.startup=mode}
        if let model{
            next.model = model["model"] as? String ?? ""
            next.effort = model["effort"] as? String ?? ""
            next.priority = model["priority"] as? String ?? "speed"
            if let b = model["billing"] as? String, !b.isEmpty {
                next.billing = b
            }
            if let p = model["provider"] as? String {
                next.provider = p
            }
        }
        do{
            let raw=try JSONEncoder().encode(next)
            try raw.write(to:Self.url,options:.atomic)
            choice=next
            return true
        }catch{return false}
    }
    func start(_ app:Controller){
        guard !app.presence.held,app.connected else{return}
        if !choice.model.isEmpty || !choice.effort.isEmpty || choice.priority != "speed" || choice.billing != "auto" || !choice.provider.isEmpty{
            app.wire.send(["kind":"preference","preference":choice.preference])
        }
        app.models.checkOtherAgents()
        switch choice.startup{
        case .local:
            if app.models.hasVerifiedLocalModel || choice.provider == "local" {
                app.useLocalModel()
            }
        case .automatic: app.enableChat()
        case .ask:
            state = .checking
            app.wire.send(["kind":"codex","on":true,"standby":true])
        }
    }
    /// Retry only an unused connection. Never replay an instruction whose
    /// delivery or side effects are uncertain.
    private var lastAttempt:ContinuousClock.Instant?
    func prepareForRequest(_ app:Controller) {
        guard app.agent == .local,app.companionAttached,
              app.connected,!app.presence.held,app.readerCount==0,
              !app.diagnostics.enabled || app.diagnostics.planTest || app.diagnostics.livePhoneTest
              else{return}
        if choice.startup == .local {
            guard app.models.hasVerifiedLocalModel || choice.provider == "local" else{return}
            if let lastAttempt,lastAttempt.duration(to:.now) < .seconds(4){return}
            lastAttempt = .now
            app.useLocalModel()
            return
        }
        guard choice.startup == .automatic else{return}
        if let lastAttempt,lastAttempt.duration(to:.now) < .seconds(4){return}
        lastAttempt = .now
        app.enableChat()
    }
    func clear(){
        invitation?.cancel()
        invitation=nil
        offer = .none
    }
    func offline(_ reason:String){
        state = .unavailable(reason)
    }
    func local(){
        clear();state = .idle
        _=save(.local)
    }
    func discovered(_ app:Controller, _ packet:[String:Any]){
        guard !app.agent.connected else{return}
        switch packet["state"] as? String{
        case "ready":
            state = .available
            app.models.detected(true)
            if !hasOffer && !app.shelf.hasContent && !app.entry.isVisible && !app.isListening && app.readerCount==0 && choice.startup == .ask {
                present(app,nil)
            }
        case "offline":
            let why=packet["detail"] as? String ?? "Check Codex"
            offline(why)
            app.models.detected(false)
            if !app.shelf.isVisible && !app.isListening {app.update("Local controls",why)}
        case "connecting":state = .checking
        default:break
        }
    }
    func present(_ app:Controller,_ text:String?){
        guard app.visible,app.workSession.phase.available,!app.presence.held else{return}
        clear()
        let panel=app.shelf
        if let text{
            offer = .held(text,Date().addingTimeInterval(45))
            app.update("Not sent","Choose an agent")
            panel.showText("Ask ChatGPT?", "Use your plan for this and future requests",text,action:false)
        }else{
            offer = .invitation
            app.update("Ready",currentName+" available")
            panel.showText("ChatGPT is signed in","Say “Use ChatGPT” or choose below.",
                "Pilot can use your plan for requests it can’t handle here. It will reconnect next time. Audio stays on this Mac. You can switch back to local anytime.",action:false)
        }
        panel.left.isHidden=false
        panel.left.label(" Stay local",icon:"desktopcomputer")
        panel.left.run={ [weak app] in app?.localOnly() }
        panel.right.isHidden=false
        panel.right.label(text == nil ? " Use ChatGPT":" Ask and connect",icon:"arrow.up.circle.fill",tint:.pilotSky)
        panel.right.run={ [weak app] in app?.enableChat(sendHeld:text != nil) }
        app.presentShelf()
        let timer=DispatchWorkItem { [weak self,weak app] in
            guard let self,let app,self.hasOffer else{return}
            self.clear();app.shelf.clear();app.idle()
        }
        invitation=timer
        DispatchQueue.main.asyncAfter(deadline:.now()+(text == nil ? 18:45),execute:timer)
    }
    func take()->String?{
        defer{clear()}
        guard case let .held(text,until)=offer,Date()<until else{return nil}
        return text
    }
}

@MainActor extension Controller{
    func useLocalModel(){
        guard connected,!presence.held else{update("Pilot paused","Resume first");return}
        if providers.hasOffer || showingAgent {shelf.clear()}
        let localKey = "holo4"
        let pref:[String:Any] = [
            "provider":"local",
            "model":localKey,
            "effort":"",
            "priority":providers.choice.priority,
            "billing":"auto"
        ]
        _=providers.save(.local,model:pref)
        if models.hasVerifiedLocalModel || providers.choice.provider == "local" || providers.choice.startup == .local {
            wire.send(["kind":"codex","on":true,"preference":pref])
            update("Connecting local model","On this Mac")
        } else {
            providers.local()
            agentMode(.local)
            wire.send(["kind":"codex","on":false])
            update("On this Mac","No local model installed")
            idle()
        }
    }
    func localOnly(){
        if models.hasVerifiedLocalModel {
            useLocalModel()
            return
        }
        if providers.hasOffer || showingAgent {shelf.clear()}
        providers.local()
        agentMode(.local)
        wire.send(["kind":"codex","on":false])
        update("On this Mac","Local controls")
        idle()
    }
    func enableChat(sendHeld:Bool=false,preference:[String:Any]?=nil,sendInstruction:String?=nil){
        guard connected,!presence.held,workSession.phase.available ||
            (phone.host.linked && phone.access == .tasks && providers.choice.startup == .automatic)
            else {update("Not connected","Check Pilot");return}
        if let preference {
            _=providers.save(.automatic,model:preference)
        } else {
            _=providers.save(.automatic)
        }
        let activePref = preference ?? providers.choice.preference
        let question = sendInstruction ?? (sendHeld ? providers.take() : nil)
        if agent.connected {
            wire.send(["kind":"preference","preference":activePref])
            if let question, !question.isEmpty {
                wire.send(["kind":"ask_held","text":question])
            }
            return
        }
        let presented=providers.hasOffer
        if presented{shelf.clear()}
        agentMode(.connecting)
        let label = providerLabel(for: activePref)
        update("Connecting",label)
        hud.react(.thinking)
        wire.send(["kind":"codex","on":true,"preference":activePref])
        if let question, !question.isEmpty {
            wire.send(["kind":"ask_held","text":question])
        }
    }
    private func providerLabel(for pref:[String:Any])->String{
        let provider=(pref["provider"] as? String ?? "").lowercased()
        let model=(pref["model"] as? String ?? "").lowercased()
        let billing=(pref["billing"] as? String ?? "auto").lowercased()
        let name:String
        if provider=="claude" || model.hasPrefix("claude-"){name="Claude"}
        else if provider=="gemini" || model.hasPrefix("gemini-"){name="Gemini"}
        else if provider=="local" || model.hasPrefix("holo"){name="Holo4"}
        else{name="ChatGPT"}
        switch billing{
        case "api":return "\(name) API key"
        case "plan":return "\(name) plan"
        default:return name
        }
    }
    var idleLabel:String{
        if agent.connected{return providers.currentName + " · " + payer.product}
        if readerCount>0{return "Agent listening"}
        if providers.state == .available{return "ChatGPT ready"}
        return "On this Mac"
    }
}
