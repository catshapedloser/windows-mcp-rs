import SwiftUI

/// Opens only from a user action. No prompts, text or model output belong
/// on the desktop overlay or phone stream.
struct RecentRuns:View {
    @State private var snapshot=RunStore.Snapshot()
    @State private var enabled=RunMonitor.shared.enabled
    @State private var loading=true
    @State private var query=""
    private var records:[PilotRun] {
        if query.isEmpty{return snapshot.records}
        return snapshot.records.filter{ row in
            [row.shortID,row.request,row.model,row.route,row.state.rawValue,row.result].contains{$0.localizedCaseInsensitiveContains(query)}
        }
    }
    private func refresh()async{
        let result=await RunStore.shared.recent(limit:250)
        if !Task.isCancelled{snapshot=result;loading=false}
    }
    var body:some View{
        NavigationStack{
            List{
                Section{
                    Toggle("Save recent runs on this device",isOn:$enabled)
                        .onChange(of:enabled){_,value in RunMonitor.shared.setEnabled(value)}
                    Text("Includes submitted requests, voice corrections, model replies, actions and timing. No microphone recordings or screen images. Keeps up to 2,000 runs or 256 MB.")
                        .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal:false,vertical:true)
                    if snapshot.fault != nil{
                        Label("Local history is unavailable. Unlock this device and refresh.",systemImage:"lock.fill")
                            .foregroundStyle(.pink)
                    }
                    if snapshot.unreadable>0{Text("Some runs couldn’t be read. The originals are still on this device.").font(.caption)}
                }
                if loading{ProgressView()}
                else if records.isEmpty{
                    Text(query.isEmpty ? "Run a task to see how Pilot handled it.":"No matching runs.").foregroundStyle(.secondary)
                }else{
                    Section(snapshot.total>250 ? "Latest 250 runs":"Tasks"){
                        ForEach(records){row in
                            NavigationLink{RunDetail(run:row)}label:{
                                VStack(alignment:.leading,spacing:6){
                                    Text(row.title).lineLimit(2).font(.body.weight(.medium))
                                    HStack(alignment:.firstTextBaseline){
                                        RunStateLabel(row:row)
                                        Spacer()
                                        Text(row.start,format:.dateTime.month(.abbreviated).day().hour().minute()).foregroundStyle(.secondary)
                                    }.font(.caption)
                                    Text([row.origin.rawValue,"Build "+row.build,row.shortID].joined(separator:" · "))
                                        .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                                }.padding(.vertical,5)
                            }
                        }
                    }
                }
            }
            .navigationTitle("Recent runs")
            .searchable(text:$query,prompt:"Search requests, models or run IDs")
            .toolbar{
                Button{Task{await refresh()}}label:{Label("Refresh",systemImage:"arrow.clockwise")}
            }
            .task{await refresh()}
        }
    }
}

private struct RunStateLabel:View{
    let row:PilotRun
    var body:some View{
        let problem=[PilotRun.State.blocked,.lost,.unverified,.interrupted].contains(row.state)
        let verified=row.state == .changed || row.state == .read
        Label(row.state.rawValue,systemImage:problem ? "exclamationmark.circle":verified ? "checkmark.circle":"text.bubble")
            .foregroundStyle(problem ? Color.pink:verified ? Color.cyan:Color.secondary)
    }
}
private struct RunDetail:View{
    let run:PilotRun
    var body:some View{
        List{
            Section{
                RunStateLabel(row:run)
                Text(run.title).font(.body.weight(.medium)).textSelection(.enabled)
                if !run.result.isEmpty{Text(run.result).textSelection(.enabled)}
                LabeledContent("Run",value:run.shortID)
                LabeledContent("Input",value:run.origin.rawValue)
                LabeledContent("Build",value:run.build)
                if let other=run.otherBuild{LabeledContent("Mac build",value:other)}
                if !run.model.isEmpty{LabeledContent("Model",value:[run.model,run.effort].filter{!$0.isEmpty}.joined(separator:" · "))}
                if !run.route.isEmpty{LabeledContent("Route",value:run.route)}
                LabeledContent(run.state.done ? "Elapsed":"Last event",value:RemoteAnswer.duration(run.elapsed))
            }
            Section("What happened"){
                ForEach(run.steps.indices,id:\.self){i in
                    let point=run.steps[i]
                    HStack(alignment:.firstTextBaseline,spacing:12){
                        Text(RemoteAnswer.duration(point.ms)).font(.caption.monospacedDigit()).foregroundStyle(.secondary).frame(minWidth:62,alignment:.trailing)
                        VStack(alignment:.leading,spacing:4){
                            Text(point.event.rawValue+(point.times>1 ? " × \(point.times)":""))
                            if !point.info.isEmpty{Text(point.info).font(.callout).foregroundStyle(.secondary).textSelection(.enabled)}
                        }
                    }
                }
                if run.dropped>0{Text("\(run.dropped) intermediate events omitted.").font(.caption)}
            }
            if !run.response.isEmpty{
                Section{DisclosureGroup("Show reply"){Text(run.response).textSelection(.enabled)}}
            }
        }.navigationTitle("Run details")
    }
}
