#define __STDC_WANT_LIB_EXT1__ 1
#include <string.h>
#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import "direct_capture.h"

#include <atomic>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <condition_variable>
#include <chrono>
#include <vector>
#include <sys/time.h>

static uint64_t now_epoch_ms() {
    struct timeval tv;
    gettimeofday(&tv, nullptr);
    return static_cast<uint64_t>(tv.tv_sec) * 1000ULL + static_cast<uint64_t>(tv.tv_usec / 1000ULL);
}

// -----------------------------------------------------------------------------
// 1. Secure zeroize (SIMD-accelerated non-optimizable memset_s on macOS)
// -----------------------------------------------------------------------------
extern "C" void wmcp_secure_zeroize(uint8_t* ptr, size_t len) {
    if (!ptr || len == 0) return;
    memset_s(ptr, len, 0, len);
}

// -----------------------------------------------------------------------------
// 2. Metal Compute Shader Dirty-Rect BGRA Diff (< 0.5 ms on Apple Silicon)
// -----------------------------------------------------------------------------
struct RawBgraDiffResult {
    uint64_t changed_pixels;
    uint32_t min_x;
    uint32_t min_y;
    uint32_t max_x;
    uint32_t max_y;
    uint64_t tile_mask[4];
    uint32_t simd_backend; // 3 = metal
    uint32_t _pad;
};

struct MetalDiffParams {
    uint32_t width;
    uint32_t height;
    uint32_t stride_px;
    uint32_t threshold;
};

static NSString* const kMetalDiffShaderSource = @R"(
#include <metal_stdlib>
using namespace metal;

struct DiffParams {
    uint width;
    uint height;
    uint stride_px;
    uint threshold;
};

// out_stats layout (13 x uint32):
// [0] = changed_pixels
// [1] = min_x (init 0xFFFFFFFF)
// [2] = min_y (init 0xFFFFFFFF)
// [3] = max_x (init 0)
// [4] = max_y (init 0)
// [5..12] = 8 x uint32 tile_mask (256 bits for 16x16 grid)
kernel void bgra_diff_kernel(
    device const uchar4* prev [[buffer(0)]],
    device const uchar4* curr [[buffer(1)]],
    constant DiffParams& p [[buffer(2)]],
    device atomic_uint* out_stats [[buffer(3)]],
    uint2 gid [[thread_position_in_grid]],
    uint tid [[thread_index_in_threadgroup]]
) {
    threadgroup atomic_uint tg_changed;
    threadgroup atomic_uint tg_min_x;
    threadgroup atomic_uint tg_min_y;
    threadgroup atomic_uint tg_max_x;
    threadgroup atomic_uint tg_max_y;
    threadgroup atomic_uint tg_mask[8];

    if (tid == 0) {
        atomic_store_explicit(&tg_changed, 0u, memory_order_relaxed);
        atomic_store_explicit(&tg_min_x, 0xFFFFFFFFu, memory_order_relaxed);
        atomic_store_explicit(&tg_min_y, 0xFFFFFFFFu, memory_order_relaxed);
        atomic_store_explicit(&tg_max_x, 0u, memory_order_relaxed);
        atomic_store_explicit(&tg_max_y, 0u, memory_order_relaxed);
        for (uint i = 0; i < 8; ++i) {
            atomic_store_explicit(&tg_mask[i], 0u, memory_order_relaxed);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);

    uint y = gid.y;
    uint x_base = gid.x * 4u;
    if (y < p.height && x_base < p.width) {
        uint local_cnt = 0u;
        uint local_min_x = 0xFFFFFFFFu;
        uint local_max_x = 0u;
        uint row_off = y * p.stride_px;
        uint ty = (y * 16u) / p.height;
        uint thresh = p.threshold;

        for (uint k = 0u; k < 4u; ++k) {
            uint x = x_base + k;
            if (x >= p.width) break;
            uchar4 a = prev[row_off + x];
            uchar4 b = curr[row_off + x];
            uint db = uint(abs(int(a.x) - int(b.x)));
            uint dg = uint(abs(int(a.y) - int(b.y)));
            uint dr = uint(abs(int(a.z) - int(b.z)));
            if (db > thresh || dg > thresh || dr > thresh) {
                local_cnt += 1u;
                local_min_x = min(local_min_x, x);
                local_max_x = max(local_max_x, x);
                uint tx = (x * 16u) / p.width;
                uint bit = ty * 16u + tx;
                atomic_fetch_or_explicit(&tg_mask[bit >> 5], 1u << (bit & 31u), memory_order_relaxed);
            }
        }

        if (local_cnt > 0u) {
            atomic_fetch_add_explicit(&tg_changed, local_cnt, memory_order_relaxed);
            atomic_fetch_min_explicit(&tg_min_x, local_min_x, memory_order_relaxed);
            atomic_fetch_min_explicit(&tg_min_y, y, memory_order_relaxed);
            atomic_fetch_max_explicit(&tg_max_x, local_max_x, memory_order_relaxed);
            atomic_fetch_max_explicit(&tg_max_y, y, memory_order_relaxed);
        }
    }

    threadgroup_barrier(mem_flags::mem_threadgroup);

    if (tid == 0) {
        uint c = atomic_load_explicit(&tg_changed, memory_order_relaxed);
        if (c > 0u) {
            atomic_fetch_add_explicit(&out_stats[0], c, memory_order_relaxed);
            atomic_fetch_min_explicit(&out_stats[1], atomic_load_explicit(&tg_min_x, memory_order_relaxed), memory_order_relaxed);
            atomic_fetch_min_explicit(&out_stats[2], atomic_load_explicit(&tg_min_y, memory_order_relaxed), memory_order_relaxed);
            atomic_fetch_max_explicit(&out_stats[3], atomic_load_explicit(&tg_max_x, memory_order_relaxed), memory_order_relaxed);
            atomic_fetch_max_explicit(&out_stats[4], atomic_load_explicit(&tg_max_y, memory_order_relaxed), memory_order_relaxed);
            for (uint i = 0u; i < 8u; ++i) {
                uint m = atomic_load_explicit(&tg_mask[i], memory_order_relaxed);
                if (m != 0u) {
                    atomic_fetch_or_explicit(&out_stats[5u + i], m, memory_order_relaxed);
                }
            }
        }
    }
}
)";

