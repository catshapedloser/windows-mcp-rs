import SwiftUI

/// The checkmark changes only after the Mac has accepted a preference.
/// Model names, supported effort levels and current values come from the host.
struct ModelSheet:View {
    @ObservedObject var session:RemoteSession
    @Environment(\.dismiss) private var dismiss
    var body:some View{
        NavigationStack{
            ZStack{
                Ink.paper.ignoresSafeArea()
                if let roster=session.catalog,session.canDirect{
                    choices(roster)
                }else{
                    VStack(spacing:12){
                        PipMark(size:68)
                        Text("Waiting for the Mac").font(.headline)
                        Text("You can still use local commands.").font(.subheadline).foregroundStyle(Ink.muted)
                    }
                }
            }
            .navigationTitle("Models").navigationBarTitleDisplayMode(.inline)
            .toolbar{
                ToolbarItem(placement:.confirmationAction){
                    Button("Done"){dismiss()}.foregroundStyle(Ink.sky)
                }
            }
        }.tint(Ink.sky).preferredColorScheme(.dark)
            .presentationDetents([.large]).presentationDragIndicator(.visible)
    }
    private func choices(_ menu:RemoteModels)->some View{
        let pick=menu.selection
        return ScrollView{
            VStack(alignment:.leading,spacing:18){
                HStack(spacing:12){
                    PipMark(size:54)
                    VStack(alignment:.leading,spacing:4){
                        Text("Next question").font(.system(.title3,design:.rounded,weight:.bold))
                        Text("Work in progress keeps its model.").font(.subheadline).foregroundStyle(Ink.muted)
                    }
                }
                if let active=session.status?.agents,!active.isEmpty{
                    Label(active.joined(separator:"  ·  "),systemImage:"link").font(.subheadline).foregroundStyle(Ink.sky)
                }
                selectRow("Automatic","sparkles",chosen:pick.model.isEmpty,tint:Ink.lilac){
                    session.choose(.init(model:"",effort:"",priority:pick.priority))
                }
                if pick.model.isEmpty{
                    Picker("Automatic priority",selection:Binding(get:{pick.priority},set:{ val in
                        session.choose(.init(model:"",effort:"",priority:val))
                    })){
                        ForEach(RemotePick.Priority.allCases,id:\.self){p in Text(p.title).tag(p)}
                    }.pickerStyle(.segmented).accessibilityIdentifier("pilot.priority")
                }else if let selected=menu.selected,!selected.efforts.isEmpty{
                    Menu{
                        ForEach([""]+selected.efforts,id:\.self){level in
                            Button{
                                session.choose(.init(model:pick.model,effort:level,priority:pick.priority))
                            }label:{
                                Label(RemoteModels.title(level),systemImage:pick.effort==level ? "checkmark":"brain")
                            }
                        }
                    }label:{
                        HStack{
                            Text("Reasoning").foregroundStyle(.white)
                            Spacer()
                            Text(RemoteModels.title(pick.effort)).fontWeight(.medium)
                            Image(systemName:"chevron.up.chevron.down").font(.caption.bold())
                        }.frame(minHeight:44).contentShape(Rectangle())
                    }.accessibilityIdentifier("pilot.effort")
                }else if menu.selected==nil{
                    Text("Your last model is unavailable. Choose a model or switch to Automatic.").font(.callout).foregroundStyle(Ink.petal)
                }
                VStack(alignment:.leading,spacing:4){
                    Text("ChatGPT").font(.headline)
                    Text("Available on \(session.current?.name ?? "your Mac")").font(.footnote).foregroundStyle(Ink.muted)
                }
                VStack(spacing:0){
                    ForEach(menu.items){item in
                        selectRow(item.label,"cpu",chosen:pick.model==item.id,tint:Ink.sky){
                            guard pick.model != item.id else{return}
                            session.choose(.init(model:item.id,effort:"",priority:pick.priority))
                        }
                        if item.id != menu.items.last?.id{Divider().overlay(Ink.line).padding(.leading,36)}
                    }
                }
            }.frame(maxWidth:540,alignment:.leading).padding(.horizontal,20).padding(.vertical,18)
                .frame(maxWidth:.infinity)
        }
    }
    private func selectRow(_ title:String,_ symbol:String,chosen:Bool,tint:Color,action:@escaping ()->Void)->some View{
        Button(action:action){
            HStack(spacing:12){
                Image(systemName:symbol).frame(width:24).foregroundStyle(chosen ? tint:Ink.muted)
                Text(title).font(.body.weight(chosen ? .semibold:.regular)).multilineTextAlignment(.leading)
                Spacer(minLength:4)
                if chosen{Image(systemName:"checkmark.circle.fill").foregroundStyle(tint)}
            }.frame(minHeight:50).foregroundStyle(.white).contentShape(Rectangle())
        }.accessibilityAddTraits(chosen ? .isSelected:[])
    }
}
