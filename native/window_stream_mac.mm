// A live stream of one window at one pixel per point, covered or not, on any
// display. The system sends a frame only when the window changes. Only the
// newest frame is held; the reader keeps what it wants of it.
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <mutex>
#include <vector>

#include "direct_capture.h"

namespace {
struct Feed {
    std::mutex mu;
    std::condition_variable arrived;
    std::vector<uint8_t> frame;
    uint32_t w = 0, h = 0;
    uint64_t seq = 0;
    bool live = false;
};
Feed& feed() {
    static Feed f;
    return f;
}
// Touched only by the one reader thread.
SCStream* g_stream = nil;
id g_output = nil;
}  // namespace

API_AVAILABLE(macos(14.0))
@interface WmcpWindowOutput : NSObject <SCStreamOutput, SCStreamDelegate>
@end

@implementation WmcpWindowOutput
- (void)stream:(SCStream*)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !sample || !CMSampleBufferIsValid(sample)) return;
    // A frame for "nothing changed" carries no image.
    CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image || CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return;
    size_t w = CVPixelBufferGetWidth(image), h = CVPixelBufferGetHeight(image);
    size_t row = CVPixelBufferGetBytesPerRow(image);
    const uint8_t* base = static_cast<const uint8_t*>(CVPixelBufferGetBaseAddress(image));
    if (base && w && h && row >= w * 4u) {
        Feed& f = feed();
        std::lock_guard<std::mutex> lock(f.mu);
        f.frame.resize(w * h * 4u);
        for (size_t y = 0; y < h; ++y) std::memcpy(f.frame.data() + y * w * 4u, base + y * row, w * 4u);
        f.w = static_cast<uint32_t>(w);
        f.h = static_cast<uint32_t>(h);
        f.seq += 1;
        f.arrived.notify_all();
    }
    CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
}
- (void)stream:(SCStream*)stream didStopWithError:(NSError*)error {
    Feed& f = feed();
    std::lock_guard<std::mutex> lock(f.mu);
    f.live = false;
    f.arrived.notify_all();
}
@end

extern "C" void wmcp_window_stream_stop(void) {
    if (@available(macOS 14.0, *)) {
        if (g_stream) {
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            [g_stream stopCaptureWithCompletionHandler:^(NSError*) {
                dispatch_semaphore_signal(done);
            }];
            dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC));
        }
    }
    g_stream = nil;
    g_output = nil;
    Feed& f = feed();
    std::lock_guard<std::mutex> lock(f.mu);
    f.live = false;
    if (!f.frame.empty()) std::memset(f.frame.data(), 0, f.frame.size());
    f.frame.clear();
}

extern "C" int wmcp_window_stream_start(uint32_t window_id, uint32_t fps) {
    wmcp_window_stream_stop();
    if (window_id == 0 || fps == 0) return -1;
    if (cp_direct_capture_status() != CPDirectReady) return -10;
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            __block SCShareableContent* content = nil;
            dispatch_semaphore_t listed = dispatch_semaphore_create(0);
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:NO
                                                         completionHandler:^(SCShareableContent* c, NSError*) {
                content = c;
                dispatch_semaphore_signal(listed);
            }];
            if (dispatch_semaphore_wait(listed, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0 || !content) return -11;
            SCWindow* target = nil;
            for (SCWindow* w in content.windows) {
                if (w.windowID == window_id) {
                    target = w;
                    break;
                }
            }
            if (!target) return -13;
            SCContentFilter* filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:target];
            SCStreamConfiguration* cfg = [[SCStreamConfiguration alloc] init];
            CGRect frame = target.frame;
            cfg.width = static_cast<size_t>(frame.size.width > 1.0 ? frame.size.width : 1.0);
            cfg.height = static_cast<size_t>(frame.size.height > 1.0 ? frame.size.height : 1.0);
            cfg.pixelFormat = kCVPixelFormatType_32BGRA;
            cfg.showsCursor = NO;
            cfg.minimumFrameInterval = CMTimeMake(1, static_cast<int32_t>(fps));
            cfg.queueDepth = 3;
            WmcpWindowOutput* output = [[WmcpWindowOutput alloc] init];
            SCStream* stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:output];
            static dispatch_queue_t queue = dispatch_queue_create("com.circuitpaw.pilot.window", DISPATCH_QUEUE_SERIAL);
            NSError* add_error = nil;
            if (![stream addStreamOutput:output type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&add_error]) return -14;
            __block NSError* start_error = nil;
            dispatch_semaphore_t started = dispatch_semaphore_create(0);
            [stream startCaptureWithCompletionHandler:^(NSError* error) {
                start_error = error;
                dispatch_semaphore_signal(started);
            }];
            if (dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) return -15;
            if (start_error) return -16;
            g_stream = stream;
            g_output = output;
            Feed& f = feed();
            std::lock_guard<std::mutex> lock(f.mu);
            f.live = true;
            return 0;
        }
    }
    return -10;
}

// 0 a new frame, 1 none in time, -1 the stream ended, -2 the buffer is too small.
extern "C" int wmcp_window_stream_next(uint8_t* out, size_t cap, uint32_t* w, uint32_t* h, uint64_t* seq, uint32_t wait_ms) {
    Feed& f = feed();
    std::unique_lock<std::mutex> lock(f.mu);
    f.arrived.wait_for(lock, std::chrono::milliseconds(wait_ms), [&] {
        return !f.live || (f.seq != *seq && !f.frame.empty());
    });
    if (!f.live) return -1;
    if (f.seq == *seq || f.frame.empty()) return 1;
    *w = f.w;
    *h = f.h;
    if (f.frame.size() > cap) return -2;
    std::memcpy(out, f.frame.data(), f.frame.size());
    *seq = f.seq;
    return 0;
}
