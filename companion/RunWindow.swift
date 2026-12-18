import AppKit
import SwiftUI

@MainActor final class RunWindow {
    private var window:NSWindow?
    func present(){
        let panel=window ?? NSWindow(contentRect:NSRect(x:0,y:0,width:610,height:645),
            styleMask:[.titled,.closable,.miniaturizable,.resizable],backing:.buffered,defer:false)
        panel.isReleasedWhenClosed=false
        panel.title="Pilot · History"
        panel.contentViewController=NSHostingController(rootView:RecentRuns().frame(minWidth:380,idealWidth:610,minHeight:400,idealHeight:645))
        if window==nil{panel.center()}
        window=panel
        panel.bringForward()
    }
    func hide(){window?.orderOut(nil);window?.contentViewController=nil}
}

@MainActor enum RunHealth {
    // Used by the local support command. Deliberately no instruction,
    // response, content, path, invitation, website or session details.
    static func report()async->Data?{
        let data=await RunStore.shared.recent(limit:16)
        let steps:Set<PilotRun.Event>=[.received,.permission,.inspection,.attempt,.noEffect,.evidence]
        let rows:[[String:Any]]=data.records.map{record in
            let facts=record.steps.map{point -> [String:Any] in
                var event:[String:Any]=["ms":point.ms,"event":point.event.rawValue]
                if steps.contains(point.event),safe.contains(point.info.replacingOccurrences(of:" returned ok",with:"")){event["fact"]=point.info}
                return event
            }
            return ["ref":record.shortID,"input":record.origin.rawValue,"build":record.build,
                    "state":record.state.rawValue,"elapsed":record.elapsed,"events":facts,
                    "hasRequest":!record.request.isEmpty,"hasResponse":!record.response.isEmpty,
                    "modelSelected":!record.model.isEmpty,"route":safe.contains(record.route) ? record.route:"other"]
        }
        return try? JSONSerialization.data(withJSONObject:["count":data.total,"readable":data.fault==nil,
            "unreadable":data.unreadable,"enabled":RunMonitor.shared.enabled,"runs":rows],options:.sortedKeys)
    }
    // The full records, words included, for reading what happened without
    // opening a window. Secret-shaped values were masked when recorded.
    static func export()async->Data?{
        let data=await RunStore.shared.recent(limit:16)
        return try? JSONEncoder().encode(data.records)
    }
    private static let safe:Set<String>=["App","Batch","Browser","Click","Clipboard","DisplayInventory","FileSystem","Look","Move",
        "MultiEdit","MultiSelect","Notification","PowerShell","Process","Scrape","Screenshot","Scroll","Shortcut","SiteMemory",
        "Snapshot","Type","Wait","selected window","no selected window","screen requested","no screen request","native controls",
        "agent review","ChatGPT","Claude","Gemini","Holo4","MCP listener","External MCP","Local only","Local Press","Local Form","Local Highlight",
        "controls","workspace","open","guide","search","preview","screen","storage","clear_cache","inspect","press","write",
        "check","uncheck","append","mark","image attached","general","control","live writing","analysis","desktop","calculator","annotation",
        "form","writing","drawing","answer","read","changed","Already open","Application receipt","Control or document receipt"]
}
