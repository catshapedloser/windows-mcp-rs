import Foundation

/// A structured queue metric can be explained and shortened without a model.
/// Require an explicit subset, total, status and reason in a single sentence.
/// More than one distinct statement is left to the general document writer.
struct QueueFinding:Equatable,Sendable{
    let affected:Int,total:Int,objects:String,reason:String
    var statement:String{"\(affected) of the \(total) \(objects) are waiting for \(reason)."}
    var opinion:String{
        if affected*2>total{return "I’d start with \(reason). "+statement}
        return statement+" I’d check the other cases before making this the priority."
    }
    var draft:String{
        statement+" Who can take the next step and let us know when these will be reviewed?"
    }
    var concise:String{
        statement+" Who can take these?"
    }
    private static let pattern=try! NSRegularExpression(
       pattern:#"(?im)(?:^|[.!?]\s+)\s*(\d{1,6})\s+(?:out\s+)?of\s+(?:the\s+)?(\d{1,6})\s+((?:(?:open|overdue|outstanding|late|delayed|unresolved|pending)\s+)?(?:tickets|requests|orders|invoices|items|cases|returns|issues|claims))\s+(?:are\s+)?(?:still\s+)?(?:waiting\s+(?:on|for)|awaiting|pending|blocked\s+by)\s+(approval|review|parts|payment|a response|a signature|inspection|delivery|confirmation|a callback|a refund|stock|an update|a decision|assignment)[ \t]*(?=[.!?]|$)"#)
    static func read(_ source:String)->QueueFinding?{
        let text=String(source.prefix(24000)) as NSString
        let hits=pattern.matches(in:text as String,range:NSRange(location:0,length:text.length))
        var found:QueueFinding?
        for hit in hits{
            func part(_ i:Int)->String{text.substring(with:hit.range(at:i)).lowercased().split(whereSeparator:\.isWhitespace).joined(separator:" ")}
            guard let a=Int(part(1)),let t=Int(part(2)),a>1,t>=a else{return nil}
            let item=QueueFinding(affected:a,total:t,objects:part(3),reason:part(4))
            if let found,found != item{return nil}
            found=item
        }
        return found
    }
}
