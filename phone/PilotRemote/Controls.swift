import SwiftUI
import AVFoundation

/// One row that fits the narrowest column: which device, everything else, Stop.
struct MachineBar:View{
    @ObservedObject var session:RemoteSession
    @EnvironmentObject private var free:HandsFree
    private var macBuild:String?{PilotBuild.number(session.status?.macBuild)}
    var body:some View{
        HStack(spacing:8){
            // A narrow iPhone keeps the words and drops the icons.
            ViewThatFits(in:.horizontal){
                targets(icons:true)
                targets(icons:false)
            }
            Spacer(minLength:0)
            let shieldCount = session.status?.privacyRedactions ?? 0
            if shieldCount > 0 || session.status?.privacyZeroRetention == true {
                Button{session.hubSheet=true}label:{
                    HStack(spacing:3){
                        Image(systemName:"shield.lefthalf.filled")
                        if shieldCount>0{Text("\(shieldCount)")}
                    }
                    .font(.caption2.monospacedDigit().weight(.semibold))
                    .lineLimit(1)
                    .padding(.horizontal,7).padding(.vertical,4)
                    .foregroundStyle(Ink.lilac)
                    .background(Ink.lilac.opacity(0.15),in:Capsule())
                }
                .accessibilityLabel("Privacy Shield")
                .accessibilityIdentifier("pilot.privacy.pill")
            }
            if let badge = fleetOrGoalBadge {
                Button{session.hubSheet=true}label:{
                    Text(badge.text)
                        .font(.caption2.monospacedDigit().weight(.semibold))
                        .lineLimit(1)
                        .padding(.horizontal,8).padding(.vertical,4)
                        .foregroundStyle(badge.color)
                        .background(badge.color.opacity(0.14),in:Capsule())
                }
                .accessibilityIdentifier("pilot.fleet.badge")
            }
            Menu{
                Section(session.onPhone ? "Through "+(session.current?.name ?? "your Mac"):"Your Macs"){
                    ForEach(session.devices,id:\.id){card in
                        Button{
                            session.pick(.mac)
                            if session.current?.id != card.id {session.connect(card)}
                        } label:{
                            Label(title(card),systemImage:session.current?.id==card.id ? "checkmark":"desktopcomputer")
                        }
                    }
                    // The Mac in use stays connected until the new one is entered.
                    Button{session.codeEntry=true} label:{Label("Add a Mac",systemImage:"plus")}
                }
                Toggle(isOn:$free.on){Label("Hey Pilot",systemImage:"ear")}
                    .accessibilityIdentifier("pilot.handsfree.menu")
                Button{session.hubSheet=true} label:{Label("Goal, Fleet & Privacy",systemImage:"shield.lefthalf.filled")}
                    .accessibilityIdentifier("pilot.hub.status")
                Button{session.detailsSheet=true} label:{Label("History",systemImage:"clock.arrow.circlepath")}
                    .accessibilityIdentifier("pilot.history")
                Section("iPhone build \(PilotBuild.installed ?? "?")"+(macBuild.map{", Mac build \($0)"} ?? "")){
                    Button{session.disconnect()} label:{Label("Disconnect",systemImage:"xmark.circle")}
                    if let active=session.current,active.durable{
                        Button(role:.destructive){session.forget(active)}label:{Label("Forget "+active.name,systemImage:"trash")}
                    }
                }
            }label:{
                Image(systemName:"ellipsis").font(.body.weight(.semibold)).foregroundStyle(Ink.muted)
                    .frame(width:44,height:44).contentShape(Rectangle())
            }.accessibilityLabel("More").accessibilityIdentifier("pilot.more")
            StopControl(session:session)
        }
        // Larger than this and Stop slides off the screen.
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
    }
    /// Two Macs can have one name; their codes tell them apart.
    private var fleetOrGoalBadge:(text:String,color:Color)?{
        guard let st=session.status else{return nil}
        if let reason=st.pauseReason,!reason.isEmpty {
            return ("Paused",Ink.petal)
        }
        if let step=st.goalStep,let total=st.goalTotal,total>0 {
            let tint=(st.fleetWarn ?? 0)>0 ? Ink.lilac:Ink.sky
            return ("\(step)/\(total)",tint)
        }
        let ok=st.fleetOk ?? 0, warn=st.fleetWarn ?? 0
        if ok+warn>0 {
            return (warn>0 ? "\(ok) ok | \(warn) warn":"\(ok) ok", warn>0 ? Ink.lilac:Ink.sky)
        }
        return nil
    }
    private func title(_ card:Invitation)->String{
        let twin=session.devices.filter{$0.name==card.name}.count>1
        return card.name+(twin ? " · "+card.displayNumber:"")+(session.prepared(card) ? " · Pair":"")
    }
    private func targets(icons:Bool)->some View{
        HStack(spacing:2){
            segment("My Mac",icons ? "desktopcomputer":nil,phone:false)
            segment("This iPhone",icons ? "iphone":nil,phone:true)
        }.padding(3).background(Ink.raised,in:Capsule())
            .accessibilityElement(children:.contain).accessibilityIdentifier("pilot.target.switch")
    }
    private func segment(_ title:String,_ icon:String?,phone:Bool)->some View{
        let on=session.onPhone==phone
        return Button{if !on{session.pick(phone ? .thisPhone:.mac)}}label:{
            HStack(spacing:6){
                if let icon{Image(systemName:icon)}
                Text(title)
            }.font(.subheadline.weight(.semibold)).lineLimit(1).fixedSize()
                .padding(.horizontal,12).frame(minHeight:38)
                .foregroundStyle(on ? Ink.paper:Ink.muted).background(on ? Ink.sky:.clear,in:Capsule())
                .contentShape(Capsule())
        }.accessibilityAddTraits(on ? .isSelected:[])
    }
}

