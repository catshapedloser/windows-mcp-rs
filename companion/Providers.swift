import AppKit

/// Local choices and status only. No provider passwords, prompt history or
/// login files are stored here. A warm route does not receive user input.
@MainActor final class Providers {
    enum Startup:String,Codable {case ask,local,automatic}
    enum State:Equatable {case idle,checking,available,unavailable(String)}
    enum Offer {case none, invitation, held(String, Date)}
    struct Choice:Codable {
        var startup:Startup = .automatic
        var model="",effort="",priority="speed"
        var modeRevision:Int?=1
        var preference:[String:Any]{["model":model,"effort":effort,"priority":priority]}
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
        if !choice.model.isEmpty || !choice.effort.isEmpty || choice.priority != "speed"{
            app.wire.send(["kind":"preference","preference":choice.preference])
        }
        app.models.checkOtherAgents()
        switch choice.startup{
        case .local:break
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
        guard choice.startup == .automatic,app.agent == .local,app.companionAttached,
              app.connected,!app.presence.held,app.readerCount==0,
              !app.diagnostics.enabled || app.diagnostics.planTest || app.diagnostics.livePhoneTest
              else{return}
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
    func localOnly(){
        if providers.hasOffer || showingAgent {shelf.clear()}
        providers.local()
        agentMode(.local)
        wire.send(["kind":"codex","on":false])
        update("On this Mac","Local controls")
        idle()
    }
    func enableChat(sendHeld:Bool=false){
        guard connected,!presence.held,workSession.phase.available ||
            (phone.host.linked && phone.access == .tasks && providers.choice.startup == .automatic)
            else {update("Not connected","Check Pilot");return}
        guard !agent.connected else{return}
        let presented=providers.hasOffer
        let question=providers.take()
        if presented{shelf.clear()}
        agentMode(.connecting)
        update("Connecting","Your ChatGPT plan")
        hud.react(.thinking)
        wire.send(["kind":"codex","on":true])
        if sendHeld,let question{
            wire.send(["kind":"ask_held","text":question])
        }
    }
    var idleLabel:String{
        if agent.connected{return providers.currentName + " · " + payer.product}
        if readerCount>0{return "Agent listening"}
        if providers.state == .available{return "ChatGPT ready"}
        return "On this Mac"
    }
}
