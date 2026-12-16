import Foundation
import AppKit

/// The proof bundle opens a single file from its own Downloads fixture in
/// dedicated Chrome. It does not list, read or interact with any other tab.
enum BrowserFixture{
    typealias Dict=[String:Any]
    static let endpoint="http://127.0.0.1:9223/json/"
    static func open(_ file:URL)async->DocumentViewer.Receipt{
        guard let lab=DocumentRequest.labRoot,file.resolvingSymlinksInPath().path.hasPrefix(lab.resolvingSymlinksInPath().path+"/Downloads/"),
              let url=URL(string:endpoint+"new?about:blank") else{return .unverified}
        let config=URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest=4;config.timeoutIntervalForResource=12
        config.httpCookieStorage=nil;config.urlCache=nil
        let session=URLSession(configuration:config)
        defer{session.finishTasksAndInvalidate()}
        var target:String?,verified=false
        do{
            var req=URLRequest(url:url);req.httpMethod="PUT"
            let (data,_)=try await session.data(for:req)
            guard let obj=try JSONSerialization.jsonObject(with:data) as? Dict,
                  let id=obj["id"] as? String,id.range(of:"^[a-zA-Z0-9]{1,64}$",options:.regularExpression) != nil else{throw DocumentIssue.viewer}
            target=id
            let address=URL(string:"ws://127.0.0.1:9223/devtools/page/"+id)!
            let ws=session.webSocketTask(with:address)
            ws.resume()
            defer{ws.cancel(with:.normalClosure,reason:nil)}
            func ask(_ i:Int,_ name:String,_ p:Dict=[:])async throws->Dict{
                let msg=try JSONSerialization.data(withJSONObject:["id":i,"method":name,"params":p] as Dict)
                try await ws.send(.string(String(decoding:msg,as:UTF8.self)))
                for _ in 0..<25{
                    guard case .string(let text)=try await ws.receive(),
                       let doc=try JSONSerialization.jsonObject(with:Data(text.utf8)) as? Dict else{throw DocumentIssue.viewer}
                    if doc["id"] as? Int==i,let result=doc["result"] as? Dict{return result}
                }
                throw DocumentIssue.viewer
            }
            _=try await ask(1,"Page.navigate",["url":file.absoluteString])
            let started=CACurrentMediaTime()
            for n in 0..<30{
                try await Task.sleep(for:.milliseconds(80))
                let tree=try await ask(n+2,"Page.getFrameTree")
                guard let root=tree["frameTree"] as? Dict,let page=root["frame"] as? Dict,
                      let s=page["url"] as? String,let u=URL(string:s),u.standardizedFileURL.path==file.standardizedFileURL.path,
                      page["mimeType"] as? String=="application/pdf" else{continue}
                verified=true
                let elapsed=Int((CACurrentMediaTime()-started)*1000)
                try Data("\(elapsed)".utf8).write(to:PilotWire.directory.appendingPathComponent("browser-ms"),options:.atomic)
                break
            }
            guard verified else{throw DocumentIssue.viewer}
            try await Task.sleep(for:.milliseconds(500))
            let image=try await ask(83,"Page.captureScreenshot",["format":"png"])
            guard let raw=image["data"] as? String,let bytes=Data(base64Encoded:raw),bytes.count>1500 else{throw DocumentIssue.viewer}
            try bytes.write(to:PilotWire.directory.appendingPathComponent("DocumentInChrome.png"),options:.atomic)
        }catch{verified=false}
        guard let target,let close=URL(string:endpoint+"close/"+target),
              let (_,response)=try? await session.data(from:close),(response as? HTTPURLResponse)?.statusCode==200 else{return .unverified}
        return verified ? .verified("Chrome",0):.unverified
    }
}
