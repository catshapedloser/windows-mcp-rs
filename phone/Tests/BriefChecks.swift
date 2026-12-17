// The bubble holds the gist. Offline; no screen.
//   swiftc -swift-version 5 -parse-as-library companion/Brief.swift phone/Tests/BriefChecks.swift -o /tmp/brief && /tmp/brief
@main enum BriefChecks {
    static func main(){
        precondition(Brief.line("Opened the Lobby Scanner ticket.")==("Opened the Lobby Scanner ticket.",false))
        let long="Jordan just wants an update on the scanner tray. He is asking whether the vendor has said anything back to anyone yet this week.\n\nHis note today at 10:35 says he is checking in."
        precondition(Brief.line(long)==("Jordan just wants an update on the scanner tray.",true))
        precondition(Brief.line("**Yes.** Two need you.\n- **First:** the scanner").text=="Yes. Two need you. First: the scanner")
        precondition(Brief.line("It is version 3.5 now.").text=="It is version 3.5 now.")
        let run=String(repeating:"really long words ",count:20)
        let cut=Brief.line(run)
        precondition(cut.more && cut.text.count<=Brief.room+1 && cut.text.hasSuffix("…"))
        precondition(!cut.text.dropLast().hasSuffix("lon"),"never inside a word")
        print("brief ok")
    }
}
