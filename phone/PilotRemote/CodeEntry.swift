import SwiftUI
import Foundation

/// The six digits choose an invitation. They do not grant access by themselves.
/// Caches is app-private and excluded from iCloud device backups.
@MainActor enum DeviceInbox{
    private static func file(_ digits:String)->URL {
        URL.cachesDirectory.appendingPathComponent("PilotDevice"+digits+".pilot")
    }
    static func find(_ digits:String)->Invitation?{
        guard let digits=Invitation.digits(digits) else{return nil}
        let url=file(digits)
        guard let info=try? url.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey,.fileSizeKey]),
              info.isRegularFile==true,info.isSymbolicLink != true,let size=info.fileSize,size>0,size<12000 else{return nil}
        try? FileManager.default.setAttributes([.protectionKey:FileProtectionType.complete],ofItemAtPath:url.path)
        guard let data=try? Data(contentsOf:url) else{return nil}
        let approved=Invitation.delivered(data).filter{$0.number==digits}
        guard approved.count==1 else{return nil}
        return approved.first
    }
    static func offers()->[Invitation]{
        let names=(try? FileManager.default.contentsOfDirectory(atPath:URL.cachesDirectory.path)) ?? []
        return names.lazy.filter{$0.count==23 && $0.hasPrefix("PilotDevice") && $0.hasSuffix(".pilot")}
            .prefix(16).compactMap{find(String($0.dropFirst(11).prefix(6)))}
            .sorted{$0.name.localizedStandardCompare($1.name) == .orderedAscending}
    }
    static func consumed(_ item:Invitation){
        if find(item.number)?.id==item.id{try? FileManager.default.removeItem(at:file(item.number))}
    }
}

struct CodeEntry:View{
    @ObservedObject var session:RemoteSession
    @State private var input=""
    @State private var hint=""
    @FocusState private var focus:Bool
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduce
    var body:some View{
        NavigationStack{
            ZStack{
                Ink.paper.ignoresSafeArea()
                ScrollView{
                    VStack(spacing:focus ? 12:18){
                        if !focus{PipMark(size:62,busy:!input.isEmpty)}
                        Text("Which Mac?").font(.system(.title,design:.rounded,weight:.bold))
                        Text("Enter the six digits for a Mac set up for this iPhone.")
                            .font(.callout).foregroundStyle(Ink.muted).lineSpacing(3)
                            .fixedSize(horizontal:false,vertical:true)
                        TextField("000 000",text:$input)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                            .keyboardType(.numberPad).focused($focus)
                            .font(.system(size:34,weight:.semibold,design:.rounded).monospacedDigit())
                            .foregroundStyle(Ink.sky).multilineTextAlignment(.center).tint(Ink.petal)
                            .frame(minHeight:69).background(Ink.raised,in:RoundedRectangle(cornerRadius:22))
                            .overlay{RoundedRectangle(cornerRadius:22).stroke(!hint.isEmpty ? Ink.petal:focus ? Ink.sky:Ink.line,lineWidth:1.4)}
                            .onChange(of:input){_,value in
                                hint=""
                                if value.hasPrefix("pilot1.") {use(value);return}
                                let numbers=String(value.filter{$0.isASCII && $0.isNumber})
                                if numbers.count>6{input="";return}
                                let formatted=numbers.count>3 ? String(numbers.prefix(3))+" "+String(numbers.dropFirst(3)):numbers
                                // Rewriting the field while it is being typed in drops digits.
                                if value != numbers{input=numbers;return}
                                if numbers.count==6 && session.codeEntry{use(formatted)}
                            }
                            .accessibilityLabel("Six digit device code")
                            .accessibilityIdentifier("pair.digits")
                        if !hint.isEmpty{
                            Text(hint).foregroundStyle(Ink.petal).font(.callout).fixedSize(horizontal:false,vertical:true)
                        }
                        Button{use(input)}label:{
                            Label("Connect",systemImage:"arrow.right.circle.fill")
                                .font(.headline).frame(maxWidth:.infinity,minHeight:54)
                                .background(Ink.sky,in:Capsule()).foregroundStyle(Ink.paper)
                        }.disabled(Invitation.digits(input)==nil)
                            .opacity(Invitation.digits(input)==nil ? 0.54:1)
                            .accessibilityIdentifier("pair.connect")
                        HStack(spacing:10){
                            Text("Have a private link?").font(.subheadline).foregroundStyle(Ink.muted)
                            PasteButton(payloadType:String.self){values in if let text=values.first{use(text)}}
                                .tint(Ink.lilac).foregroundStyle(Ink.paper)
                        }
                    }.frame(maxWidth:386).padding(.horizontal,23).padding(.top,16).padding(.bottom,12)
                        .frame(maxWidth:.infinity).multilineTextAlignment(.center)
                }.scrollDismissesKeyboard(.interactively)
            }.preferredColorScheme(.dark)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar{ToolbarItem(placement:.cancellationAction){Button("Cancel"){dismiss()}}}
        }.tint(Ink.sky)
            .task{
                try? await Task.sleep(for:.milliseconds(140))
                if !Task.isCancelled{focus=true}
                #if PILOT_REMOTE_PROOF && targetEnvironment(simulator)
                if let example=session.trialNumber{
                    try? await Task.sleep(for:.milliseconds(760))
                    for digit in example{
                        guard !Task.isCancelled else{return}
                        input.append(digit)
                        try? await Task.sleep(for:.milliseconds(180))
                    }
                }
                #endif
            }
    }
    private func use(_ source:String){
        let s=source.trimmingCharacters(in:.whitespacesAndNewlines)
        if session.enterCode(s){
            focus=false;input="";dismiss()
        }else{
            if s.hasPrefix("pilot1.") {input=""}
            if Invitation.digits(s) != nil{focus=false}
            withAnimation(reduce ? nil:.snappy(duration:0.14)){
                hint=s.hasPrefix("pilot1.") ? "That link expired. Copy a new one from your Mac.":"No invitation for that number on this iPhone. Check the digits or paste a new link from Pilot on the Mac."
            }
        }
    }
}
