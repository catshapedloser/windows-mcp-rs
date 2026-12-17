import SwiftUI

/// The Mac is the workspace. The only text that needs to compete with it
/// is the next instruction, a concise status or a question for the user.
struct TaskPulse:View{
    @ObservedObject var session:RemoteSession
    @Environment(\.accessibilityReduceMotion) private var reduced
    private var draftDestination:String{
        guard let models=session.catalog else{return session.current?.name ?? "This Mac"}
        let pick=models.selection
        let name=models.selected?.label ?? (pick.model.isEmpty ? "Automatic":pick.model)
        if !pick.effort.isEmpty{return name+" · "+RemoteModels.title(pick.effort)}
        return name+(pick.model.isEmpty && session.status?.provider == .connected ? " · ChatGPT":"")
    }
    var body:some View{
        let task=session.taskStage
        let listening=session.listening
        let composing = !session.compose.isEmpty && !listening && !task.busy && task.phase != .question && task.phase != .interrupted
        let attention=task.needsAttention && !listening && !composing
        let title=listening ? session.voice.title:composing ? draftDestination:task.title
        let live=session.status?.tasksOnly==false
        // With no picture of the Mac, a short answer has nowhere else to be
        // read. Long ones stay in task details.
        let spoken = !live && task.phase == .answer ? session.shortAnswer:nil
        let detail=listening ? (session.caption.isEmpty ? nil:session.caption):composing ? nil:spoken ?? task.detail
        // Nothing to say is said with nothing.
        if task.phase != .ready || listening || composing || session.drawing != nil{
        HStack(alignment:.center,spacing:11){
            if live || session.drawing != nil {
                PipMark(size:40,busy:task.busy || listening,worn:Kerchief(session.status?.handledBy))
                    .modifier(PipReaction(revision:session.history.current))
            }else if composing{
                Image(systemName:"pencil.line").foregroundStyle(Ink.lilac).font(.title3)
            }else if attention{
                Image(systemName:task.phase == .question ? "questionmark.circle":"exclamationmark.circle")
                    .foregroundStyle(Ink.petal).font(.title3)
            }
            VStack(alignment:.leading,spacing:2){
                Text(title)
                    .font(.system(.callout,design:.rounded,weight:.semibold))
                    .foregroundStyle(attention ? Ink.petal:Color.white)
                    .lineLimit(2).contentTransition(.opacity)
                    .accessibilityIdentifier("pilot.activity")
                if let detail,!detail.isEmpty{
                    Text(detail).font(.subheadline).foregroundStyle(listening ? Ink.sky:Ink.muted)
                        .fixedSize(horizontal:false,vertical:true).lineLimit(spoken == nil ? 3:6)
                        .textSelection(.enabled)
                        .accessibilityIdentifier("pilot.attention")
                }
            }
            Spacer(minLength:4)
            if session.voice == .listening{Meter(level:session.level)}
            else if task.busy || listening{TypingIndicator()}
            else if !composing && task.phase != .ready {
                Button{session.detailsSheet=true}label:{
                    HStack(spacing:5){
                        if let time=session.elapsed(session.history.current){
                            Text(time).monospacedDigit().lineLimit(1)
                        }
                        Image(systemName:"chevron.right").font(.caption2.bold())
                    }.font(.caption.weight(.medium)).foregroundStyle(Ink.sky)
                        .frame(minWidth:44,minHeight:44).contentShape(Rectangle())
                }.accessibilityLabel("Open task details")
                    .accessibilityValue(session.elapsed(session.history.current) ?? "")
                    .accessibilityIdentifier("pilot.details")
            }
        }.frame(maxWidth:560,minHeight:44)
        .animation(reduced ? nil:.snappy(duration:0.19),value:title)
        }
    }
}

/// Things to ask with one tap.
struct AskList:View{
    @ObservedObject var session:RemoteSession
    let title:String
    let asks:[String]
    let symbol:String
    var body:some View{
        if !asks.isEmpty && session.canDirect && !session.listening && session.compose.isEmpty && !session.taskStage.busy{
            VStack(alignment:.leading,spacing:6){
                Text(title).font(.caption.weight(.semibold)).foregroundStyle(Ink.muted)
                ForEach(asks,id:\.self){ask in
                    Button{session.askAgain(ask)}label:{
                        HStack(spacing:10){
                            Image(systemName:symbol).foregroundStyle(Ink.sky).frame(width:20)
                            Text(ask).lineLimit(1).frame(maxWidth:.infinity,alignment:.leading)
                        }.font(.subheadline).padding(.horizontal,14).frame(minHeight:44)
                            .background(Ink.raised,in:RoundedRectangle(cornerRadius:14))
                    }.buttonStyle(.plain).accessibilityLabel("\(title): \(ask)")
                }
            }.frame(maxWidth:360)
        }
    }
}