struct MetalDiffContext {
    std::mutex mu;
    id<MTLDevice> device = nil;
    id<MTLCommandQueue> queue = nil;
    id<MTLComputePipelineState> pipeline = nil;
    id<MTLBuffer> prev_buf = nil;
    id<MTLBuffer> curr_buf = nil;
    id<MTLBuffer> stats_buf = nil;
    size_t buf_capacity = 0;
    std::atomic<bool> ready{false};
    std::atomic<bool> prewarmed{false};
};

static MetalDiffContext& metal_ctx() {
    static MetalDiffContext ctx;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        @autoreleasepool {
            id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
            if (!dev) return;
            id<MTLCommandQueue> q = [dev newCommandQueue];
            if (!q) return;
            NSError* err = nil;
            id<MTLLibrary> lib = [dev newLibraryWithSource:kMetalDiffShaderSource options:nil error:&err];
            if (!lib || err != nil) return;
            id<MTLFunction> fn = [lib newFunctionWithName:@"bgra_diff_kernel"];
            if (!fn) return;
            id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
            if (!pso || err != nil) return;
            id<MTLBuffer> stats = [dev newBufferWithLength:13 * sizeof(uint32_t)
                                                   options:MTLResourceStorageModeShared];
            if (!stats) return;
            ctx.device = dev;
            ctx.queue = q;
            ctx.pipeline = pso;
            ctx.stats_buf = stats;
            ctx.ready.store(true, std::memory_order_release);
        }
    });
    return ctx;
}

extern "C" int wmcp_metal_diff_ready() {
    return metal_ctx().ready.load(std::memory_order_acquire) ? 1 : 0;
}

