import Foundation

// native/direct_capture.m is shared with the core. Run the read-only OS check
// away from input and drawing. The normal video frame path never calls it.
@_silgen_name("cp_direct_capture_status")
private func directCaptureStatus() -> Int32

enum DirectCapture:Int32,Error,Sendable {
    case ready=0, needsPermission, review, unknown, isolated

    static func check() async -> Self {
        await Task.detached(priority:.userInitiated){
            DirectCapture(rawValue:directCaptureStatus()) ?? .unknown
        }.value
    }

    static func requireReady() async throws {
        let result=await check()
        try Task.checkCancellation()
        guard result == .ready else{throw result}
    }

    var hold:RemoteViewHold? {
        switch self {
        case .review:return .macNotice
        case .unknown:return .unchecked
        case .isolated:return .pickerOnly
        case .ready,.needsPermission:return nil
        }
    }
}