/// Takes the Mac's screen's place while My iPhone is picked, so it is plain
/// that nothing asked here lands on a Mac.
struct PhoneTargetPane:View{
    @ObservedObject var session:RemoteSession
    var body:some View{
        let code=session.status?.phoneControl
        let ready=session.status?.phoneTarget==true
        VStack(spacing:16){
            Image(systemName:"iphone.radiowaves.left.and.right").font(.system(size:54)).foregroundStyle(Ink.lilac)
            Text("This iPhone").font(.system(.title2,design:.rounded,weight:.bold))
                .accessibilityIdentifier("pilot.target.phone")
            Text(!ready ? "Update Pilot on your Mac to control this iPhone."
                :code=="on" ? "Tap the mic and say it, or type it below. Pilot does the tapping."
                :code=="cable" && session.status?.phoneVia != nil ? "This Mac can’t reach this iPhone, but \(session.status?.phoneVia ?? "") can."
                :PhoneControlState.phoneLine(code) ?? "Connecting…")
                .font(.subheadline).foregroundStyle(Ink.muted)
                .fixedSize(horizontal:false,vertical:true).frame(maxWidth:300)
            if ready && PhoneControlState.offers(code){
                Button{session.turnOnPhoneControl()}label:{
                    Label("Turn on control",systemImage:"play.fill").font(.headline)
                        .padding(.horizontal,34).frame(minHeight:54)
                        .foregroundStyle(Ink.paper).background(Ink.sky,in:Capsule())
                }.accessibilityIdentifier("pilot.phone.start")
                if code=="cable",let other=otherMac{
                    Button("Try through "+other.name){session.controlThrough(other)}
                        .font(.headline).frame(minHeight:44)
                        .accessibilityIdentifier("pilot.phone.other")
                }
            }else if ready && code=="on"{
                AskList(session:session,title:"Try",asks:["Open Maps","Set a timer for 5 minutes","Show today’s calendar"],symbol:"arrow.up.right")
            }
        }.multilineTextAlignment(.center).padding(.horizontal,20)
            .frame(maxWidth:.infinity,maxHeight:.infinity)
    }
    /// The saved Mac that says it can reach this iPhone, or else any other one.
    private var otherMac:Invitation?{
        let others=session.devices.filter{$0.id != session.current?.id && $0.address != session.current?.address}
        guard let via=session.status?.phoneVia else{return others.first}
        return others.first{$0.name.localizedCaseInsensitiveContains(via) || via.localizedCaseInsensitiveContains($0.name)} ?? others.first
    }
}

