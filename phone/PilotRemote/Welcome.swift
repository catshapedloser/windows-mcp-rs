import SwiftUI
import AVFoundation
import VisionKit

enum Ink {
    static let paper = Color(red:0.059,green:0.062,blue:0.102)
    static let raised = Color(red:0.108,green:0.113,blue:0.168)
    static let line = Color.white.opacity(0.13)
    static let sky = Color(red:0.47,green:0.84,blue:1)
    static let petal = Color(red:1,green:0.66,blue:0.81)
    static let lilac = Color(red:0.75,green:0.68,blue:1)
    static let muted = Color(red:0.72,green:0.73,blue:0.82)
}
struct PipMark:View{
    var size:CGFloat
    var busy=false
    var worn:Kerchief?=nil
    @Environment(\.accessibilityReduceMotion) private var reduced
    var body:some View{
        TimelineView(.animation(minimumInterval:1/30,paused:reduced || !busy)){time in
            let t=time.date.timeIntervalSinceReferenceDate
            let beat = reduced || !busy ? 0.0 : sin(t*6.3)
            Image("Pip").resizable().interpolation(.none).scaledToFit()
                .frame(width:size,height:size)
                .overlay(alignment:.top){ if let worn { KerchiefView(worn:worn,size:size) } }
                .rotationEffect(.degrees(3.8*beat),anchor:.bottom)
                .offset(y:-size*0.047*max(0,beat))
                .overlay(alignment:.topTrailing){
                    if busy {
                        Circle().fill(Ink.sky).frame(width:size*0.15,height:size*0.15)
                            .overlay(Circle().stroke(Ink.paper,lineWidth:1.6))
                            .offset(x:size*0.02,y:size*(0.05-0.06*beat))
                    }
                }
        }.frame(width:size,height:size).padding(.bottom,worn==nil ? 0:size*(KerchiefView.depth-1))
            .accessibilityHidden(worn==nil).accessibilityLabel(worn?.spoken ?? "")
    }
}
private struct Viewfinder:Shape{
    func path(in r:CGRect)->Path{
        var p=Path()
        for x in [-1.0,1.0]{
            for y in [-1.0,1.0]{
                let a=x<0 ? r.minX:r.maxX,b=y<0 ? r.minY:r.maxY
                p.move(to:.init(x:a-x*35,y:b))
                p.addLine(to:.init(x:a-x*13,y:b))
                p.addQuadCurve(to:.init(x:a,y:b-y*13),control:.init(x:a,y:b))
                p.addLine(to:.init(x:a,y:b-y*35))
            }
        }
        return p
    }
}
private struct PairArt:View {
    let side:CGFloat
    @State private var bounce=false
    @Environment(\.accessibilityReduceMotion) private var reduced
    var body:some View{
        ZStack{
            Circle().fill(Ink.raised).frame(width:side*0.94,height:side*0.94)
            Circle().stroke(Ink.lilac.opacity(0.38),style:StrokeStyle(lineWidth:1.4,dash:[1.5,7]))
                .frame(width:side*1.08,height:side*1.08)
            PipMark(size:side*0.78)
            ForEach(0..<3,id:\.self){i in
                Image(systemName:"sparkle").font(.system(size:[24,14,20][i],weight:.bold))
                    .foregroundStyle([Ink.sky,Ink.petal,Ink.lilac][i])
                    .scaleEffect(bounce && !reduced ? 0.75:1)
                    .offset(x:[-0.55,0.59,0.56][i]*side,y:[-0.23,-0.28,0.21][i]*side)
            }
        }.frame(width:side*1.25,height:side*1.18).accessibilityHidden(true)
            .onAppear{withAnimation(.easeInOut(duration:1.2).repeatForever(autoreverses:true)){bounce=true}}
    }
}