/// The last few things asked of the computer.
struct RecentAsks:View{
    @ObservedObject var session:RemoteSession
    var body:some View{
        if !session.onPhone{AskList(session:session,title:"Ask again",asks:session.recentAsks,symbol:"arrow.counterclockwise")}
    }
}

struct Standby:View{
    @ObservedObject var session:RemoteSession
    var asks=false
    @Environment(\.accessibilityReduceMotion) private var reduced
    private var state:RemoteViewState?{session.status?.viewState}
    private var setting:Bool{session.status?.viewHold==nil && (state == .setup || state == .permission)}
    private var eligible:Bool{state == .control || state == .preview}
    private var opening:Bool{session.viewing.state == .requested}
    private var label:String{
        if opening{return "Opening live view"}
        if session.status?.canResume==true{return "Pilot paused"}
        if state == .locked{return "Mac locked"}
        if session.listening{return session.voice.title}
        if session.taskStage.busy{return "Working on your Mac"}
        if session.status?.viewHold != nil{return "View paused"}
        if !session.compose.isEmpty{return session.current?.name ?? "Your next task"}
        if state == .permission{return "Screen access is off"}
        if eligible && !session.viewing.automatic{return "View ended"}
        if state == .setup{return "Live view is off"}
        return session.taskStage.standby
    }
    private var hint:String{
        if session.status?.canResume==true{return "Resume when you’re ready."}
        if state == .locked{return "Background tasks can continue while the Mac is awake."}
        if opening{return "Waiting for the first frame."}
        if session.listening{return "Keep talking to change direction."}
        if session.taskStage.busy{return "You can steer by voice or type a change."}
        if let hold=session.status?.viewHold{return hold.instruction}
        if !session.compose.isEmpty{return eligible && session.viewing.automatic ? "The screen will open when you send this task.":"Your task will run without sharing the screen."}
        if state == .permission{return "Open Screen Recording settings on the Mac."}
        if state == .setup{return "Watch your Mac here as Pilot clicks, types and draws."}
        if !eligible || !session.viewing.automatic{return "You can give me tasks without sharing the screen."}
        return "The live view opens with your next task."
    }
    @ViewBuilder private var button:some View{
        if opening || eligible || setting{
            Button {
                session.preview(opening ? .finish:setting ? .settings:.start)
            } label:{
                Label(opening ? "Cancel view":setting ? "Set up view":"View Mac",
                      systemImage:opening ? "xmark":setting ? "display.badge.checkmark":"display")
                    .font(.subheadline.weight(.semibold)).padding(.horizontal,18).frame(minHeight:44)
                    .background(Ink.raised,in:Capsule())
            }.foregroundStyle(opening ? Ink.petal:Ink.sky)
                .accessibilityIdentifier("pilot.view")
        }
    }
    var body:some View{
        GeometryReader{area in
            let small=area.size.height<275
            let busy=session.taskStage.busy || session.listening || opening
            ViewThatFits(in:.vertical){
                VStack(spacing:small ? 10:18){
                    if let picture=session.drawing{
                        SketchPreview(picture:picture,compact:small)
                        Text(picture.draft ? "Drawing preview":"Saved artwork")
                            .font(.caption).foregroundStyle(Ink.muted)
                    }else{
                        PipMark(size:small ? 54:98,busy:busy,worn:Kerchief(session.status?.handledBy))
                            .modifier(PipInput(letters:session.compose.utf8.count,level:session.level,active:!opening))
                            .modifier(PipReaction(revision:session.history.current))
                            .padding(.bottom,small ? 0:5)
                        VStack(spacing:8){
                            Text(label).font(.system(small ? .headline:.title2,design:.rounded,weight:.bold))
                                .contentTransition(.opacity)
                            Text(hint).font(.subheadline).foregroundStyle(Ink.muted)
                                .fixedSize(horizontal:false,vertical:true).frame(maxWidth:290)
                        }
                    }
                    button
                    if asks && !small{RecentAsks(session:session)}
                    if session.status?.controlSetup == true && !opening{
                        Button("Set up control"){session.preview(.settings)}
                            .foregroundStyle(Ink.muted).font(.subheadline).frame(minHeight:44)
                            .accessibilityIdentifier("pilot.setup.control")
                    }
                }.fixedSize(horizontal:false,vertical:true)
                HStack(spacing:14){
                    PipMark(size:42,busy:busy)
                    if let hold=session.status?.viewHold{
                        Text(hold.instruction).font(.caption).foregroundStyle(Ink.muted)
                    }else{button}
                }
                Color.clear.frame(height:1)
            }
            .multilineTextAlignment(.center)
            .padding(.horizontal,16)
            .frame(width:area.size.width,height:area.size.height)
            .animation(reduced ? nil:.easeOut(duration:0.16),value:label)
        }
    }
}