struct StopControl:View{
    @ObservedObject var session:RemoteSession
    var body:some View{
        Button{if session.canDirect{session.stop()}else{session.disconnect()}} label:{
            Label(session.canDirect ? "Stop":"End",systemImage:session.canDirect ? "stop.fill":"xmark").font(.subheadline.bold()).lineLimit(1).fixedSize()
                .padding(.horizontal,12).frame(minHeight:38)
                .foregroundStyle(Ink.petal).background(Ink.petal.opacity(0.12),in:Capsule()).frame(minHeight:44)
        }.accessibilityIdentifier("pilot.stop")
    }
}
struct TypingIndicator:View {
    @Environment(\.accessibilityReduceMotion) private var reduced
    var body:some View{
        TimelineView(.animation(minimumInterval:1/30,paused:reduced)){clock in
            HStack(spacing:5){
                ForEach(0..<3,id:\.self){i in
                    let phase=clock.date.timeIntervalSinceReferenceDate*7-Double(i)*0.84
                    let lift=reduced ? 0.0:max(0,sin(phase))
                    Circle().fill([Ink.sky,Ink.lilac,Ink.petal][i])
                        .frame(width:6,height:6).offset(y:-6*lift)
                }
            }
        }.frame(height:24).accessibilityLabel("Working")
    }
}
struct Meter:View{
    let level:CGFloat
    var body:some View{
        HStack(spacing:3){
            ForEach(0..<11,id:\.self){i in
                Capsule().fill([Ink.sky,Ink.lilac,Ink.petal][i/4]).frame(width:3,height:5+CGFloat((i*7)%4+2)*level*5)
            }
        }.frame(height:32).animation(.easeOut(duration:0.1),value:level).accessibilityLabel("Microphone level")
    }
}

/// A keypress nod and a tiny lift tied to the live microphone level. No
/// idle redraw timer. Neither animation changes the layout or the hit area.
struct PipInput:ViewModifier {
    let letters:Int
    let level:CGFloat
    let active:Bool
    @Environment(\.accessibilityReduceMotion) private var reduced
    func body(content:Content)->some View{
        let motion=active && !reduced
        let rise=motion ? min(1,max(0,level))*4:0
        return content.offset(y:-rise)
            .animation(.easeOut(duration:0.09),value:rise)
            .keyframeAnimator(initialValue:CGFloat.zero,trigger:letters){v,x in
                let lean=motion && letters>0 ? x:0
                v.rotationEffect(.degrees(lean*1.8),anchor:.bottom)
                    .scaleEffect(x:1+lean*0.015,y:1-lean*0.045,anchor:.bottom)
            }keyframes:{_ in
                CubicKeyframe(1,duration:0.06)
                SpringKeyframe(0,duration:0.18,spring:.smooth)
            }
    }
}

struct PipReaction:ViewModifier{
    @Environment(\.accessibilityReduceMotion) private var reduced
    let revision:Int
    func body(content:Content)->some View{
        let still=reduced
        return content.keyframeAnimator(initialValue:CGFloat(1),trigger:revision){view,amount in
            view.scaleEffect(x:still ? 1:1+(1-amount)*0.42,y:still ? 1:amount,anchor:.bottom)
        }keyframes:{_ in
            CubicKeyframe(0.81,duration:0.08)
            SpringKeyframe(1.09,duration:0.14,spring:.snappy)
            SpringKeyframe(1,duration:0.16,spring:.smooth)
        }
    }
}

