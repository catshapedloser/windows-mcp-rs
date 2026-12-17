import Foundation
import CryptoKit
import Security
import LocalAuthentication
import Darwin

/// One writer per process. Only owners of a private Pilot directory can use
/// the store. No file in this directory is used as input to another task.
final class RunStore: @unchecked Sendable {
    enum Fault:Error {case inaccessible,invalid,locked,missingKey}
    static let shared=RunStore()
    private let io=DispatchQueue(label:"app.circuitpaw.runs",qos:.utility)
    private let base:URL
    private let folder:URL
    private var key:SymmetricKey?
    private var prepared=false
    private var writes=0
    private var lastFailure:Fault?
    private(set) var maxCount=2000
    private static let suffix="cprun"
    private static let sizeLimit=256*1024*1024
    private static let singleLimit=1024*1024
    private let fm=FileManager.default
    private let service:String

    private init(){
        #if os(macOS)
        if let path=ProcessInfo.processInfo.environment["PILOT_STATE_DIR"],path.hasPrefix("/") {
            base=URL(fileURLWithPath:path,isDirectory:true)
        }else{
            base=FileManager.default.homeDirectoryForCurrentUser
                .appendingPathComponent("Library/Application Support/CircuitPaw Pilot",isDirectory:true)
        }
        #else
        base=FileManager.default.urls(for:.applicationSupportDirectory,in:.userDomainMask)[0]
        #endif
        folder=base.appendingPathComponent("Recent Runs",isDirectory:true)
        service=(Bundle.main.bundleIdentifier ?? "app.circuitpaw")+".local.runs.v1"
    }
    #if PILOT_RUN_TEST
    init(testDirectory:URL,key:SymmetricKey,limit:Int=2000){
        base=testDirectory
        folder=base.appendingPathComponent("Recent Runs",isDirectory:true)
        self.key=key;maxCount=limit
        service="never.use.in.tests"
    }
    #endif
    #if os(macOS)
    /// The key this app made for itself, before a helper held it.
    private func ownKey(asking:Bool)->HistoryKey.Answer{
        let query:[CFString:Any]=[
            kSecClass:kSecClassGenericPassword,kSecAttrService:service,
            kSecAttrAccount:"history",kSecAttrSynchronizable:false,
            kSecReturnData:true,kSecMatchLimit:kSecMatchLimitOne
        ]
        var value:CFTypeRef?
        let status=asking ? SecItemCopyMatching(query as CFDictionary,&value)
            :PairKeychain.quiet{SecItemCopyMatching(query as CFDictionary,&value)}
        return HistoryKey.Answer(status:status,data:value as? Data)
    }
    private func heldKey(create:Bool)throws->SymmetricKey{
        let sources=HistoryKey.Sources(
            held:HistoryKey.held,
            oldQuietly:{[self] in ownKey(asking:false)},
            oldAsking:{[self] in ownKey(asking:true)},
            keep:HistoryKey.keep,
            fresh:{SymmetricKey(size:.bits256).withUnsafeBytes{Data($0)}})
        let outcome=HistoryKey.resolve(sources,mayCreate:create,hasRecords:{[self] in (try? files().isEmpty) != true})
        switch outcome{
        case .key(let data):
            let found=SymmetricKey(data:data);key=found;return found
        case .locked:throw Fault.locked
        case .missing:throw Fault.missingKey
        }
    }
    #endif
    private func resolveKey(create:Bool)throws->SymmetricKey{
        if let key{return key}
        #if os(macOS)
        if HistoryKey.helperBundled{return try heldKey(create:create)}
        #endif
        // Do not touch credentials used for pairing or providers. No UI
        // is allowed on this path. If locked, leave existing history intact.
        let context=LAContext()
        context.interactionNotAllowed=true
        let identity:[CFString:Any]=[
            kSecClass:kSecClassGenericPassword,kSecAttrService:service,
            kSecAttrAccount:"history",kSecAttrSynchronizable:false
        ]
        var read=identity
        read[kSecUseAuthenticationContext]=context
        read[kSecReturnData]=true
        read[kSecMatchLimit]=kSecMatchLimitOne
        var value:CFTypeRef?
        let status=SecItemCopyMatching(read as CFDictionary,&value)
        if status==errSecSuccess,let data=value as? Data,data.count==32{
            let found=SymmetricKey(data:data);key=found;return found
        }
        guard status==errSecItemNotFound else{throw Fault.locked}
        guard create,try files().isEmpty else{throw Fault.missingKey}
        let generated=SymmetricKey(size:.bits256)
        var add=identity
        add[kSecUseAuthenticationContext]=context
        add[kSecAttrAccessible]=kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        add[kSecValueData]=generated.withUnsafeBytes{Data($0)}
        let created=SecItemAdd(add as CFDictionary,nil)
        guard created==errSecSuccess || created==errSecDuplicateItem else{throw Fault.locked}
        return try resolveKey(create:false)
    }
    private func isOwned(_ url:URL,directory:Bool)->Bool{
        var file=stat()
        guard lstat(url.path,&file)==0,file.st_uid==geteuid(),file.st_mode&0o077==0,
              (file.st_mode & S_IFMT)==(directory ? S_IFDIR:S_IFREG) else{return false}
        return directory || (file.st_nlink==1 && file.st_size>0 && file.st_size<=Self.singleLimit)
    }
    private func prepare()throws{
        if !prepared{
            if !fm.fileExists(atPath:folder.path){
                try fm.createDirectory(at:folder,withIntermediateDirectories:true,attributes:[.posixPermissions:0o700])
            }
            guard isOwned(folder,directory:true) else{throw Fault.inaccessible}
            var root=folder
            var attrs=URLResourceValues()
            attrs.isExcludedFromBackup=true
            try root.setResourceValues(attrs)
            prepared=true
        }
        guard isOwned(folder,directory:true) else{throw Fault.inaccessible}
    }
    private func files()throws->[URL]{
        let list=try fm.contentsOfDirectory(at:folder,includingPropertiesForKeys:[],options:.skipsHiddenFiles)
        return list.filter{ u in
            guard u.pathExtension==Self.suffix else{return false}
            let name=u.deletingPathExtension().lastPathComponent
            return UUID(uuidString:name)?.uuidString==name && isOwned(u,directory:false)
        }
    }
    private func sorted()throws->[(file:URL,modified:Date,size:Int)]{
        try files().compactMap{ u -> (file:URL,modified:Date,size:Int)? in
            guard let attrs=try? u.resourceValues(forKeys:[.contentModificationDateKey,.fileSizeKey]),
                  let date=attrs.contentModificationDate,let size=attrs.fileSize else{return nil}
            return (u,date,size)
        }.sorted{$0.modified>$1.modified}
    }
    private func write(_ run:PilotRun)throws{
        try prepare()
        let k=try resolveKey(create:true)
        let file=folder.appendingPathComponent(run.id.uuidString).appendingPathExtension(Self.suffix)
        let plain=try JSONEncoder().encode(run)
        guard let bytes=try AES.GCM.seal(plain,using:k,authenticating:Data(run.id.uuidString.utf8)).combined,
              bytes.count<=Self.singleLimit else{throw Fault.invalid}
        let temp=folder.appendingPathComponent("."+UUID().uuidString)
        var options:Data.WritingOptions=[.withoutOverwriting]
        #if os(iOS)
        options.insert(.completeFileProtection)
        #endif
        try bytes.write(to:temp,options:options)
        defer{try? fm.removeItem(at:temp)}
        try fm.setAttributes([.posixPermissions:0o600],ofItemAtPath:temp.path)
        guard isOwned(temp,directory:false) else{throw Fault.inaccessible}
        if fm.fileExists(atPath:file.path),!isOwned(file,directory:false){throw Fault.inaccessible}
        guard rename(temp.path,file.path)==0 else{throw Fault.inaccessible}
        writes+=1
        if writes==1 || writes%32==0 || maxCount<32{try trim(k)}
    }
    private func read(_ url:URL,key:SymmetricKey)throws->PilotRun{
        guard isOwned(url,directory:false) else{throw Fault.inaccessible}
        let id=url.deletingPathExtension().lastPathComponent
        let box=try AES.GCM.SealedBox(combined:Data(contentsOf:url))
        let plain=try AES.GCM.open(box,using:key,authenticating:Data(id.utf8))
        let run=try JSONDecoder().decode(PilotRun.self,from:plain)
        guard run.id.uuidString==id else{throw Fault.invalid}
        return run
    }
    private func trim(_ key:SymmetricKey)throws{
        var bytes=0
        for (i,entry) in try sorted().enumerated(){
            bytes+=entry.size
            guard i>=maxCount || bytes>Self.sizeLimit else{continue}
            // Only authenticated files created by this store can roll off.
            if (try? read(entry.file,key:key)) != nil {try fm.removeItem(at:entry.file)}
        }
    }
    func save(_ record:PilotRun){
        io.async{[self] in
            do{try write(record);lastFailure=nil}
            catch{lastFailure=error as? Fault ?? .inaccessible}
        }
    }
    struct Snapshot:Sendable{
        var records=[PilotRun]()
        var unreadable=0
        var fault:Fault?
        var total=0
    }
    func recent(limit:Int=80)async->Snapshot{
        await withCheckedContinuation{ continuation in
            io.async{[self] in
                var data=Snapshot(fault:lastFailure)
                do{
                    if fm.fileExists(atPath:folder.path){
                        try prepare()
                        let list=try sorted()
                        data.total=list.count
                        if !list.isEmpty{
                            let k=try resolveKey(create:false)
                            for x in list.prefix(max(0,min(limit,2000))) {
                                if let row=try? read(x.file,key:k){data.records.append(row)}
                                else{data.unreadable+=1}
                            }
                        }
                    }
                }catch{data.fault=error as? Fault ?? .inaccessible}
                continuation.resume(returning:data)
            }
        }
    }
    func flush(){io.sync{}}
}