static int run_metal_diff_impl(
    const uint8_t* prev,
    size_t prev_cap,
    const uint8_t* curr,
    size_t curr_cap,
    uint32_t width,
    uint32_t height,
    uint32_t stride_bytes,
    uint8_t channel_threshold,
    RawBgraDiffResult* out
) {
    if (!prev || !curr || !out || width == 0 || height == 0 || stride_bytes < width * 4u || (stride_bytes & 3u) != 0) {
        return -1;
    }
    auto& ctx = metal_ctx();
    if (!ctx.ready.load(std::memory_order_acquire)) {
        return -2;
    }

    const size_t total_bytes = static_cast<size_t>(stride_bytes) * static_cast<size_t>(height);
    const uintptr_t page_mask = 0x3FFFu; // 16 KB Apple Silicon page size
    const size_t aligned_len = (total_bytes + page_mask) & ~page_mask;

    std::lock_guard<std::mutex> lock(ctx.mu);
    @autoreleasepool {
        id<MTLBuffer> use_prev = nil;
        id<MTLBuffer> use_curr = nil;
        // Zero-copy path: succeeds whenever pointers are 16 KB aligned and backing capacities
        // cover the 16 KB-rounded length (guaranteed for VisionRing AlignedBgra buffers).
        if (((reinterpret_cast<uintptr_t>(prev) & page_mask) == 0) &&
            ((reinterpret_cast<uintptr_t>(curr) & page_mask) == 0) &&
            prev_cap >= aligned_len &&
            curr_cap >= aligned_len) {
            use_prev = [ctx.device newBufferWithBytesNoCopy:const_cast<uint8_t*>(prev)
                                                     length:aligned_len
                                                    options:MTLResourceStorageModeShared
                                                deallocator:nil];
            use_curr = [ctx.device newBufferWithBytesNoCopy:const_cast<uint8_t*>(curr)
                                                     length:aligned_len
                                                    options:MTLResourceStorageModeShared
                                                deallocator:nil];
        }
        if (!use_prev || !use_curr) {
            if (ctx.buf_capacity < aligned_len || !ctx.prev_buf || !ctx.curr_buf) {
                ctx.prev_buf = [ctx.device newBufferWithLength:aligned_len options:MTLResourceStorageModeShared];
                ctx.curr_buf = [ctx.device newBufferWithLength:aligned_len options:MTLResourceStorageModeShared];
                if (!ctx.prev_buf || !ctx.curr_buf) {
                    ctx.buf_capacity = 0;
                    return -3;
                }
                ctx.buf_capacity = aligned_len;
            }
            std::memcpy(ctx.prev_buf.contents, prev, total_bytes);
            std::memcpy(ctx.curr_buf.contents, curr, total_bytes);
            use_prev = ctx.prev_buf;
            use_curr = ctx.curr_buf;
        }

        uint32_t* stats = static_cast<uint32_t*>(ctx.stats_buf.contents);
        stats[0] = 0u;
        stats[1] = 0xFFFFFFFFu;
        stats[2] = 0xFFFFFFFFu;
        stats[3] = 0u;
        stats[4] = 0u;
        for (int i = 5; i < 13; ++i) stats[i] = 0u;

        MetalDiffParams params{width, height, stride_bytes / 4u, static_cast<uint32_t>(channel_threshold)};

        id<MTLCommandBuffer> cb = [ctx.queue commandBuffer];
        if (!cb) return -4;
        id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
        if (!enc) return -5;

        [enc setComputePipelineState:ctx.pipeline];
        [enc setBuffer:use_prev offset:0 atIndex:0];
        [enc setBuffer:use_curr offset:0 atIndex:1];
        [enc setBytes:&params length:sizeof(params) atIndex:2];
        [enc setBuffer:ctx.stats_buf offset:0 atIndex:3];

        NSUInteger gx = (static_cast<NSUInteger>(width) + 3u) / 4u;
        NSUInteger gy = static_cast<NSUInteger>(height);
        MTLSize threadsPerGroup = MTLSizeMake(16, 16, 1);
        MTLSize groupsPerGrid = MTLSizeMake((gx + 15u) / 16u, (gy + 15u) / 16u, 1);
        [enc dispatchThreadgroups:groupsPerGrid threadsPerThreadgroup:threadsPerGroup];
        [enc endEncoding];

        [cb commit];
        [cb waitUntilCompleted];
        if (cb.status == MTLCommandBufferStatusError) {
            return -6;
        }

        std::memset(out, 0, sizeof(RawBgraDiffResult));
        out->changed_pixels = static_cast<uint64_t>(stats[0]);
        if (stats[0] > 0u) {
            out->min_x = stats[1];
            out->min_y = stats[2];
            out->max_x = stats[3];
            out->max_y = stats[4];
        }
        for (int i = 0; i < 4; ++i) {
            uint64_t lo = static_cast<uint64_t>(stats[5 + i * 2]);
            uint64_t hi = static_cast<uint64_t>(stats[5 + i * 2 + 1]);
            out->tile_mask[i] = lo | (hi << 32);
        }
        out->simd_backend = 3; // metal
        return 0;
    }
}

/// Pre-warms the Metal compute pipeline, command queue, and fallback reusable buffers so Call 1
/// pays 0 ms cold shader compile or buffer allocation overhead.
extern "C" int wmcp_metal_prewarm() {
    auto& ctx = metal_ctx();
    if (!ctx.ready.load(std::memory_order_acquire)) {
        return 0;
    }
    if (ctx.prewarmed.load(std::memory_order_acquire)) {
        return 1;
    }
    // Pre-allocate reusable fallback buffers sized for 2560x1440x4 (14.75 MB, 16 KB aligned)
    // and execute one tiny 64x64 compute dispatch to fully warm the Metal GPU queue.
    const size_t warm_cap = 2560u * 1440u * 4u;
    {
        std::lock_guard<std::mutex> lock(ctx.mu);
        @autoreleasepool {
            if (ctx.buf_capacity < warm_cap || !ctx.prev_buf || !ctx.curr_buf) {
                ctx.prev_buf = [ctx.device newBufferWithLength:warm_cap options:MTLResourceStorageModeShared];
                ctx.curr_buf = [ctx.device newBufferWithLength:warm_cap options:MTLResourceStorageModeShared];
                if (ctx.prev_buf && ctx.curr_buf) {
                    ctx.buf_capacity = warm_cap;
                }
            }
        }
    }
    void* p0 = nullptr;
    void* p1 = nullptr;
    if (posix_memalign(&p0, 16384, 16384) == 0 && posix_memalign(&p1, 16384, 16384) == 0) {
        std::memset(p0, 0, 16384);
        std::memset(p1, 0, 16384);
        RawBgraDiffResult dummy{};
        run_metal_diff_impl(
            static_cast<const uint8_t*>(p0), 16384,
            static_cast<const uint8_t*>(p1), 16384,
            64, 64, 256, 8, &dummy
        );
        wmcp_secure_zeroize(static_cast<uint8_t*>(p0), 16384);
        wmcp_secure_zeroize(static_cast<uint8_t*>(p1), 16384);
    }
    if (p0) free(p0);
    if (p1) free(p1);
    ctx.prewarmed.store(true, std::memory_order_release);
    return 1;
}

