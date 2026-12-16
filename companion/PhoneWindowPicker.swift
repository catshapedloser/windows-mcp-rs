import AppKit
@preconcurrency import ScreenCaptureKit

/// The picker is presented only from a local click in Settings. A phone
/// packet can neither present it nor choose the window. Each instance is
/// discarded after one selection, a cancellation or a connection change.
@MainActor final class PhoneWindowPicker:NSObject,SCContentSharingPickerObserver{
    enum Outcome {case picked(SCContentFilter,RemoteScreen),cancelled,failed}
    private var result:((Outcome)->Void)?
    func present(_ handler:@escaping(Outcome)->Void){
        guard result==nil else{return}
        result=handler
        let picker=SCContentSharingPicker.shared
        var options=SCContentSharingPickerConfiguration()
        options.allowedPickerModes=[.singleWindow]
        options.allowsChangingSelectedContent=false
        if let id=Bundle.main.bundleIdentifier{options.excludedBundleIDs=[id]}
        picker.defaultConfiguration=options
        picker.add(self)
        picker.isActive=true
        picker.present(using:.window)
    }
    func dismiss(){complete(.cancelled)}
    private func complete(_ outcome:Outcome){
        guard let handler=result else{return}
        result=nil
        let picker=SCContentSharingPicker.shared
        picker.remove(self)
        picker.isActive=false
        handler(outcome)
    }
    nonisolated func contentSharingPicker(_ picker:SCContentSharingPicker,
                               didUpdateWith filter:SCContentFilter,for stream:SCStream?){
        guard stream==nil else{return}
        Task{@MainActor [weak self] in
            guard filter.style == .window,filter.includedWindows.count==1,
                  let window=filter.includedWindows.first,let app=window.owningApplication,
                  app.processID>0,app.processID != getpid(),window.isOnScreen,window.windowID>0
            else{self?.complete(.failed);return}
            self?.complete(.picked(filter,.window(window.windowID,app.processID)))
        }
    }
    nonisolated func contentSharingPicker(_ picker:SCContentSharingPicker,didCancelFor stream:SCStream?){
        guard stream==nil else{return}
        Task{@MainActor [weak self] in self?.complete(.cancelled)}
    }
    nonisolated func contentSharingPickerStartDidFailWithError(_ error:Error){
        Task{@MainActor [weak self] in self?.complete(.failed)}
    }
}