/// Deliberately separate from live control. Results are available when
/// requested, never mixed over a moving pointer or a document being typed.
struct TaskDetails:View{
    @ObservedObject var session:RemoteSession
    @Environment(\.dismiss) private var dismiss
    @State private var showRuns=false
    private var records:[RemoteAnswer]{
        let now=session.history.entries.filter{$0.id==session.history.current}
        return Array((session.history.earlier+now).reversed())
    }
    var body:some View{
        NavigationStack{
            ScrollView{
                LazyVStack(alignment:.leading,spacing:18){
                    if let state=session.status,session.taskStage.busy{
                        Text(session.taskStage.title).font(.headline).foregroundStyle(Ink.sky)
                        if !state.prompt.isEmpty{Text(state.prompt).font(.callout)}
                    }
                    if records.isEmpty && !session.taskStage.busy{
                        Text("You’ll find completed tasks here.").foregroundStyle(Ink.muted)
                    }
                    ForEach(records){item in
                        VStack(alignment:.leading,spacing:9){
                            HStack(spacing:8){
                                Text(label(item)).font(.caption.bold()).foregroundStyle(Ink.sky)
                                Spacer(minLength:0)
                                if let time=session.elapsed(item.id){Text(time).font(.caption.monospacedDigit()).foregroundStyle(Ink.muted).accessibilityLabel("Total time \(time)")}
                            }
                            Text(item.question).font(.headline)
                            if let picture=session.artwork[item.id]{SketchPreview(picture:picture,compact:false)}
                            Text(item.text).font(.body).lineSpacing(3).textSelection(.enabled)
                                .accessibilityIdentifier("pilot.response")
                            if let duration=item.timingDescription{
                                Text(duration).font(.caption.monospacedDigit()).foregroundStyle(Ink.muted)
                                    .accessibilityIdentifier("pilot.timing")
                            }
                            if item.id==session.history.current,let data=session.status{
                                if let source=data.handledBy,!source.isEmpty{
                                    HStack(spacing:6){
                                        if let worn=Kerchief(source){KerchiefMark(worn:worn)}
                                        Text(source).font(.caption).foregroundStyle(Ink.muted)
                                    }.accessibilityElement(children:.combine)
                                }
                                if data.canSave || data.canShorten{
                                    HStack(spacing:16){
                                        if data.canSave{Button("Save on Mac"){session.respond(.save);dismiss()}}
                                        if data.canShorten{Button("Shorten"){session.respond(.shorten);dismiss()}}
                                    }.frame(minHeight:44).foregroundStyle(Ink.sky)
                                }
                            }
                        }.frame(maxWidth:.infinity,alignment:.leading)
                        Divider().overlay(Ink.line)
                    }
                    // For looking into a slow job; most visits are for the answers.
                    Button("How long each took"){showRuns=true}
                        .font(.subheadline).foregroundStyle(Ink.sky).frame(minHeight:44)
                        .accessibilityIdentifier("pilot.runs")
                }.padding(21).frame(maxWidth:650)
            }.background(Ink.paper).navigationTitle("History")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar{
                ToolbarItem(placement:.confirmationAction){Button("Done"){dismiss()}}
            }
            .sheet(isPresented:$showRuns){RecentRuns().presentationDetents([.large])}
        }.preferredColorScheme(.dark).presentationDetents([.medium,.large])
    }
    private func label(_ item:RemoteAnswer)->String{
        switch item.result{
        case .applied:return "On your Mac"
        case .blocked:return "Couldn’t finish"
        case .interrupted:return "Stopped"
        case .answer,nil:return "Answer"
        }
    }
}
