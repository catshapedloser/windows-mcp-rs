import AppKit

@MainActor final class TimingPage:SettingsPageView {
    typealias Row=[String:Any]
    private let scroll=NSScrollView(frame:.init(x:19,y:121,width:499,height:311))
    private let table=SettingsPageView()
    private let group=NSSegmentedControl(labels:["Short numeric questions","My history"],trackingMode:.selectOne,target:nil,action:nil)
    private var detail:NSTextField!,footer:NSTextField!
    private var snapshot:Data?
    static func label(_ id:String)->String{
        let parts=id.split(separator:"-")
        if parts.count==3 && parts.first=="gpt"{return parts[2].capitalized+" "+parts[1]}
        return id
    }
    static func sorted(_ rows:[Row])->[Row]{
        func rank(_ r:Row)->Int{(r["first_ms"] as? Int ?? 99999)*6 + (r["duration_ms"] as? Int ?? 99999)*4}
        return rows.sorted{rank($0)<rank($1)}
    }
    override init(){
        super.init()
        group.frame=NSRect(x:25,y:12,width:487,height:35);group.selectedSegment=0
        group.action = #selector(change);group.target=self;addSubview(group)
        detail=label("",27,59,484,52,13)
        footer=label("",27,456,484,55,12)
        scroll.drawsBackground=false;scroll.hasVerticalScroller=true;scroll.autohidesScrollers=true
        scroll.documentView=table;addSubview(scroll)
        rule(440)
    }
    required init?(coder:NSCoder){fatalError()}
    func initialResults(showRuns:Bool){
        group.selectedSegment=showRuns ? 1:0
        snapshot=nil;table.scroll(.zero)
    }
    @objc private func change(){snapshot=nil;update();table.scroll(.zero)}
    override func update(){
        guard let model=owner?.models else{return}
        let suite=group.selectedSegment==0
        let rows=suite ? Self.sorted(model.checked):model.samples
        guard let signature=try? JSONSerialization.data(withJSONObject:rows,options:.sortedKeys),signature != snapshot else{return}
        snapshot=signature
        table.subviews.forEach{$0.removeFromSuperview()}
        table.frame=NSRect(x:0,y:0,width:486,height:max(303,CGFloat(rows.count*31+32)))
        if suite{
            detail.stringValue="Five questions per model at low effort. Auto favors a quick start and checks the full response time too."
            footer.stringValue="MacBook Pro   ·   15 Dec 2026\nOnly models with five correct answers can guide these quick picks."
        }else{
            detail.stringValue="Up to 60 recent runs per task and model. Your ratings guide future choices. Redirected tasks stay out of the comparison."
            footer.stringValue="Your history keeps timings and ratings on this Mac. It leaves out the questions and answers."
        }
        if rows.isEmpty{
            table.label(suite ? "Connect Codex to see matching models.":"Your next answers will appear here.",8,15,460)
            return
        }
        let cols:[CGFloat]=[8,214,307,396]
        for (i,t) in [suite ? "Model":"Task · Model",suite ? "Correct":"Done","First text","Full reply"].enumerated(){
            table.label(t,cols[i],0,i==0 ? 199:85,20,12,.semibold)
        }
        for (i,r) in rows.enumerated(){
            let y=CGFloat(26+i*31)
            let name=Self.label(r["model"] as? String ?? "")
            let tone:NSColor=suite && i==0 ? .pilotSky:.pilotText
            let title=suite ? name:(r["class"] as? String ?? "").capitalized+" · "+name
            let t=table.label(title,cols[0],y,204,22,13,.medium,tone)
            t.maximumNumberOfLines=1;t.lineBreakMode = .byTruncatingTail
            let n=r["checks"] as? Int ?? 0
            let score=suite ? "\(n)/\(n)":"\(r["completed"] as? Int ?? 0)/\(r["total"] as? Int ?? 0)"
            func time(_ k:String)->String{guard let m=r[k] as? Int else{return "n/a"};return String(format:"%.2f s",Double(m)/1000)}
            for (j,value) in [score,time("first_ms"),time("duration_ms")].enumerated(){
                table.label(value,cols[j+1],y,82,21,13,.regular,tone).font = .monospacedDigitSystemFont(ofSize:13,weight:.regular)
            }
            if !suite{t.toolTip=[title,r["effort"] as? String ?? "","\(r["positive"] as? Int ?? 0) helpful","\(r["negative"] as? Int ?? 0) missed"].joined(separator:" · ")}
        }
    }
}
