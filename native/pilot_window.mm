// A one-window, one-turn stream. No desktop capture fallback, no audio, no
// disk cache. A model that falls behind gets the newest complete sample.
#import <AppKit/AppKit.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import "direct_capture.h"
#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <mutex>

@interface CPWindowFeed : NSObject <SCStreamOutput, SCStreamDelegate>{
@public
    std::mutex guard;
    std::condition_variable changed;
    uint64_t sequence;
    CVPixelBufferRef first;
    CVPixelBufferRef latest;
    pid_t owner;
    CGWindowID target;
    BOOL ended;
    int failure;
    SCStream *capture;
}
-(void)finish;
-(void)fail:(int)code;
-(void)start;
@end

@implementation CPWindowFeed
-(void)finish{[self fail:-2];}
-(void)fail:(int)code{
    SCStream *current=nil;
    {
        std::lock_guard<std::mutex> lock(guard);
        if(ended)return;
        ended=YES;failure=code;
        current=capture;
        capture=nil;
        if(first){CVPixelBufferRelease(first);first=nullptr;}
        if(latest){CVPixelBufferRelease(latest);latest=nullptr;}
    }
    changed.notify_all();
    if(@available(macOS 12.3,*)){
        if(current)[current stopCaptureWithCompletionHandler:^(NSError *){}];
    }
}
-(void)stream:(SCStream *)stream didStopWithError:(NSError *)error{
    [self fail:-4];
}
-(void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)kind{
    @autoreleasepool{
        if(@available(macOS 12.3,*)){
            if(kind!=SCStreamOutputTypeScreen || !sample || !CMSampleBufferIsValid(sample))return;
            NSArray *items=(__bridge NSArray*)CMSampleBufferGetSampleAttachmentsArray(sample,false);
            NSNumber *status=[items.firstObject objectForKey:SCStreamFrameInfoStatus];
            if(!status || status.integerValue==SCFrameStatusIdle)return;
            // WindowServer also suspends updates between changes on a static
            // window. No new sequence is generated. A stopped stream, blank
            // display or focus change ends the request. Rust validates the
            // active window and console again before any frame can be sent.
            if(status.integerValue==SCFrameStatusSuspended)return;
            if(status.integerValue==SCFrameStatusStopped){[self fail:-11];return;}
            if(status.integerValue==SCFrameStatusBlank){[self fail:-5];return;}
            if(status.integerValue!=SCFrameStatusComplete)return;
            CVPixelBufferRef frame=CMSampleBufferGetImageBuffer(sample);
            if(!frame || CVPixelBufferGetPixelFormatType(frame)!=kCVPixelFormatType_32BGRA)return;
            if(NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=owner){[self fail:-6];return;}
            {
                std::lock_guard<std::mutex> lock(guard);
                if(ended)return;
                if(sequence==0)first=CVPixelBufferRetain(frame);
                if(latest)CVPixelBufferRelease(latest);
                latest=CVPixelBufferRetain(frame);
                ++sequence;
            }
            changed.notify_all();
        }
    }
}
-(void)start{
    if(@available(macOS 14.0,*)){
        __weak CPWindowFeed *weak=self;
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
            completionHandler:^(SCShareableContent *content,NSError *error){
                @autoreleasepool{
                    CPWindowFeed *feed=weak;
                    if(!feed)return;
                    SCWindow *targetWindow=nil;
                    for(SCWindow *window in content.windows){
                        if(window.windowID==feed->target && window.owningApplication.processID==feed->owner &&
                           window.isOnScreen && window.windowLayer==0){targetWindow=window;break;}
                    }
                    if(error || !targetWindow || NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier!=feed->owner){
                        [feed fail:error ? -7:(!targetWindow ? -8:-9)];return;
                    }
                    auto frame=targetWindow.frame;
                    if(!(frame.size.width>=16 && frame.size.height>=16 && frame.size.width<32768 && frame.size.height<32768)){
                        [feed finish];return;
                    }
                    double scale=std::min({1.5,1152.0/frame.size.width,864.0/frame.size.height});
                    SCContentFilter *filter=[[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWindow];
                    SCStreamConfiguration *cfg=[[SCStreamConfiguration alloc] init];
                    cfg.width=std::max(2,(int)(frame.size.width*scale));
                    cfg.height=std::max(2,(int)(frame.size.height*scale));
                    cfg.pixelFormat=kCVPixelFormatType_32BGRA;
                    cfg.scalesToFit=YES;
                    cfg.showsCursor=NO;
                    cfg.ignoreShadowsSingleWindow=YES;
                    cfg.capturesAudio=NO;
                    cfg.queueDepth=4;
                    cfg.minimumFrameInterval=CMTimeMake(1,60);
                    SCStream *next=[[SCStream alloc] initWithFilter:filter configuration:cfg delegate:feed];
                    dispatch_queue_t lane=dispatch_queue_create("app.circuitpaw.window.latest",DISPATCH_QUEUE_SERIAL);
                    NSError *problem=nil;
                    if(![next addStreamOutput:feed type:SCStreamOutputTypeScreen sampleHandlerQueue:lane error:&problem]){
                        [feed finish];return;
                    }
                    {
                        std::lock_guard<std::mutex> lock(feed->guard);
                        if(feed->ended)return;
                        feed->capture=next;
                    }
                    [next startCaptureWithCompletionHandler:^(NSError *e){
                        CPWindowFeed *handle=weak;
                        if(e){[handle fail:-10];return;}
                        if(!handle){[next stopCaptureWithCompletionHandler:^(NSError *){}];return;}
                        bool cancelled;
                        {std::lock_guard<std::mutex> lock(handle->guard);cancelled=handle->ended;}
                        if(cancelled)[next stopCaptureWithCompletionHandler:^(NSError *){}];
                    }];
                }
            }];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,30*NSEC_PER_SEC),
                       dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{[weak finish];});
    }else{[self finish];}
}
@end