extern "C" int wmcp_metal_bgra_diff(
    const uint8_t* prev,
    const uint8_t* curr,
    uint32_t width,
    uint32_t height,
    uint32_t stride_bytes,
    uint8_t channel_threshold,
    RawBgraDiffResult* out
) {
    size_t total_bytes = static_cast<size_t>(stride_bytes) * static_cast<size_t>(height);
    return run_metal_diff_impl(prev, total_bytes, curr, total_bytes, width, height, stride_bytes, channel_threshold, out);
}

extern "C" int wmcp_metal_bgra_diff_aligned(
    const uint8_t* prev,
    size_t prev_cap,
    const uint8_t* curr,
    size_t curr_cap,
    uint32_t width,
    uint32_t height,
    uint32_t stride_bytes,
    uint8_t channel_threshold,
    RawBgraDiffResult* out
) {
    return run_metal_diff_impl(prev, prev_cap, curr, curr_cap, width, height, stride_bytes, channel_threshold, out);
}

// -----------------------------------------------------------------------------
// 3. Continuous ScreenCaptureKit (SCStream) + SCScreenshotManager Capture
//    Triple-buffered lock-free pixel copy: st.mu is held ONLY for tiny slot/meta swaps.
// -----------------------------------------------------------------------------
struct SckState {
    std::mutex mu;
    std::mutex reader;
    std::condition_variable newFrame;
    std::vector<uint8_t> slots[3];
    int active_slot = 0;
    int reader_slot = -1;
    int writer_slot = -1;
    uint32_t width = 0;
    uint32_t height = 0;
    uint64_t frame_seq = 0;
    uint64_t last_ts_ms = 0;
    uint64_t fps_window_start_ms = 0;
    uint64_t fps_window_frames = 0;
    double measured_fps = 0.0;
    bool has_frame = false;
    bool pending_wipe[3] = {false, false, false};
    uint64_t wipe_epoch = 0;

    std::atomic<bool> active{false};
    std::atomic<bool> tcc_denied{false};
    std::atomic<uint64_t> total_frames{0};
    std::atomic<uint64_t> min_ingest_interval_ms{0};
    std::atomic<uint64_t> last_ingest_ms{0};

    SCStream* stream = nil;
    id<SCStreamOutput, SCStreamDelegate> delegate = nil;
    dispatch_queue_t sample_queue = nil;
};

static BOOL wmcp_str_contains_sensitive(NSString* s) {
    if (!s || s.length == 0) return NO;
    NSString* low = [s lowercaseString];
    static NSArray<NSString*>* patterns = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        patterns = @[
            @"1password", @"bitwarden", @"keychain access", @"passwords", @"keepassxc",
            @"private browsing", @"incognito", @"inprivate", @"private window"
        ];
    });
    for (NSString* p in patterns) {
        if ([low containsString:p]) {
            return YES;
        }
    }
    return NO;
}

// Exclude the entire companion, including panels created after the stream
// starts. Otherwise Pilot's ripple or a guide bubble can verify its own click.
static SCContentFilter* pilot_filter(SCShareableContent* content,SCDisplay* display) {
    NSMutableArray<SCRunningApplication*>* own = [NSMutableArray array];
    for (SCRunningApplication *app in content.applications) {
        if ([app.bundleIdentifier isEqualToString:@"com.circuitpaw.pilot"]) [own addObject:app];
    }
    NSMutableArray<SCWindow*>* excluded = [NSMutableArray array];
    for (SCWindow* w in content.windows) {
        NSString* appName = w.owningApplication ? w.owningApplication.applicationName : nil;
        NSString* title = w.title;
        if ([w.owningApplication.bundleIdentifier isEqualToString:@"com.circuitpaw.pilot"]) continue;
        if (wmcp_str_contains_sensitive(appName) || wmcp_str_contains_sensitive(title)) {
            [excluded addObject:w];
        }
    }
    return [[SCContentFilter alloc] initWithDisplay:display excludingApplications:own exceptingWindows:excluded];
}

extern "C" int wmcp_mac_pasteboard_is_concealed() {
    @autoreleasepool {
        NSPasteboard* pb = [NSPasteboard generalPasteboard];
        if (!pb) return 0;
        NSArray<NSPasteboardType>* types = [pb types];
        for (NSString* t in types) {
            NSString* low = [t lowercaseString];
            if ([low isEqualToString:@"org.nspasteboard.concealedtype"] ||
                [low isEqualToString:@"org.nspasteboard.transienttype"] ||
                [low isEqualToString:@"org.nspasteboard.autogeneratedtype"] ||
                [low containsString:@"concealedtype"] ||
                [low containsString:@"com.agilebits.onepassword"]) {
                return 1;
            }
        }
        return 0;
    }
}

static SckState& sck_state() {
    static SckState st;
    return st;
}

