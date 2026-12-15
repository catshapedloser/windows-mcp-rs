#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Vision/Vision.h>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <malloc/malloc.h>

extern "C" {

static void noop_release_data(void*, const void*, size_t) {}

/// Runs Apple's native Vision framework (VNRecognizeTextRequest) directly on an in-memory
/// top-down BGRA pixel buffer (zero subprocesses, zero temp files).
/// On success returns 0 and allocates a UTF-8 JSON buffer in *out_json_utf8 (caller frees via wmcp_mac_vision_free).
int wmcp_mac_vision_ocr_bgra(
    const uint8_t* bgra,
    uint32_t width,
    uint32_t height,
    uint32_t stride_bytes,
    int accurate,
    char** out_json_utf8,
    size_t* out_len
) {
    if (!bgra || !out_json_utf8 || !out_len || width == 0 || height == 0 || stride_bytes < width * 4u) {
        return -1;
    }
    *out_json_utf8 = nullptr;
    *out_len = 0;
    int rc = 0;

    @autoreleasepool {
        const size_t total_bytes = static_cast<size_t>(stride_bytes) * static_cast<size_t>(height);
        CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
        if (!cs) {
            return -2;
        }
        CGDataProviderRef provider = CGDataProviderCreateWithData(nullptr, bgra, total_bytes, noop_release_data);
        if (!provider) {
            CGColorSpaceRelease(cs);
            return -3;
        }
        CGBitmapInfo bitmap_info = static_cast<CGBitmapInfo>(kCGBitmapByteOrder32Little) |
                                   static_cast<CGBitmapInfo>(kCGImageAlphaPremultipliedFirst);
        CGImageRef cg_image = CGImageCreate(
            width,
            height,
            8,
            32,
            stride_bytes,
            cs,
            bitmap_info,
            provider,
            nullptr,
            false,
            kCGRenderingIntentDefault
        );
        CGDataProviderRelease(provider);
        CGColorSpaceRelease(cs);
        if (!cg_image) {
            return -4;
        }

        VNRecognizeTextRequest* request = [[VNRecognizeTextRequest alloc] init];
        request.recognitionLevel = accurate ? VNRequestTextRecognitionLevelAccurate
                                            : VNRequestTextRecognitionLevelFast;
        request.usesLanguageCorrection = accurate ? YES : NO;

        VNImageRequestHandler* handler = [[VNImageRequestHandler alloc] initWithCGImage:cg_image options:@{}];
        NSError* err = nil;
        BOOL ok = [handler performRequests:@[request] error:&err];
        CGImageRelease(cg_image);

        if (!ok || err != nil) {
            return -5;
        }

        NSMutableArray* items = [NSMutableArray array];
        for (VNRecognizedTextObservation* obs in request.results) {
            NSArray<VNRecognizedText*>* cands = [obs topCandidates:1];
            if (cands.count == 0) continue;
            VNRecognizedText* top = cands[0];
            NSString* text = top.string ?: @"";
            if (text.length == 0) continue;
            CGRect bb = obs.boundingBox;
            double x = bb.origin.x * static_cast<double>(width);
            double y = (1.0 - bb.origin.y - bb.size.height) * static_cast<double>(height);
            double w = bb.size.width * static_cast<double>(width);
            double h = bb.size.height * static_cast<double>(height);
            double cx = x + w * 0.5;
            double cy = y + h * 0.5;
            [items addObject:@{
                @"text": text,
                @"confidence": @(top.confidence),
                @"x": @(static_cast<int32_t>(llround(x))),
                @"y": @(static_cast<int32_t>(llround(y))),
                @"w": @(static_cast<int32_t>(llround(w))),
                @"h": @(static_cast<int32_t>(llround(h))),
                @"cx": @(static_cast<int32_t>(llround(cx))),
                @"cy": @(static_cast<int32_t>(llround(cy))),
            }];
        }

        NSError* json_err = nil;
        NSData* data = [NSJSONSerialization dataWithJSONObject:items options:0 error:&json_err];
        if (!data || json_err != nil) {
            return -6;
        }

        size_t len = static_cast<size_t>(data.length);
        char* buf = static_cast<char*>(std::malloc(len + 1));
        if (!buf) {
            return -7;
        }
        if (len > 0) {
            std::memcpy(buf, data.bytes, len);
        }
        buf[len] = '\0';
        *out_json_utf8 = buf;
        *out_len = len;
        rc = 0;
    }
    malloc_zone_pressure_relief(nullptr, 0);
    return rc;
}

void wmcp_mac_vision_free(char* ptr) {
    if (ptr) {
        std::free(ptr);
    }
}

} // extern "C"