struct PairHome:View {
    @ObservedObject var session:RemoteSession
    @State private var help=false
    @State private var cameraError=false
    var body:some View{
        GeometryReader{geo in
            let side=min(215,max(110,geo.size.height*0.22))
            let compact=geo.size.height<565 || !session.devices.isEmpty
            VStack(spacing:0){
                HStack{
                    Image(systemName:"pawprint.fill").foregroundStyle(Ink.petal)
                    Text("Pilot").font(.system(.title2,design:.rounded,weight:.bold))
                    if let build=PilotBuild.installed{
                        Text("Build "+build).font(.caption.monospacedDigit().weight(.medium))
                            .foregroundStyle(Ink.muted).accessibilityIdentifier("pilot.home.build")
                    }
                    Spacer()
                    Button{help=true} label:{Image(systemName:"questionmark.circle").font(.title2).frame(width:44,height:44)}
                        .foregroundStyle(Ink.muted).accessibilityLabel("Pairing help")
                }.padding(.bottom,6)
                ScrollView{
                    VStack(spacing:16){
                        Spacer(minLength:0)
                        if !compact {PairArt(side:side).padding(.bottom,8)}
                        if case .connecting(let name)=session.phase{
                            if compact{PipMark(size:66,busy:true)}
                            Text("Connecting to \(name)").font(.title2.bold())
                            if session.attempt>=3{
                                Text("I’ll keep trying while Pilot is open. Check Tailscale on both devices.")
                                    .font(.callout).foregroundStyle(Ink.muted)
                                Button("Try now"){session.retryNow()}.buttonStyle(.bordered).tint(Ink.sky)
                            }
                            Button("Cancel"){session.disconnect()}.foregroundStyle(Ink.sky)
                        }else if session.devices.isEmpty{
                            Text("Add your Mac").font(.system(.largeTitle,design:.rounded,weight:.bold))
                            Text("Enter your device code or scan the square in Pilot settings on your Mac.")
                                .foregroundStyle(Ink.muted).font(.body).lineSpacing(3)
                        }else{
                            Text("Your Macs").font(.system(.largeTitle,design:.rounded,weight:.bold)).frame(maxWidth:.infinity,alignment:.leading)
                            ForEach(session.devices,id:\.id){card in
                                HStack{
                                    Button{session.connect(card)} label:{
                                        HStack(spacing:14){
                                            Image(systemName:card.name.localizedCaseInsensitiveContains("book") ? "laptopcomputer":card.name.localizedCaseInsensitiveContains("mini") ? "macmini":"desktopcomputer").font(.title2).foregroundStyle(Ink.sky).frame(width:34)
                                            VStack(alignment:.leading,spacing:4){
                                                Text(card.name).font(.headline)
                                                Text((session.prepared(card) ? "Ready to pair":card.durable ? "Paired":"Recent")+"  ·  "+card.displayNumber)
                                                    .font(.caption.monospacedDigit()).foregroundStyle(Ink.muted)
                                            }
                                            Spacer()
                                            Image(systemName:"arrow.up.right").foregroundStyle(Ink.sky)
                                        }.contentShape(Rectangle()).frame(minHeight:48)
                                    }
                                    Menu{Button(session.prepared(card) ? "Remove invitation":"Forget",role:.destructive){session.forget(card)}} label:{
                                        Image(systemName:"ellipsis").frame(width:44,height:44)
                                    }.accessibilityLabel("Options for \(card.name)")
                                }.padding(.leading,16).padding(.trailing,4).padding(.vertical,8)
                                    .background(Ink.raised,in:RoundedRectangle(cornerRadius:18))
                            }
                        }
                        if case .disconnected(let reason)=session.phase{
                            Text(reason).font(.callout).foregroundStyle(Ink.petal)
                        }
                        Spacer(minLength:0)
                    }.frame(maxWidth:.infinity,minHeight:max(0,geo.size.height-270))
                        .multilineTextAlignment(.center)
                }.scrollBounceBehavior(.basedOnSize)
                if case .connecting=session.phase{}else{
                    Button{session.codeEntry=true} label:{
                        Label("Enter device code",systemImage:"number")
                            .font(.headline).frame(maxWidth:.infinity,minHeight:54)
                            .background(Ink.sky,in:Capsule()).foregroundStyle(Ink.paper)
                    }.padding(.top,8).accessibilityIdentifier("pair.enter")
                    Button{openScanner()} label:{
                        Label("Scan QR code",systemImage:"qrcode.viewfinder")
                            .font(.headline).foregroundStyle(Ink.sky).frame(maxWidth:.infinity,minHeight:46)
                    }.padding(.top,6).accessibilityIdentifier("pair.scan")
                    Text("Keep Tailscale on for both devices.").font(.footnote).foregroundStyle(Ink.muted)
                        .padding(.top,4).padding(.bottom,10)
                }
            }.frame(maxWidth:500).padding(.horizontal,24).frame(maxWidth:.infinity)
        }
        .onAppear{session.refreshDevices()}
        .alert("Use the camera to pair",isPresented:$cameraError){
            if AVCaptureDevice.authorizationStatus(for:.video) == .denied{
                Button("Open Settings"){if let url=URL(string:UIApplication.openSettingsURLString){UIApplication.shared.open(url)}}
            }
            Button("Close",role:.cancel){}
        } message:{Text("Pilot needs an available camera to read the code on your Mac.")}
        .sheet(isPresented:$help){PairHelp()}
    }
    private func openScanner(){
        Task{
            guard DataScannerViewController.isSupported,await AVCaptureDevice.requestAccess(for:.video),
                  DataScannerViewController.isAvailable else{cameraError=true;return}
            session.scanning=true
        }
    }
}
private struct PairHelp:View{
    @Environment(\.dismiss) private var dismiss
    var body:some View{
        NavigationStack{
            List{
                Section("On both devices"){
                    Text("Connect Tailscale to the same private network. Keep the Mac awake.")
                }
                Section("With a device code"){
                    Text("For a Mac already prepared for this iPhone, tap Enter device code. The six digits select the Mac. They won’t grant access from another phone.")
                }
                Section("On your Mac"){
                    Text("Open Pilot settings and choose Devices. Select what to share, then choose Pair iPhone.")
                    Text("For a Mac set up for this phone, enter its six digits. Otherwise scan the square or paste a private link. Remembered Macs appear here. You can pause or forget the link in Pilot on your Mac.")
                }
                Section("On this iPhone"){
                    Text("Tap the Mac name to switch. The link stays on this iPhone for 30 minutes after you leave. Choose Forget to remove it, or end sharing on the Mac.")
                }
            }.navigationTitle("Connect your Mac")
                .toolbar{Button("Done"){dismiss()}}
        }.presentationDetents([.medium,.large])
    }
}