@interface WmcpSckStreamOutput : NSObject <SCStreamOutput, SCStreamDelegate>
@end

@implementation WmcpSckStreamOutput

- (void)stream:(SCStream*)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || !sampleBuffer) return;
    if (!CMSampleBufferIsValid(sampleBuffer)) return;

    {
        auto& st_thr = sck_state();
        uint64_t min_iv = st_thr.min_ingest_interval_ms.load(std::memory_order_acquire);
        if (min_iv == UINT64_MAX) return;
        if (min_iv > 0) {
            uint64_t now_t = now_epoch_ms();
            uint64_t prev_t = st_thr.last_ingest_ms.load(std::memory_order_acquire);
            if (prev_t > 0 && now_t >= prev_t && (now_t - prev_t) < min_iv) {
                return;
            }
            st_thr.last_ingest_ms.store(now_t, std::memory_order_release);
        }
    }
    CVImageBufferRef imageBuffer = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!imageBuffer) return;

    if (CVPixelBufferLockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }

    size_t w = CVPixelBufferGetWidth(imageBuffer);
    size_t h = CVPixelBufferGetHeight(imageBuffer);
    size_t bpr = CVPixelBufferGetBytesPerRow(imageBuffer);
    const uint8_t* base = static_cast<const uint8_t*>(CVPixelBufferGetBaseAddress(imageBuffer));

    if (base && w > 0 && h > 0 && bpr >= w * 4u) {
        auto& st = sck_state();
        size_t packed_stride = w * 4u;
        size_t total = packed_stride * h;
        uint64_t ts = now_epoch_ms();

        // 1. Reserve an off-slot under lock (nanoseconds).
        int write_slot = -1;
        uint64_t epoch = 0;
        {
            std::lock_guard<std::mutex> lock(st.mu);
            epoch = st.wipe_epoch;
            for (int i = 0; i < 3; ++i) {
                if (i != st.active_slot && i != st.reader_slot) {
                    write_slot = i;
                    break;
                }
            }
            if (write_slot >= 0) {
                st.writer_slot = write_slot;
            }
        }

        // 2. Copy pixel bytes completely OUTSIDE st.mu so readers never stall.
        if (write_slot >= 0) {
            auto& slot_vec = st.slots[write_slot];
            if (slot_vec.size() != total) {
                slot_vec.resize(total);
            }
            uint8_t* dst = slot_vec.data();
            if (bpr == packed_stride) {
                std::memcpy(dst, base, total);
            } else {
                for (size_t row = 0; row < h; ++row) {
                    std::memcpy(dst + row * packed_stride, base + row * bpr, packed_stride);
                }
            }

            // 3. Atomic/index swap under lock (nanoseconds).
            std::lock_guard<std::mutex> lock(st.mu);
            st.writer_slot = -1;
            if (st.pending_wipe[write_slot]) {
                if (!st.slots[write_slot].empty()) {
                    wmcp_secure_zeroize(st.slots[write_slot].data(), st.slots[write_slot].size());
                }
                st.pending_wipe[write_slot] = false;
            } else if (st.wipe_epoch == epoch) {
                st.active_slot = write_slot;
                st.width = static_cast<uint32_t>(w);
                st.height = static_cast<uint32_t>(h);
                st.frame_seq += 1;
                st.last_ts_ms = ts;
                st.has_frame = true;
                st.total_frames.fetch_add(1, std::memory_order_relaxed);
                st.newFrame.notify_all();

                if (st.fps_window_start_ms == 0) {
                    st.fps_window_start_ms = ts;
                    st.fps_window_frames = 1;
                } else {
                    st.fps_window_frames += 1;
                    uint64_t dt = ts - st.fps_window_start_ms;
                    if (dt >= 1000ULL) {
                        st.measured_fps = (static_cast<double>(st.fps_window_frames) * 1000.0) / static_cast<double>(dt);
                        st.fps_window_start_ms = ts;
                        st.fps_window_frames = 0;
                    }
                }
            } else {
                // Wipe occurred mid-copy: scrub immediately.
                wmcp_secure_zeroize(slot_vec.data(), slot_vec.size());
            }
        }
    }

    CVPixelBufferUnlockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly);
}

- (void)stream:(SCStream*)stream didStopWithError:(NSError*)error {
    (void)stream;
    (void)error;
    auto& st = sck_state();
    std::lock_guard<std::mutex> lock(st.mu);
    if (st.stream != stream) return;
    st.active.store(false, std::memory_order_release);
    st.stream = nil;
    st.delegate = nil;
}

@end

