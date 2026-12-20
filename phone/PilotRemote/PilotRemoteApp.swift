import SwiftUI

@main struct PilotRemoteApp:App{
    @StateObject private var session=RemoteSession()
    @StateObject private var ear=PhoneEar()
    @StateObject private var free=HandsFree()
    /// Lives as long as the app, for the watch.
    private let watch = WatchBridge()
    @Environment(\.scenePhase) private var phase
    init(){HandsPill.shared.listen()}
    var body:some Scene{
        WindowGroup{
            ZStack{
                Ink.paper.ignoresSafeArea()
                if session.online{
                    RemoteDesk(session:session)
                }else{
                    PairHome(session:session)
                }
                if !session.notice.isEmpty{
                    VStack{
                        Text(session.notice).font(.subheadline.bold()).multilineTextAlignment(.center)
                            .padding(.horizontal,18).padding(.vertical,12).foregroundStyle(Ink.paper)
                            .background(Ink.petal,in:RoundedRectangle(cornerRadius:18))
                        Spacer()
                    }.allowsHitTesting(false).padding()
                }
                VStack{Spacer();TalkToPhone(ear:ear)}.padding(.bottom,10)
                if phase != .active && session.online{
                    Ink.paper.ignoresSafeArea()
                    PipMark(size:80)
                }
            }.foregroundStyle(Color.white).tint(Ink.sky).preferredColorScheme(.dark)
            .safeAreaInset(edge:.bottom,spacing:0){
                // Only while it is on. It is turned on from the menu.
                if free.on{HandsFreeSwitch(free:free).preferredColorScheme(.dark)}
            }
            .environmentObject(free)
            .onAppear{free.attach(session,ear);watch.attach(session)}
            #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
            .modifier(ProofSize())
            #endif
            .onChange(of:session.listening){_,_ in free.sync()}
            .onChange(of:session.canDirect){_,_ in free.sync()}
            .onChange(of:ear.state){_,_ in free.sync()}
            .onChange(of:ear.heardByMac){_,_ in free.sync()}
            .onReceive(NotificationCenter.default.publisher(for:.pilotAsked)){_ in free.sync()}
            .fullScreenCover(isPresented:$session.scanning){PairScanner(session:session)}
            .sheet(isPresented:$session.typeSheet){DirectType(session:session)}
            .sheet(isPresented:$session.detailsSheet){TaskDetails(session:session)}
            .sheet(isPresented:$session.hubSheet){PilotHubSheet(session:session)}
            .sheet(isPresented:$session.modelSheet){ModelSheet(session:session)}
            .sheet(isPresented:$session.codeEntry){CodeEntry(session:session)}
            .onChange(of:phase,initial:true){_,value in
                session.setSceneActive(value == .active)
                free.setFront(value == .active)
                if value == .background{
                    // With Hey Pilot on it stays connected, so asks work from any app. A job on
                    // this iPhone puts Pilot behind the app it drives, so that keeps it too.
                    if free.keepsAway{session.goAway()}
                    else if !(session.onPhone && session.status?.processing==true){session.pause()}
                }
                if value == .active{session.comeBack();session.foreground()}
            }
            #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
            .task{await session.proofStart()}
            #endif
        }
    }
}

