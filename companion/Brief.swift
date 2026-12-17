import Foundation

/// What goes in the bubble over her work: the gist, whole sentences, no markdown.
/// The full answer is kept in the history.
enum Brief {
    static let room=110
    static func line(_ reply:String)->(text:String,more:Bool){
        let lines=reply.split(whereSeparator:\.isNewline).map{line->String in
            var s=String(line).trimmingCharacters(in:.whitespaces)
            while let mark=["#","- ","* ","• "].first(where:s.hasPrefix){
                s=String(s.dropFirst(mark.count)).trimmingCharacters(in:.whitespaces)
            }
            for noise in ["**","__","`"]{s=s.replacingOccurrences(of:noise,with:"")}
            return s
        }.filter{!$0.isEmpty}
        let whole=lines.joined(separator:" ").split(whereSeparator:\.isWhitespace).joined(separator:" ")
        var kept=""
        var rest=Substring(whole)
        while !rest.isEmpty{
            // A sentence ends at . ? or ! followed by a space, so "3.5" stays whole.
            var end=rest.endIndex
            var i=rest.startIndex
            while i<rest.endIndex{
                let next=rest.index(after:i)
                if ".?!".contains(rest[i]),next==rest.endIndex || rest[next]==" "{end=next;break}
                i=next
            }
            let sentence=rest[rest.startIndex..<end].trimmingCharacters(in:.whitespaces)
            let joined=kept.isEmpty ? sentence:kept+" "+sentence
            if joined.count>room{break}
            kept=joined
            rest=rest[end...].drop(while:{$0==" "})
        }
        if kept.isEmpty{
            // One long sentence: stop at a natural break, never inside a word.
            let head=String(whole.prefix(room))
            var cut=head.lastIndex(where:{",;:(".contains($0)})
            if let at=cut,head.distance(from:head.startIndex,to:at)<40{cut=nil}
            let end=cut ?? head.lastIndex(of:" ") ?? head.endIndex
            kept=String(head[..<end]).trimmingCharacters(in:.whitespaces)+"…"
        }
        return (kept,kept != whole)
    }
}
