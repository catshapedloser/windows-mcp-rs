import AppKit

/// An unsent instruction may outline a literal control on this Mac. It cannot
/// click, start a provider request, change the prompt or produce a receipt.
@MainActor final class ControlPreview {
    enum Source { case editor, speech, phone }
    private enum State {
        case idle
        case finding(Source, UInt64)
        case showing(Source, UInt64)
        var source: Source? {
            switch self {
            case .idle: return nil
            case .finding(let source, _), .showing(let source, _): return source
            }
        }
    }
    private var state = State.idle
    private var pending: Task<Void, Never>?

    func update(_ text: String, source: Source, in app: Controller) {
        clear(in: app)
        guard app.visible, app.connected, app.workSession.phase.available, !app.presence.held,
              text.utf8.count <= 244 else { return }
        // Keep ordinary typing inside the editor. Only a possible pointing
        // request can reach the local, read only resolver.
        let words = Set(text.lowercased().split(whereSeparator: { !$0.isLetter }))
        guard !words.isDisjoint(with: ["point","highlight","circle","mark","outline"]),
              !words.isDisjoint(with: ["button","key","field","control","checkbox","box"]),
              !words.isDisjoint(with: ["in","on"]) else { return }
        let id=DispatchTime.now().uptimeNanoseconds
        state = .finding(source, id)
        pending = Task { [weak self, weak app] in
            if source == .editor {
                do { try await Task.sleep(for:.milliseconds(36)) } catch { return }
            }
            guard let self, let app, !Task.isCancelled, app.connected, !app.presence.held,
                  app.visible, app.workSession.phase.available,
                  case .finding(_,let current)=self.state, current==id else {return}
            app.wire.send(["kind":"point_preview","id":id,"text":text])
        }
    }

    func receive(_ packet: [String:Any], in app: Controller) {
        guard case .finding(let source,let id)=state,
              id==(packet["id"] as? NSNumber)?.uint64Value, app.visible, app.connected,
              app.workSession.phase.available, !app.presence.held,
              source != .editor || app.entry.isVisible,
              var mark=packet["mark"] as? [String:Any],
              mark["tag"] as? String=="pilot.aim",
              let title=mark["title"] as? String else {return}
        // A typed preview belongs to the local editor alone.
        if source == .editor { mark["local_preview"]=true }
        guard app.guides.apply([mark],home:.zero)==1 else{return}
        state = .showing(source, id)
        if source == .editor { app.entry.editor.setAccessibilityHelp("Previewing \(title). Press Return to keep the highlight.") }
        pending = Task { [weak self,weak app] in
            do { try await Task.sleep(for:.milliseconds(1450)) }catch{return}
            guard let self, let app, case .showing(_,let current)=self.state,current==id else{return}
            self.clear(in:app)
        }
    }
    func clear(_ source: Source?=nil, in app: Controller) {
        guard let previous=state.source, source==nil || previous==source else{return}
        pending?.cancel()
        pending=nil
        if case .showing = state {
            if previous == .editor { app.entry.editor.setAccessibilityHelp(nil) }
            app.guides.removePreview()
        }
        state = .idle
    }
}