struct RemoteDesk:View{
    @ObservedObject var session:RemoteSession
    @State private var folded=false
    @State private var widePane = WidePane.controls
    private enum WidePane: String { case controls, status }
    var body:some View{
        GeometryReader{geo in
            let sideBySide=geo.size.width>630 && geo.size.width>geo.size.height*1.12
            if session.expanded && !session.onPhone && session.status?.tasksOnly==false{
                full
            }else if #available(iOS 27.1,*){
                Group{
                    if folded{
                        ArrangementView{
                            screen(asks:false)
                        } secondary:{
                            controls
                        }.arrangementViewStyle(.split)
                    }else{
                        flat(sideBySide,geo.size)
                    }
                }.onHingeChange{_,context in
                    folded=context.hinge?.status == .partiallyOpen
                }
            }else{
                flat(sideBySide,geo.size)
            }
        }
    }
    @ViewBuilder private func flat(_ wide:Bool,_ size:CGSize)->some View{
        if wide{
            HStack(spacing:0){
                screen(asks:false)
                Divider().overlay(Ink.line)
                wideControls.frame(width:min(383,max(304,size.width*0.37)))
            }
        }else{
            VStack(spacing:0){
                MachineBar(session:session).padding(.horizontal,16).padding(.bottom,6)
                screen(asks:true)
                TaskPulse(session:session)
                    .padding(.horizontal,19).padding(.vertical,8)
                Steering(session:session).padding(.horizontal,15).padding(.bottom,8)
            }
        }
    }
    private var wideControls:some View{
        VStack(spacing:6){
            MachineBar(session:session).padding(.horizontal,12).padding(.top,6)
            HStack(spacing:4){
                wideTab("Controls", pane: .controls)
                wideTab("Goal & Fleet", pane: .status)
            }
            .padding(3)
            .background(Ink.raised, in: Capsule())
            .padding(.horizontal, 12)
            .accessibilityIdentifier("pilot.duo.wide.tabs")
            if widePane == .status {
                PilotStatusContent(session:session, onReplayDismiss: { widePane = .controls })
            } else {
                VStack(spacing:8){
                    Spacer(minLength:0)
                    TaskPulse(session:session)
                    RecentAsks(session:session)
                    Steering(session:session)
                }.padding(.horizontal,12).padding(.bottom,6)
            }
        }
    }
    private func wideTab(_ title:String, pane:WidePane)->some View{
        let active = widePane == pane
        return Button{ widePane = pane } label:{
            Text(title)
                .font(.caption.weight(.semibold))
                .frame(maxWidth:.infinity, minHeight:30)
                .foregroundStyle(active ? Ink.paper : Ink.muted)
                .background(active ? Ink.sky : .clear, in: Capsule())
        }
        .accessibilityAddTraits(active ? .isSelected : [])
    }
    private var controls:some View{
        VStack(spacing:8){
            MachineBar(session:session)
            Spacer(minLength:0)
            TaskPulse(session:session)
            RecentAsks(session:session)
            Steering(session:session)
        }.padding(.horizontal,12).padding(.vertical,6)
    }
    @ViewBuilder private func screen(asks:Bool)->some View{
        if session.onPhone{
            PhoneTargetPane(session:session)
        }else if session.status?.tasksOnly==false {
            VStack(spacing:0){
                Monitor(session:session)
                readout
            }.frame(maxWidth:.infinity,maxHeight:.infinity)
        }else{
            Standby(session:session,asks:asks)
                .frame(maxWidth:.infinity,maxHeight:.infinity)
        }
    }
    @ViewBuilder private func lensButton(compact:Bool=false)->some View{
        if session.status?.followsActions==true && session.hasPicture{
            let follow=session.lensMode == .follow
            let manual=session.lensMode == .manual
            Button{session.toggleLens()}label:{
                HStack(spacing:5){
                    Image(systemName:follow ? "scope":"viewfinder")
                        .font(.body.weight(.medium)).contentTransition(.symbolEffect(.replace))
                    if !compact{Text(follow ? "Following":"Follow").font(.caption.weight(.semibold))}
                }.frame(minWidth:44,minHeight:44).contentShape(Rectangle())
            }
            .accessibilityLabel(follow ? "Stop following and fit screen":"Zoom to Pilot’s actions")
            .accessibilityIdentifier("pilot.follow")
            .foregroundStyle(follow ? Ink.sky:Ink.muted)
            if manual && !compact{
                Button("Fit"){session.lensMode = .fit}
                    .frame(minWidth:40,minHeight:44).foregroundStyle(Ink.sky)
                    .accessibilityLabel("Fit screen")
            }
        }
    }
    @ViewBuilder private func viewButton(_ state:RemoteViewState)->some View{
        let title:String = switch state{
        case .live:"End view"
        case .starting:"Cancel view"
        case .locked:"Mac locked"
        case .permission,.setup:"Set up view"
        case .control,.preview:"View Mac"
        }
        let sharing=state == .live || state == .starting
        Button{
            switch state{
            case .live,.starting:session.preview(.finish)
            case .preview,.control:session.preview(.start)
            case .permission,.setup:session.preview(.settings)
            case .locked:break
            }
        }label:{
            Label(title,systemImage:sharing ? "eye.slash":state == .locked ? "lock":"display")
                .lineLimit(1).font(.caption.weight(.semibold))
                .frame(minHeight:44).contentShape(Rectangle())
        }.foregroundStyle(sharing ? Ink.petal:state == .locked ? Ink.muted:Ink.sky)
            .disabled(state == .locked)
            .accessibilityIdentifier("pilot.view")
            .accessibilityHint(state == .control ? "View and control this Mac":"")
    }
    private var readout:some View{
        HStack(spacing:5){
            if let hold=session.status?.viewHold{
                Label("View paused",systemImage:"eye.slash").font(.caption.weight(.medium))
                    .foregroundStyle(Ink.muted).accessibilityHint(hold.instruction)
            }else if let view=session.status?.viewState{
                viewButton(view)
            }else{Text(session.status?.state ?? "Connecting").lineLimit(1)}
            lensButton(compact:session.canControl)
            Spacer(minLength:0)
            // A healthy link says nothing about itself.
            if let delay=session.response,delay>=150{roundTrip(delay).foregroundStyle(Ink.petal).fixedSize()}
            if session.status?.tasksOnly==false{
                if session.canControl{
                    Button{session.typeSheet=true}label:{Image(systemName:"keyboard").frame(width:44,height:44)}
                        .accessibilityLabel("Type on Mac")
                }
                soundButton
                Button{session.expanded=true} label:{
                    Image(systemName:"arrow.up.left.and.arrow.down.right").font(.callout.weight(.medium)).frame(width:44,height:44)
                }.accessibilityLabel("Full screen")
            }
        }.font(.caption.monospacedDigit()).foregroundStyle(Ink.muted)
            .padding(.horizontal,18).frame(minHeight:44)
    }
    private var soundButton:some View{
        Button{session.toggleSound()}label:{
            Image(systemName:session.sound ? "speaker.wave.2.fill":"speaker.slash").frame(width:44,height:44)
        }.accessibilityLabel("Computer sound").accessibilityValue(session.sound ? "On":"Off")
            .accessibilityIdentifier("pilot.sound")
    }
    private func roundTrip(_ delay:Int)->some View{
        Text("Slow link, \(delay) ms").accessibilityLabel("Round trip \(max(delay,1)) milliseconds")
    }
    private var full:some View{
        VStack(spacing:0){
            HStack{
                Button{session.expanded=false}label:{Image(systemName:"arrow.down.right.and.arrow.up.left").frame(width:44,height:44)}
                    .accessibilityLabel("Close full screen")
                lensButton(compact:true)
                soundButton
                Spacer()
                if session.canControl{
                    Button{session.typeSheet=true}label:{Image(systemName:"keyboard").frame(width:44,height:44)}
                        .accessibilityLabel("Type on Mac")
                }
                if session.canDirect{
                    Button{session.toggleVoice()}label:{
                        Image(systemName:session.listening ? "mic.slash.fill":"mic.fill").frame(width:44,height:44)
                            .foregroundStyle(session.listening ? Ink.petal:Ink.sky)
                    }.accessibilityLabel(session.listening ? "Stop listening":"Speak to Pilot")
                }
                StopControl(session:session)
            }.font(.title3).padding(.horizontal,14)
            Monitor(session:session)
        }
    }
}

#if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
/// PILOT_PROOF_SIZE=375x667 lays the app out at another iPhone's size. A layout check only.
private struct ProofSize:ViewModifier{
    func body(content:Content)->some View{
        let size=(ProcessInfo.processInfo.environment["PILOT_PROOF_SIZE"] ?? "").split(separator:"x").compactMap{Double($0)}
        if size.count==2{
            GeometryReader{room in
                content.frame(width:size[0],height:size[1]).clipped().border(.yellow)
                    .scaleEffect(min(1,room.size.height/size[1],room.size.width/size[0]))
                    .position(x:room.size.width/2,y:room.size.height/2)
            }
        }else{content}
    }
}
#endif
