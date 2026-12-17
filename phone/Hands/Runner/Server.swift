import Foundation

/// A small HTTP/JSON server reached only over loopback or a tunnel (the developer tunnel to a Mac,
/// or a VPN on the phone), never straight from the Wi-Fi network. Requests are read on their own
/// threads; anything touching XCUITest is queued for the test's main thread.
final class Server {
    struct Request {
        let method: String
        let path: String
        let headers: [String: String]
        let body: Data
    }

    struct Reply {
        var status = 200
        var type = "application/json"
        var body = Data()
        /// Set to keep the connection open and keep sending. It gets the way to send.
        var live: ((_ send: (Data) -> Bool) -> Void)?

        static func json(_ object: [String: Any], status: Int = 200) -> Reply {
            let data = (try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes])) ?? Data()
            return Reply(status: status, body: data)
        }
    }

    private let token: String
    private let port: UInt16
    private var listener: Int32 = -1
    private let lock = NSLock()
    private var jobs: [() -> Void] = []
    private var source: CFRunLoopSource?
    private var loop: CFRunLoop?
    private var stopping = false
    /// Routes. Set before `start`.
    var handle: (Request) -> Reply = { _ in Reply(status: 404) }

    init(port: UInt16, token: String) {
        self.port = port
        self.token = token
    }

    var stopped: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopping
    }

    func start() throws {
        signal(SIGPIPE, SIG_IGN)
        // A program already holding the port on 127.0.0.1 alone would take its connections from a
        // socket bound to every address, and be sent the key. Refuse the port instead.
        var probe = sockaddr_in()
        probe.sin_family = sa_family_t(AF_INET)
        probe.sin_port = port.bigEndian
        probe.sin_addr.s_addr = inet_addr("127.0.0.1")
        let test = socket(AF_INET, SOCK_STREAM, 0)
        var reuse: Int32 = 1
        setsockopt(test, SOL_SOCKET, SO_REUSEADDR, &reuse, 4)
        let free = withUnsafePointer(to: &probe) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(test, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        } == 0
        close(test)
        guard free else {
            throw NSError(domain: "Hands", code: 48, userInfo: [NSLocalizedDescriptionKey: "port \(port) is taken by another program"])
        }
        listener = socket(AF_INET6, SOCK_STREAM, 0)
        var yes: Int32 = 1, no: Int32 = 0
        setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &yes, 4)
        // One socket for both kinds of address.
        setsockopt(listener, IPPROTO_IPV6, IPV6_V6ONLY, &no, 4)
        var address = sockaddr_in6()
        address.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
        address.sin6_family = sa_family_t(AF_INET6)
        address.sin6_port = port.bigEndian
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(listener, $0, socklen_t(MemoryLayout<sockaddr_in6>.size)) }
        }
        guard bound == 0, listen(listener, 8) == 0 else {
            throw NSError(domain: "Hands", code: Int(errno), userInfo: [NSLocalizedDescriptionKey: "cannot listen on port \(port): \(String(cString: strerror(errno)))"])
        }
        var context = CFRunLoopSourceContext()
        context.perform = { _ in }
        source = CFRunLoopSourceCreate(nil, 0, &context)
        loop = CFRunLoopGetCurrent()
        CFRunLoopAddSource(loop, source, .defaultMode)
        Thread.detachNewThread { [self] in
            while !stopped {
                let client = accept(listener, nil, nil)
                if client < 0 { continue }
                guard Self.reachedPrivately(client) else { close(client); continue }
                Thread.detachNewThread { [self] in serve(client) }
            }
        }
    }

    /// True when the connection arrived on loopback or on a tunnel interface.
    private static func reachedPrivately(_ client: Int32) -> Bool {
        var local = sockaddr_storage()
        var length = socklen_t(MemoryLayout<sockaddr_storage>.size)
        let got = withUnsafeMutablePointer(to: &local) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(client, $0, &length) }
        }
        guard got == 0 else { return false }
        func host(_ address: UnsafePointer<sockaddr>) -> String {
            var name = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(address, socklen_t(address.pointee.sa_len), &name, socklen_t(name.count), nil, 0, NI_NUMERICHOST) == 0 else { return "" }
            var text = String(cString: name)
            if let scope = text.firstIndex(of: "%") { text = String(text[..<scope]) }
            return text.hasPrefix("::ffff:") ? String(text.dropFirst(7)) : text
        }
        let mine = withUnsafePointer(to: &local) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { host($0) } }
        if mine == "::1" || mine.hasPrefix("127.") { return true }
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return false }
        defer { freeifaddrs(list) }
        return sequence(first: list, next: { $0?.pointee.ifa_next }).contains { entry in
            guard let entry, let address = entry.pointee.ifa_addr else { return false }
            return String(cString: entry.pointee.ifa_name).hasPrefix("utun") && host(address) == mine
        }
    }

    /// Runs on the main thread until `/stop`.
    func run() {
        while !stopped {
            drain()
            CFRunLoopRunInMode(.defaultMode, 1, true)
        }
        // Let the reply to `/stop` leave.
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.2))
        close(listener)
    }

    func stop() {
        lock.lock()
        stopping = true
        lock.unlock()
        wake()
    }

    private func wake() {
        if let source { CFRunLoopSourceSignal(source) }
        if let loop { CFRunLoopWakeUp(loop) }
    }

    private func drain() {
        while true {
            lock.lock()
            let job = jobs.isEmpty ? nil : jobs.removeFirst()
            lock.unlock()
            guard let job else { return }
            autoreleasepool { job() }
        }
    }

    /// Queues work for the main thread without waiting. Safe to call from the main thread itself.
    func later(_ work: @escaping () -> Void) {
        lock.lock()
        jobs.append(work)
        lock.unlock()
        wake()
    }

    /// Call from a request thread: runs on the main thread and waits for it.
    func onMain(_ work: @escaping () -> Reply) -> Reply {
        let done = DispatchSemaphore(value: 0)
        var reply = Reply(status: 500)
        lock.lock()
        jobs.append { reply = work(); done.signal() }
        lock.unlock()
        wake()
        done.wait()
        return reply
    }

    private func serve(_ client: Int32) {
        defer { close(client) }
        var limit = timeval(tv_sec: 10, tv_usec: 0)
        setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        guard let request = read(client) else { return }
        let reply: Reply
        if request.headers["authorization"] == "Bearer \(token)" {
            reply = handle(request)
        } else {
            reply = .json(["ok": false, "error": "wrong or missing key"], status: 401)
        }
        if let live = reply.live {
            guard Self.send(Data("HTTP/1.1 200 OK\r\nContent-Type: \(reply.type)\r\nConnection: close\r\n\r\n".utf8), to: client) else { return }
            live { Self.send($0, to: client) }
            return
        }
        var data = Data("HTTP/1.1 \(reply.status) \(reply.status == 200 ? "OK" : "Error")\r\nContent-Type: \(reply.type)\r\nContent-Length: \(reply.body.count)\r\nConnection: close\r\n\r\n".utf8)
        data.append(reply.body)
        _ = Self.send(data, to: client)
    }

    private static func send(_ data: Data, to client: Int32) -> Bool {
        data.withUnsafeBytes { bytes in
            var sent = 0
            while sent < bytes.count {
                let n = write(client, bytes.baseAddress!.advanced(by: sent), bytes.count - sent)
                if n <= 0 { return false }
                sent += n
            }
            return true
        }
    }

    private func read(_ client: Int32) -> Request? {
        var data = Data()
        var chunk = [UInt8](repeating: 0, count: 16_384)
        func more() -> Bool {
            let n = recv(client, &chunk, chunk.count, 0)
            guard n > 0, data.count < 1 << 20 else { return false }
            data.append(contentsOf: chunk[0..<n])
            return true
        }
        var split: Range<Data.Index>?
        repeat {
            guard more() else { return nil }
            split = data.range(of: Data("\r\n\r\n".utf8))
        } while split == nil
        let head = String(decoding: data[..<split!.lowerBound], as: UTF8.self).components(separatedBy: "\r\n")
        let first = head[0].split(separator: " ")
        guard first.count >= 2 else { return nil }
        var headers: [String: String] = [:]
        for line in head.dropFirst() {
            let pair = line.split(separator: ":", maxSplits: 1)
            if pair.count == 2 { headers[pair[0].lowercased()] = pair[1].trimmingCharacters(in: .whitespaces) }
        }
        let length = Int(headers["content-length"] ?? "") ?? 0
        guard length >= 0, length < 1 << 20 else { return nil }
        while data.count - split!.upperBound < length { guard more() else { return nil } }
        return Request(method: String(first[0]), path: String(first[1]), headers: headers,
                       body: data.subdata(in: split!.upperBound..<(split!.upperBound + length)))
    }
}