struct Steering:View{
    @ObservedObject var session:RemoteSession
    @FocusState private var focus:Bool
    @Environment(\.accessibilityReduceMotion) private var reduced
    var body:some View{
        VStack(alignment:.leading,spacing:6){
            CountdownBanner(session:session)
            QuickActionStrip(session:session)
            if session.status?.canResume==true{
                Button{session.resume()}label:{
                    Label("Resume tasks",systemImage:"play.fill")
                        .font(.headline).frame(maxWidth:.infinity,minHeight:54)
                        .foregroundStyle(Ink.paper).background(Ink.sky,in:Capsule())
                }.accessibilityIdentifier("pilot.resume")
            }else if session.status?.canDirect==true{
                if session.catalog == nil{
                    ModelButton(session:session).foregroundStyle(Ink.muted)
                }
                if let help=session.voiceHelp{
                    HStack(spacing:10){
                        Image(systemName:"mic.slash").foregroundStyle(Ink.petal)
                        Text(help.text).font(.callout).fixedSize(horizontal:false,vertical:true)
                            .frame(maxWidth:.infinity,alignment:.leading)
                        if help == .microphone{
                            Button("Settings"){session.openVoiceSettings()}
                                .font(.callout.bold()).frame(minHeight:44)
                                .accessibilityLabel("Open microphone settings")
                        }else if help != .restricted{
                            Button("Retry"){session.toggleVoice()}.font(.callout.bold()).frame(minHeight:44)
                        }
                        Button{session.voiceHelp=nil} label:{
                            Image(systemName:"xmark").frame(width:38,height:44)
                        }.accessibilityLabel("Dismiss voice help").foregroundStyle(Ink.muted)
                    }.padding(.leading,12).padding(.vertical,5).background(Ink.raised,in:RoundedRectangle(cornerRadius:16))
                        .accessibilityIdentifier("pilot.voice.help")
                }
                HStack(alignment:.bottom,spacing:4){
                    if session.catalog != nil{
                        ModelButton(session:session,iconOnly:true).padding(4)
                    }
                    TextField(session.onPhone ? "Do something on this iPhone":"Tell Pilot what to do",text:$session.compose,axis:.vertical)
                        .focused($focus).font(.body).lineLimit(1...4).submitLabel(.send)
                        // A growing field takes Return as a new line. One typed at the end sends, pasted lines stay.
                        .onChange(of:session.compose){old,new in
                            if new==old+"\n",!old.isEmpty{session.compose=old;session.submit();focus=false}
                        }
                        .padding(.leading,session.catalog != nil ? 0:17).padding(.vertical,15)
                        .accessibilityIdentifier("pilot.ask")
                    if !session.compose.isEmpty{
                        Button{session.submit();focus=false} label:{
                            Image(systemName:"arrow.up").font(.title3.bold()).frame(width:44,height:44)
                                .background(Ink.sky,in:Circle()).foregroundStyle(Ink.paper)
                        }.padding(4).accessibilityLabel("Send to Pilot")
                    }else{
                        Button{focus=false;session.toggleVoice()} label:{
                            Image(systemName:session.listening ? "mic.slash.fill":"mic.fill")
                                .font(.title3).frame(width:44,height:44)
                                .foregroundStyle(Ink.paper).background(session.listening ? Ink.petal:Ink.sky,in:Circle())
                                .contentTransition(.symbolEffect(.replace))
                        }.padding(4).accessibilityLabel(session.listening ? "Stop listening":"Speak to Pilot")
                    }
                }.background(Ink.raised,in:RoundedRectangle(cornerRadius:25)).overlay{
                    RoundedRectangle(cornerRadius:25)
                        .stroke(session.listening ? Ink.petal:focus ? Ink.sky.opacity(0.7):Ink.line,lineWidth:1)
                        .allowsHitTesting(false)
                }.animation(reduced ? nil:.easeOut(duration:0.14),value:focus)
                 .animation(reduced ? nil:.snappy(duration:0.18),value:session.compose.isEmpty)
            }else{
                Label("View only",systemImage:"eye").foregroundStyle(Ink.muted)
            }
        }.frame(maxWidth:500)
    }
}
private struct ModelButton:View{
    @ObservedObject var session:RemoteSession
    var iconOnly=false
    var body:some View{
        let selected=session.status?.model ?? ""
        if let catalog=session.catalog{
            let pick=catalog.selection
            Button{session.modelSheet=true} label:{
                if iconOnly{
                    Image(systemName:pick.model.isEmpty ? "sparkles":"cpu")
                        .font(.title3).foregroundStyle(Ink.lilac)
                        .frame(width:44,height:44).contentShape(Circle())
                }else{
                HStack(spacing:7){
                    Image(systemName:pick.model.isEmpty ? "sparkles":"cpu").foregroundStyle(Ink.lilac)
                    Text(catalog.selected?.label ?? (pick.model.isEmpty ? "Automatic":pick.model)).lineLimit(1)
                    if !pick.effort.isEmpty{Text(RemoteModels.title(pick.effort)).font(.caption.bold()).foregroundStyle(Ink.lilac)}
                    else if pick.model.isEmpty && session.status?.provider == .connected{Text("ChatGPT").font(.caption).foregroundStyle(Ink.sky)}
                    Image(systemName:"chevron.down").font(.caption2.bold())
                }.font(.callout).frame(minHeight:44).contentShape(Rectangle())
                }
            }.accessibilityIdentifier("pilot.models").accessibilityLabel("Choose model and reasoning effort")
             .accessibilityValue((catalog.selected?.label ?? (pick.model.isEmpty ? "Automatic":pick.model))+(pick.effort.isEmpty ? "":" "+RemoteModels.title(pick.effort)))
        }else if session.status?.models.isEmpty != false{
            if session.status?.provider == .connecting{
                Label("Connecting to ChatGPT",systemImage:"ellipsis").font(.callout).frame(minHeight:44)
            }else if session.status?.provider != nil{
                Button{session.connectProvider()}label:{
                    Label(session.status?.provider == .offline ? "Retry ChatGPT":"Connect ChatGPT",systemImage:"link")
                        .font(.callout).frame(minHeight:44).foregroundStyle(Ink.sky)
                }.accessibilityIdentifier("pilot.connectprovider")
            }
        }else{
        Menu{
            Button{session.setModel("")} label:{Label("Automatic",systemImage:selected.isEmpty ? "checkmark":"sparkles")}
            ForEach(session.status?.models ?? [],id:\.self){id in
                Button{session.setModel(id)} label:{Label(id,systemImage:id==selected ? "checkmark":"cpu")}
            }
        }label:{
            HStack(spacing:6){
                Image(systemName:selected.isEmpty ? "sparkles":"cpu").foregroundStyle(Ink.lilac)
                Text(selected.isEmpty ? "Automatic":selected).lineLimit(1)
                Image(systemName:"chevron.down").font(.caption2.bold())
            }.font(.callout).frame(minHeight:44).contentShape(Rectangle())
        }.accessibilityLabel("Choose model")
        }
    }
}

struct DirectType:View{
    @ObservedObject var session:RemoteSession
    @State private var text=""
    @FocusState private var focused:Bool
    @Environment(\.dismiss) private var dismiss
    var body:some View{
        NavigationStack{
            VStack(alignment:.leading){
                Text("Text goes to the active field on \(session.current?.name ?? "your Mac").").font(.subheadline).foregroundStyle(Ink.muted)
                TextField("Type text",text:$text,axis:.vertical)
                    .autocorrectionDisabled().textInputAutocapitalization(.never).lineLimit(2...8)
                    .focused($focused).padding().background(Ink.raised,in:RoundedRectangle(cornerRadius:16))
                Spacer()
            }.padding().navigationTitle("Type on Mac").navigationBarTitleDisplayMode(.inline)
                .toolbar{
                    ToolbarItem(placement:.cancellationAction){Button("Cancel"){dismiss()}}
                    ToolbarItem(placement:.confirmationAction){
                        Button("Type"){session.sendText(text);dismiss()}.disabled(!session.canControl || text.isEmpty || text.utf8.count>4000)
                    }
                }.onAppear{focused=true}
        }.presentationDetents([.medium,.large])
    }
}
