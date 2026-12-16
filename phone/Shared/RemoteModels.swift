import Foundation

/// Preferences describe only the next model turn. A phone cannot propose
/// a provider, endpoint or effort outside the active Mac's catalog.
struct RemotePick:Codable,Sendable,Equatable{
    enum Priority:String,Codable,Sendable,CaseIterable{
        case speed,balanced,quality
        var title:String{self == .speed ? "Faster":rawValue.capitalized}
    }
    var model:String
    var effort:String
    var priority:Priority
}

struct RemoteModels:Codable,Sendable,Equatable{
    struct Choice:Codable,Sendable,Equatable,Identifiable{
        let id:String
        let label:String
        let efforts:[String]
    }
    let items:[Choice]
    let selection:RemotePick
    var selected:Choice?{items.first{$0.id==selection.model}}
    func valid(_ pick:RemotePick)->Bool{
        if pick.model.isEmpty{return pick.effort.isEmpty}
        guard let item=items.first(where:{$0.id==pick.model}) else{return false}
        return pick.effort.isEmpty || item.efforts.contains(pick.effort)
    }
    static func title(_ effort:String)->String{
        switch effort{
        case "":return "Automatic"
        case "xhigh":return "Extra high"
        default:return effort.capitalized
        }
    }
}
