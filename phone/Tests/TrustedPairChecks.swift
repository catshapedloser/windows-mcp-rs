#if PILOT_REMOTE_PROOF && os(macOS)
import Foundation
import Network

/// Own paired endpoint, device keychain item, and test cards only. Never
/// contact any physical phone or device configured outside this test.
@MainActor struct TrustedPairChecks {
    static func until(_ test:()->Bool,_ duration:Double=3.0) async -> Bool{
        let start=ContinuousClock.now
        while !test(),start.duration(to:.now)<Duration.seconds(duration) {
            try? await Task.sleep(for:.milliseconds(4))
        }
        return test()
    }
    static var verified=[String:Bool]()
    struct Failure:Error{}
    static func expect(_ name:String,_ ok:Bool)throws{
        verified[name]=ok
        if !ok{throw Failure()}
    }
    static func exercise() async throws{
        guard ProcessInfo.processInfo.environment["PILOT_LOOPBACK"]=="1",
              let dir=ProcessInfo.processInfo.environment["PILOT_PAIR_TEST"] else{exit(64)}
        let root=URL(fileURLWithPath:dir).appendingPathComponent("trusted-"+UUID().uuidString)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700])
        defer{try? FileManager.default.removeItem(at:root)}
        do{try await run(root)}catch{}
        let ok=verified.count>12 && verified["forgotten"]==true && verified.values.allSatisfy{$0}
        verified["passed"]=ok
        print(String(decoding:try JSONEncoder().encode(verified),as:UTF8.self))
        exit(ok ? 0:1)
    }
    static func run(_ dir:URL) async throws{
        verified.removeAll()
        let store=PhoneBookmark(dir)
        defer{_ = PhoneBookmark(dir).forget();_ = PhoneBookmark(dir).pending.forget()}
        let host=PhoneHost()
        host.begin(name:"Pairing check",pairing:.pairedPhone,remember:store)
        defer{host.end()}
        try expect("fresh",await until{host.offer != nil})
        guard let original=host.offer else{throw Failure()}
        try expect("no_bootstrap_persistence",!store.enroll(original))
        try expect("unclaimed_protected",store.pending.read()?.id==original.id && !store.saved)
        try expect("tasks_by_default",store.pending.marker?.sharing==nil)
        let allowed=PhoneBookmark.Sharing(policy:.control,detail:0)
        try expect("explicit_scope",store.pending.share(allowed))
        try expect("deadline_enforced",!original.pending(at:original.expires))
        host.end(quitting:true)
        let resumedStore=PhoneBookmark(dir)
        guard let beforeTap=resumedStore.pending.read() else{throw Failure()}
        host.restoreOffer(resumedStore,card:beforeTap)
        try expect("before_first_tap",await until{host.phase == .offering && host.offer?.id==original.id})
        try expect("original_deadline",host.offer?.expires==original.expires)
        var candidate:Invitation?
        let phone=PilotLink.phone(original)
        phone.start(state:{[weak phone] e in
            if case .online=e{phone?.send(.join,Data("pilot/1".utf8))}
        },receive:{kind,body in
            if kind == .provision,let saved=try? JSONDecoder().decode(Invitation.self,from:body) {
                Task{@MainActor in candidate=saved}
            }
        })
        try expect("joined",await until{host.linked})
        try expect("retired_on_join",!store.pending.saved && !resumedStore.pending.saved)
        phone.send(.remember)
        try expect("offered",await until{candidate != nil})
        guard let saved=candidate else{throw Failure()}
        try expect("separate_credential",saved.replaces(original))
        try expect("no_long_term_qr",saved.encoded.isEmpty && Invitation.delivered(try JSONEncoder().encode([saved])).isEmpty)
        try expect("requires_receipt",!store.saved)
        phone.send(.stored,Data(saved.id.utf8))
        try expect("keychain_saved",await until{host.persistence == .saved || host.persistence == .unavailable} && host.persistence == .saved)
        try expect("matching_keychain_readback",PhoneBookmark(dir).read()?.id==saved.id)
        try expect("carried_on_join",PhoneBookmark(dir).marker?.sharing==allowed)
        try expect("no_secret_in_marker",!(try Data(contentsOf:dir.appendingPathComponent("paired-iphone.json"))).contains(saved.key))
        phone.close()
        try expect("away",await until{host.phase == .reconnect})
        var closed=false
        let old=PilotLink.phone(original)
        old.start(state:{[weak old] e in
            if case .online=e{old?.send(.join,Data("pilot/1".utf8))}
            if case .closed=e{Task{@MainActor in closed=true}}
        },receive:{_,_ in })
        try expect("retired_first_join",await until{closed || host.linked} && !host.linked)
        old.close()
        host.end()
        let second=PhoneBookmark(dir)
        try expect("pause",second.enable(false) && !PhoneBookmark(dir).enabled)
        let paused=PhoneHost()
        paused.restore(second,card:saved)
        try expect("no_restore_when_paused",!paused.open)
        try expect("explicit_resume",second.enable(true))
        try expect("scope_survives_pause",PhoneBookmark(dir).marker?.sharing==allowed)
        try expect("remove_scope",second.share(nil) && PhoneBookmark(dir).marker?.sharing==nil)
        guard let ticket=PhoneBookmark(dir).read() else{throw Failure()}
        for i in 1...8{
            let another=PhoneHost()
            another.restore(PhoneBookmark(dir),card:ticket)
            try expect("listening_\(i)",await until{another.phase == .reconnect})
            let client=PilotLink.phone(ticket)
            client.start(state:{[weak client] e in
                if case .online=e{client?.send(.join,Data("pilot/1".utf8))}
            },receive:{_,_ in })
            try expect("restart_\(i)",await until{another.linked})
            client.close();another.end()
        }
        try expect("forgotten",second.forget() && !PhoneBookmark(dir).saved && second.read()==nil && store.read()==nil)
        let cancelled=PhoneHost()
        cancelled.begin(name:"Cancel check",pairing:.pairedPhone,remember:PhoneBookmark(dir))
        try expect("new_pair_unprivileged",await until{cancelled.offer != nil} && PhoneBookmark(dir).pending.marker?.sharing==nil)
        cancelled.end()
        try expect("cancel_drops_offer",!PhoneBookmark(dir).pending.saved)
    }
}
#if !PILOT_APP_PAIR_CHECK
@main struct PairChecksMain {
    static func main() async throws{try await TrustedPairChecks.exercise()}
}
#endif
#endif