extern "C" int wmcp_sck_start(uint32_t display_id, uint32_t fps) {
    auto& st = sck_state();
    if (st.active.load(std::memory_order_acquire)) {
        return 0;
    }
    if (cp_direct_capture_status() != CPDirectReady) {
        st.tcc_denied.store(true, std::memory_order_release);
        return -10;
    }
    st.tcc_denied.store(false, std::memory_order_release);
    if (fps == 0 || fps > 60) fps = 30;

    @autoreleasepool {
        __block SCShareableContent* content = nil;
        __block NSError* content_err = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);

        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                   onScreenWindowsOnly:YES
                                                     completionHandler:^(SCShareableContent* c, NSError* err) {
            content = c;
            content_err = err;
            dispatch_semaphore_signal(sem);
        }];

        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
            return -11;
        }
        if (content_err != nil || !content || content.displays.count == 0) {
            if (content_err && content_err.code == -3801) {
                st.tcc_denied.store(true, std::memory_order_release);
            }
            return -12;
        }

        SCDisplay* target = content.displays.firstObject;
        if (display_id != 0) {
            for (SCDisplay* d in content.displays) {
                if (d.displayID == display_id) {
                    target = d;
                    break;
                }
            }
        }
        if (!target) return -13;

        SCContentFilter* filter = pilot_filter(content,target);
        SCStreamConfiguration* cfg = [[SCStreamConfiguration alloc] init];
        cfg.width = static_cast<size_t>(target.width);
        cfg.height = static_cast<size_t>(target.height);
        cfg.pixelFormat = kCVPixelFormatType_32BGRA;
        cfg.showsCursor = NO;
        cfg.minimumFrameInterval = CMTimeMake(1, static_cast<int32_t>(fps));
        cfg.queueDepth = 3;

        WmcpSckStreamOutput* delegate = [[WmcpSckStreamOutput alloc] init];
        SCStream* stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
        dispatch_queue_t q = dispatch_queue_create("com.windowsmcp.sck.samples", DISPATCH_QUEUE_SERIAL);

        NSError* add_err = nil;
        BOOL added = [stream addStreamOutput:delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:q error:&add_err];
        if (!added || add_err != nil) {
            return -14;
        }

        __block NSError* start_err = nil;
        dispatch_semaphore_t start_sem = dispatch_semaphore_create(0);
        [stream startCaptureWithCompletionHandler:^(NSError* err) {
            start_err = err;
            dispatch_semaphore_signal(start_sem);
        }];

        if (dispatch_semaphore_wait(start_sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
            return -15;
        }
        if (start_err != nil) {
            return -16;
        }

        std::lock_guard<std::mutex> lock(st.mu);
        st.stream = stream;
        st.delegate = delegate;
        st.sample_queue = q;
        st.active.store(true, std::memory_order_release);
        return 0;
    }
}

extern "C" void wmcp_sck_stop() {
    auto& st = sck_state();
    SCStream* stream = nil;
    {
        std::lock_guard<std::mutex> lock(st.mu);
        stream = st.stream;
        st.stream = nil;
        st.delegate = nil;
        st.active.store(false, std::memory_order_release);
    }
    if (stream) @autoreleasepool {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [stream stopCaptureWithCompletionHandler:^(NSError* err) {
            (void)err;
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 1 * NSEC_PER_SEC));
    }
}

// Only wait for a new producer frame. SCStream omits static frames.
extern "C" uint64_t pilot_wait_frame(uint64_t last, uint32_t wait_ms) {
    auto &st = sck_state();
    std::unique_lock<std::mutex> lock(st.mu);
    st.newFrame.wait_for(lock, std::chrono::milliseconds(wait_ms),
                         [&] { return st.has_frame && st.frame_seq != last; });
    return st.has_frame ? st.frame_seq : last;
}

extern "C" int wmcp_sck_copy_latest_bgra(
    uint8_t* out_buf,
    size_t out_cap,
    uint32_t* out_w,
    uint32_t* out_h,
    uint64_t* out_seq,
    uint64_t* out_ts_ms,
    uint64_t max_age_ms
) {
    auto& st = sck_state();
    // Triple buffering has one lease for readers. Concurrent snapshots and
    // verification must not return each other's active slot to the writer.
    std::lock_guard<std::mutex> lease(st.reader);
    int read_slot = -1;
    size_t needed = 0;

    {
        std::lock_guard<std::mutex> lock(st.mu);
        if (!st.has_frame || st.width == 0 || st.height == 0) {
            return -1;
        }
        bool stream_healthy = st.active.load(std::memory_order_acquire);
        uint64_t now = now_epoch_ms();
        // While SCStream is healthy and running, macOS omits callbacks on static frames;
        // never treat a valid static frame as stale (-3) unless the stream itself has stopped.
        if (!stream_healthy && max_age_ms > 0 && now > st.last_ts_ms && (now - st.last_ts_ms) > max_age_ms) {
            return -3;
        }
        read_slot = st.active_slot;
        needed = static_cast<size_t>(st.width) * static_cast<size_t>(st.height) * 4u;
        if (st.slots[read_slot].size() < needed) {
            return -1;
        }
        if (out_w) *out_w = st.width;
        if (out_h) *out_h = st.height;
        if (out_seq) *out_seq = st.frame_seq;
        if (out_ts_ms) *out_ts_ms = st.last_ts_ms;
        if (!out_buf || out_cap < needed) {
            return -2;
        }
        st.reader_slot = read_slot;
    }

    // Copy OUTSIDE st.mu so continuous stream callbacks never stall.
    std::memcpy(out_buf, st.slots[read_slot].data(), needed);

    {
        std::lock_guard<std::mutex> lock(st.mu);
        st.reader_slot = -1;
        if (read_slot >= 0 && st.pending_wipe[read_slot]) {
            if (!st.slots[read_slot].empty()) {
                wmcp_secure_zeroize(st.slots[read_slot].data(), st.slots[read_slot].size());
            }
            st.pending_wipe[read_slot] = false;
        }
    }
    return 0;
}