struct PairScanner:View{
    @ObservedObject var session:RemoteSession
    var body:some View{
        ZStack{
            Color.black.ignoresSafeArea()
            ScannerCamera{code in session.useCode(code)} failed:{session.scanning=false;session.flash("Can’t start the camera. Try again.")}
                .ignoresSafeArea()
            VStack(spacing:18){
                HStack{
                    Button{session.scanning=false} label:{Image(systemName:"xmark").frame(width:44,height:44).background(.black.opacity(0.6),in:Circle())}
                        .accessibilityLabel("Cancel scan")
                    Spacer()
                }
                Spacer()
                Viewfinder().stroke(Ink.sky,style:.init(lineWidth:4,lineCap:.round))
                    .aspectRatio(1,contentMode:.fit).frame(maxWidth:320,maxHeight:320)
                Text("Point at the code in Pilot on your Mac.").font(.callout.weight(.medium))
                    .multilineTextAlignment(.center).padding(14).background(.black.opacity(0.72),in:Capsule())
                Spacer()
            }.padding(24)
        }.foregroundStyle(.white)
    }
}
private struct ScannerCamera:UIViewControllerRepresentable{
    let read:(String)->Void
    let failed:()->Void
    func makeCoordinator()->Reader{Reader(self)}
    func makeUIViewController(context:Context)->DataScannerViewController{
        let camera=DataScannerViewController(recognizedDataTypes:[.barcode(symbologies:[.qr])],qualityLevel:.balanced,
                                             recognizesMultipleItems:false,isHighFrameRateTrackingEnabled:false,
                                             isPinchToZoomEnabled:true,isGuidanceEnabled:false,isHighlightingEnabled:true)
        camera.delegate=context.coordinator
        DispatchQueue.main.async{do{try camera.startScanning()}catch{failed()}}
        return camera
    }
    static func dismantleUIViewController(_ ui:DataScannerViewController,coordinator:Reader){ui.stopScanning();ui.delegate=nil}
    func updateUIViewController(_ ui:DataScannerViewController,context:Context){}
    @MainActor final class Reader:NSObject,DataScannerViewControllerDelegate{
        private let parent:ScannerCamera
        private var complete=false
        init(_ parent:ScannerCamera){self.parent=parent}
        func dataScanner(_ camera:DataScannerViewController,didAdd added:[RecognizedItem],allItems:[RecognizedItem]){
            guard !complete else{return}
            for case .barcode(let item) in added{
                if let code=item.payloadStringValue,code.hasPrefix("pilot1."){
                    complete=true;camera.stopScanning();parent.read(code);return
                }
            }
        }
        func dataScanner(_ camera:DataScannerViewController,becameUnavailableWithError error:DataScannerViewController.ScanningUnavailable){parent.failed()}
    }
}