extern "C" void *cp_window_start(uint32_t window, int32_t owner){
    @autoreleasepool{
        if(!window || owner<=0 || cp_direct_capture_status()!=CPDirectReady)return nullptr;
        CPWindowFeed *item=[CPWindowFeed new];
        item->target=window;
        item->owner=owner;
        [item start];
        return (__bridge_retained void*)item;
    }
}
extern "C" void cp_window_cancel(void *ptr){
    @autoreleasepool{
        CPWindowFeed *item=(__bridge CPWindowFeed*)ptr;
        [item finish];
    }
}
extern "C" void cp_window_close(void *ptr){
    @autoreleasepool{
        CPWindowFeed *item=(__bridge_transfer CPWindowFeed*)ptr;
        [item finish];
    }
}
extern "C" int cp_window_read(void *ptr,uint64_t after,uint32_t waitMs,uint8_t *out,size_t cap,
                              uint32_t *width,uint32_t *height,uint64_t *seq){
    if(!ptr || !out || !width || !height || !seq)return -1;
    @autoreleasepool{
        CPWindowFeed *item=(__bridge CPWindowFeed*)ptr;
        CVPixelBufferRef selected=nullptr;
        {
            std::unique_lock<std::mutex> lock(item->guard);
            if(!item->changed.wait_for(lock,std::chrono::milliseconds(std::min(waitMs,2000u)),
                                       [&]{return item->ended || (item->latest && item->sequence>after);}))return 0;
            if(item->ended || !item->latest)return item->failure ? item->failure:-2;
            if(!after && item->first){
                selected=item->first;item->first=nullptr;*seq=1;
            }else{selected=CVPixelBufferRetain(item->latest);*seq=item->sequence;}
        }
        int code=-3;
        if(CVPixelBufferLockBaseAddress(selected,kCVPixelBufferLock_ReadOnly)==kCVReturnSuccess){
            size_t w=CVPixelBufferGetWidth(selected),h=CVPixelBufferGetHeight(selected);
            size_t stride=CVPixelBufferGetBytesPerRow(selected);
            auto *base=(const uint8_t*)CVPixelBufferGetBaseAddress(selected);
            if(base && w && h && w<=1152 && h<=864 && stride>=w*4 && cap>=w*h*4){
                for(size_t y=0;y<h;y++)std::memcpy(out+y*w*4,base+y*stride,w*4);
                *width=(uint32_t)w;*height=(uint32_t)h;code=1;
            }
            CVPixelBufferUnlockBaseAddress(selected,kCVPixelBufferLock_ReadOnly);
        }
        CVPixelBufferRelease(selected);
        return code;
    }
}
