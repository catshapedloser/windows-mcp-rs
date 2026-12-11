// Small AppKit window for the macOS background-action tests (tests/mac/mac_test.py).
// Opens without activating (accessory app, never takes focus), at the bottom-right of the main screen.
// Build: swiftc -O TestWindow.swift -o /tmp/mcp-testwindow
import AppKit

final class Delegate: NSObject, NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate {
    var window: NSWindow!
    let status = NSTextField(labelWithString: "Clicks: 0")
    let field1 = NSTextField(string: "")
    let field2 = NSTextField(string: "")
    let check = NSButton(checkboxWithTitle: "MCP Test Check", target: nil, action: nil)
    let rows = ["Row Alpha", "Row Beta", "Row Gamma", "Row Delta", "Row Epsilon"]
    var clicks = 0

    func applicationDidFinishLaunching(_ n: Notification) {
        let scr = NSScreen.main!.visibleFrame
        let w: CGFloat = 460, h: CGFloat = 300
        window = NSWindow(contentRect: NSRect(x: scr.maxX - w - 20, y: scr.minY + 20, width: w, height: h),
                          styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.title = "MCP Test Window"
        let v = window.contentView!
        let button = NSButton(title: "MCP Test Button", target: self, action: #selector(press))
        button.frame = NSRect(x: 16, y: 252, width: 160, height: 30)
        status.frame = NSRect(x: 190, y: 258, width: 200, height: 20)
        field1.frame = NSRect(x: 16, y: 216, width: 200, height: 24)
        field1.placeholderString = "MCP Field One"
        field2.frame = NSRect(x: 230, y: 216, width: 200, height: 24)
        field2.placeholderString = "MCP Field Two"
        check.frame = NSRect(x: 16, y: 186, width: 200, height: 20)
        let table = NSTableView()
        table.addTableColumn(NSTableColumn(identifier: .init("c")))
        table.headerView = nil
        table.allowsMultipleSelection = true
        table.dataSource = self
        table.delegate = self
        let tsv = NSScrollView(frame: NSRect(x: 16, y: 16, width: 200, height: 160))
        tsv.documentView = table
        tsv.hasVerticalScroller = true
        let text = NSTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 160))
        text.string = (1...200).map { "MCP scroll line \($0)" }.joined(separator: "\n")
        let sv = NSScrollView(frame: NSRect(x: 230, y: 16, width: 210, height: 160))
        sv.documentView = text
        sv.hasVerticalScroller = true
        sv.setAccessibilityLabel("MCP Scroll Area")
        for x in [button, status, field1, field2, check, tsv, sv] as [NSView] { v.addSubview(x) }
        window.orderFrontRegardless()  // visible, but the app is not activated (focus stays where it is)
    }
    @objc func press() { clicks += 1; status.stringValue = "Clicks: \(clicks)" }
    func numberOfRows(in t: NSTableView) -> Int { rows.count }
    func tableView(_ t: NSTableView, viewFor c: NSTableColumn?, row: Int) -> NSView? {
        let f = NSTextField(labelWithString: rows[row]); return f
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let d = Delegate()
app.delegate = d
app.run()