extern "C" int wmcp_sck_capture_once(
    uint32_t display_id,
    double x,
    double y,
    double w,
    double h,
    int full_display,
    int sharp,
    uint8_t* out_buf,
    size_t out_cap,
    uint32_t* out_w,
    uint32_t* out_h
) {
    if (cp_direct_capture_status() != CPDirectReady) {
        sck_state().tcc_denied.store(true, std::memory_order_release);
        return -10;
    }
    @autoreleasepool {
        __block SCShareableContent* content = nil;
        __block NSError* content_err = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                   onScreenWindowsOnly:YES
                                                     completionHandler:^(SCShareableContent* c, NSError* err) {
            content = c;
            content_err = err;
            dispatch_semaphore_signal(sem);
        }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
            return -11;
        }
        if (content_err != nil || !content || content.displays.count == 0) {
            return -12;
        }
        SCDisplay* target = content.displays.firstObject;
        if (display_id != 0) {
            for (SCDisplay* d in content.displays) {
                if (d.displayID == display_id) {
                    target = d;
                    break;
                }
            }
        } else if (!full_display) {
            CGFloat cx = x + w * 0.5;
            CGFloat cy = y + h * 0.5;
            CGRect req = CGRectMake(x, y, w > 1.0 ? w : 1.0, h > 1.0 ? h : 1.0);
            CGFloat best_area = 0.0;
            for (SCDisplay* d in content.displays) {
                CGRect db = CGDisplayBounds(d.displayID);
                if (CGRectContainsPoint(db, CGPointMake(cx, cy))) {
                    target = d;
                    break;
                }
                CGRect inter = CGRectIntersection(db, req);
                if (!CGRectIsNull(inter) && !CGRectIsEmpty(inter)) {
                    CGFloat area = inter.size.width * inter.size.height;
                    if (area > best_area) {
                        best_area = area;
                        target = d;
                    }
                }
            }
        }
        if (!target) return -13;

        SCContentFilter* filter = pilot_filter(content,target);
        SCStreamConfiguration* cfg = [[SCStreamConfiguration alloc] init];
        cfg.showsCursor = NO;
        if (full_display) {
            cfg.width = static_cast<size_t>(target.width);
            cfg.height = static_cast<size_t>(target.height);
        } else {
            CGRect db = CGDisplayBounds(target.displayID);
            cfg.sourceRect = CGRectMake(x - db.origin.x, y - db.origin.y, w, h);
            // A still is taken at point size, unless the display's own pixels are wanted.
            CGFloat per_point = sharp && filter.pointPixelScale > 1.0 ? filter.pointPixelScale : 1.0;
            cfg.width = static_cast<size_t>(w > 1.0 ? w * per_point : 1.0);
            cfg.height = static_cast<size_t>(h > 1.0 ? h * per_point : 1.0);
        }

        __block CGImageRef captured = nullptr;
        __block NSError* cap_err = nil;
        dispatch_semaphore_t cap_sem = dispatch_semaphore_create(0);
        [SCScreenshotManager captureImageWithFilter:filter
                                      configuration:cfg
                                  completionHandler:^(CGImageRef img, NSError* err) {
            if (img) {
                captured = CGImageRetain(img);
            }
            cap_err = err;
            dispatch_semaphore_signal(cap_sem);
        }];
        if (dispatch_semaphore_wait(cap_sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
            return -14;
        }
        if (cap_err != nil || !captured) {
            if (captured) CGImageRelease(captured);
            return -15;
        }

        size_t iw = CGImageGetWidth(captured);
        size_t ih = CGImageGetHeight(captured);
        size_t stride = iw * 4u;
        size_t needed = stride * ih;
        if (out_w) *out_w = static_cast<uint32_t>(iw);
        if (out_h) *out_h = static_cast<uint32_t>(ih);
        if (!out_buf || out_cap < needed) {
            CGImageRelease(captured);
            return -2;
        }

        CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
        if (!cs) {
            CGImageRelease(captured);
            return -16;
        }
        CGBitmapInfo bi = static_cast<CGBitmapInfo>(kCGBitmapByteOrder32Little) |
                          static_cast<CGBitmapInfo>(kCGImageAlphaPremultipliedFirst);
        CGContextRef ctx = CGBitmapContextCreate(out_buf, iw, ih, 8, stride, cs, bi);
        CGColorSpaceRelease(cs);
        if (!ctx) {
            CGImageRelease(captured);
            return -17;
        }
        CGContextDrawImage(ctx, CGRectMake(0, 0, static_cast<CGFloat>(iw), static_cast<CGFloat>(ih)), captured);
        CGContextRelease(ctx);
        CGImageRelease(captured);
        return 0;
    }
}


