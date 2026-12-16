import AppKit

@MainActor extension GuideDeck {
    func caption(_ words:String,final:Bool,hub:Glass){
        guard let top=NSScreen.screens.first?.frame.maxY else{return}
        let at=CGPoint(x:hub.frame.midX,y:top-hub.frame.maxY-2)
        // Keep the most recent words in view, even on long directions.
        let live=String(words.suffix(128))
        let item:[String:Any]=["shape":"bubble","text":live,"tag":"pilot.speech","replace_tag":true,
            "x":at.x,"y":at.y,"ttl_ms":final ? 1450:2400]
        _=apply([item],home:at)
    }
    func endCaption(){
        if marks.contains(where:{$0.tag=="pilot.speech"}){
            _=apply([["shape":"clear","clear_tag":"pilot.speech"]],home:.zero)
        }
    }
}