extern "C" int wmcp_sck_capture_window_once(
    uint32_t window_id,
    uint8_t* out_buf,
    size_t out_cap,
    uint32_t* out_w,
    uint32_t* out_h
) {
    if (window_id == 0) return -1;
    if (cp_direct_capture_status() != CPDirectReady) return -10;
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            __block SCShareableContent* content = nil;
            __block NSError* content_err = nil;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:NO
                                                         completionHandler:^(SCShareableContent* c, NSError* err) {
                content = c;
                content_err = err;
                dispatch_semaphore_signal(sem);
            }];
            if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
                return -11;
            }
            if (content_err != nil || !content) return -12;
            SCWindow* targetWin = nil;
            for (SCWindow* w in content.windows) {
                if (w.windowID == window_id) {
                    targetWin = w;
                    break;
                }
            }
            if (!targetWin) return -13;
            SCContentFilter* filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
            SCStreamConfiguration* cfg = [[SCStreamConfiguration alloc] init];
            cfg.showsCursor = NO;
            CGRect f = targetWin.frame;
            cfg.width = static_cast<size_t>(f.size.width > 1.0 ? f.size.width : 1.0);
            cfg.height = static_cast<size_t>(f.size.height > 1.0 ? f.size.height : 1.0);
            __block CGImageRef captured = nullptr;
            __block NSError* cap_err = nil;
            dispatch_semaphore_t cap_sem = dispatch_semaphore_create(0);
            [SCScreenshotManager captureImageWithFilter:filter
                                          configuration:cfg
                                      completionHandler:^(CGImageRef img, NSError* err) {
                if (img) captured = CGImageRetain(img);
                cap_err = err;
                dispatch_semaphore_signal(cap_sem);
            }];
            if (dispatch_semaphore_wait(cap_sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) != 0) {
                return -14;
            }
            if (cap_err != nil || !captured) {
                if (captured) CGImageRelease(captured);
                return -15;
            }
            size_t iw = CGImageGetWidth(captured);
            size_t ih = CGImageGetHeight(captured);
            size_t stride = iw * 4u;
            size_t needed = stride * ih;
            if (out_w) *out_w = static_cast<uint32_t>(iw);
            if (out_h) *out_h = static_cast<uint32_t>(ih);
            if (!out_buf || out_cap < needed) {
                CGImageRelease(captured);
                return -2;
            }
            CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
            if (!cs) { CGImageRelease(captured); return -16; }
            CGBitmapInfo bi = static_cast<CGBitmapInfo>(kCGBitmapByteOrder32Little) |
                              static_cast<CGBitmapInfo>(kCGImageAlphaPremultipliedFirst);
            CGContextRef ctx = CGBitmapContextCreate(out_buf, iw, ih, 8, stride, cs, bi);
            CGColorSpaceRelease(cs);
            if (!ctx) { CGImageRelease(captured); return -17; }
            CGContextDrawImage(ctx, CGRectMake(0, 0, static_cast<CGFloat>(iw), static_cast<CGFloat>(ih)), captured);
            CGContextRelease(ctx);
            CGImageRelease(captured);
            return 0;
        }
    }
    return -10;
}

extern "C" void wmcp_sck_set_idle_interval_ms(uint64_t ms) {
    sck_state().min_ingest_interval_ms.store(ms, std::memory_order_release);
    if (ms == 0) {
        sck_state().last_ingest_ms.store(0, std::memory_order_release);
    }
}

extern "C" void wmcp_sck_wipe_buffers() {
    auto& st = sck_state();
    std::lock_guard<std::mutex> lock(st.mu);
    st.wipe_epoch += 1;
    for (int i = 0; i < 3; ++i) {
        if (i == st.writer_slot || i == st.reader_slot) {
            st.pending_wipe[i] = true;
        } else if (!st.slots[i].empty()) {
            wmcp_secure_zeroize(st.slots[i].data(), st.slots[i].size());
            st.pending_wipe[i] = false;
        }
    }
    st.has_frame = false;
}

extern "C" void wmcp_sck_status(
    int* out_active,
    int* out_metal_ready,
    double* out_fps,
    uint64_t* out_frames,
    int* out_tcc_denied
) {
    auto& st = sck_state();
    if (out_active) *out_active = st.active.load(std::memory_order_acquire) ? 1 : 0;
    if (out_metal_ready) *out_metal_ready = wmcp_metal_diff_ready();
    if (out_frames) *out_frames = st.total_frames.load(std::memory_order_relaxed);
    if (out_tcc_denied) *out_tcc_denied = st.tcc_denied.load(std::memory_order_acquire) ? 1 : 0;
    if (out_fps) {
        std::lock_guard<std::mutex> lock(st.mu);
        *out_fps = st.measured_fps;
    }
}
