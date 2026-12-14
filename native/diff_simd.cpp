#include <cstdint>
#include <cstring>
#include <algorithm>

#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#define WMCP_HAVE_NEON 1
#elif defined(__AVX2__)
#include <immintrin.h>
#define WMCP_HAVE_AVX2 1
#endif

extern "C" {

struct BgraDiffResult {
    uint64_t changed_pixels;
    uint32_t min_x;
    uint32_t min_y;
    uint32_t max_x;
    uint32_t max_y;
    uint64_t tile_mask[4];
    uint32_t simd_backend; // 0 = scalar, 1 = ARM64 NEON, 2 = x86 AVX2
    uint32_t _pad;
};

static inline void record_pixel(
    uint32_t x,
    uint32_t y,
    uint32_t width,
    uint32_t ty,
    uint64_t& changed,
    uint32_t& min_x,
    uint32_t& min_y,
    uint32_t& max_x,
    uint32_t& max_y,
    uint64_t tile_mask[4]
) {
    changed++;
    if (x < min_x) min_x = x;
    if (x > max_x) max_x = x;
    if (y < min_y) min_y = y;
    if (y > max_y) max_y = y;
    uint32_t tx = (x * 16u) / width;
    if (tx > 15u) tx = 15u;
    uint32_t bit = ty * 16u + tx;
    tile_mask[bit >> 6] |= (1ULL << (bit & 63u));
}

int wmcp_bgra_diff_simd(
    const uint8_t* prev,
    const uint8_t* curr,
    uint32_t width,
    uint32_t height,
    uint32_t stride_bytes,
    uint8_t channel_threshold,
    BgraDiffResult* out
) {
    if (!prev || !curr || !out || width == 0 || height == 0 || stride_bytes < width * 4u) {
        return -1;
    }

    uint64_t changed = 0;
    uint32_t min_x = width;
    uint32_t min_y = height;
    uint32_t max_x = 0;
    uint32_t max_y = 0;
    uint64_t tile_mask[4] = {0, 0, 0, 0};

#if defined(WMCP_HAVE_NEON)
    const uint32_t backend = 1;
    const uint8x16_t thresh_v = vdupq_n_u8(channel_threshold);
    // Mask off alpha channel (byte 3 of each BGRA pixel)
    static const uint8_t kRgbMaskBytes[16] = {
        0xFF, 0xFF, 0xFF, 0x00,
        0xFF, 0xFF, 0xFF, 0x00,
        0xFF, 0xFF, 0xFF, 0x00,
        0xFF, 0xFF, 0xFF, 0x00
    };
    const uint8x16_t rgb_mask = vld1q_u8(kRgbMaskBytes);

    for (uint32_t y = 0; y < height; ++y) {
        const uint8_t* row_p = prev + static_cast<size_t>(y) * stride_bytes;
        const uint8_t* row_c = curr + static_cast<size_t>(y) * stride_bytes;
        const uint32_t ty = std::min(15u, (y * 16u) / height);

        uint32_t x = 0;
        // 4x unrolled: 16 pixels (64 bytes) per iteration
        for (; x + 16u <= width; x += 16u) {
            const uint8_t* p = row_p + static_cast<size_t>(x) * 4u;
            const uint8_t* c = row_c + static_cast<size_t>(x) * 4u;

            uint8x16_t d0 = vandq_u8(vabdq_u8(vld1q_u8(p),      vld1q_u8(c)),      rgb_mask);
            uint8x16_t d1 = vandq_u8(vabdq_u8(vld1q_u8(p + 16), vld1q_u8(c + 16)), rgb_mask);
            uint8x16_t d2 = vandq_u8(vabdq_u8(vld1q_u8(p + 32), vld1q_u8(c + 32)), rgb_mask);
            uint8x16_t d3 = vandq_u8(vabdq_u8(vld1q_u8(p + 48), vld1q_u8(c + 48)), rgb_mask);

            uint8x16_t g0 = vcgtq_u8(d0, thresh_v);
            uint8x16_t g1 = vcgtq_u8(d1, thresh_v);
            uint8x16_t g2 = vcgtq_u8(d2, thresh_v);
            uint8x16_t g3 = vcgtq_u8(d3, thresh_v);

            uint8x16_t any = vorrq_u8(vorrq_u8(g0, g1), vorrq_u8(g2, g3));
            if (vmaxvq_u8(any) == 0) {
                continue;
            }

            uint32_t lanes[16];
            vst1q_u32(lanes,      vreinterpretq_u32_u8(g0));
            vst1q_u32(lanes + 4,  vreinterpretq_u32_u8(g1));
            vst1q_u32(lanes + 8,  vreinterpretq_u32_u8(g2));
            vst1q_u32(lanes + 12, vreinterpretq_u32_u8(g3));
            for (uint32_t k = 0; k < 16u; ++k) {
                if (lanes[k] != 0) {
                    record_pixel(x + k, y, width, ty, changed, min_x, min_y, max_x, max_y, tile_mask);
                }
            }
        }
        // Tail pixels
        for (; x < width; ++x) {
            const size_t off = static_cast<size_t>(x) * 4u;
            uint8_t db = row_p[off]     > row_c[off]     ? row_p[off] - row_c[off]         : row_c[off] - row_p[off];
            uint8_t dg = row_p[off + 1] > row_c[off + 1] ? row_p[off + 1] - row_c[off + 1] : row_c[off + 1] - row_p[off + 1];
            uint8_t dr = row_p[off + 2] > row_c[off + 2] ? row_p[off + 2] - row_c[off + 2] : row_c[off + 2] - row_p[off + 2];
            if (db > channel_threshold || dg > channel_threshold || dr > channel_threshold) {
                record_pixel(x, y, width, ty, changed, min_x, min_y, max_x, max_y, tile_mask);
            }
        }
    }

#elif defined(WMCP_HAVE_AVX2)
    const uint32_t backend = 2;
    const __m256i thresh_v = _mm256_set1_epi8(static_cast<char>(channel_threshold));
    const __m256i rgb_mask = _mm256_set1_epi32(0x00FFFFFF);

    for (uint32_t y = 0; y < height; ++y) {
        const uint8_t* row_p = prev + static_cast<size_t>(y) * stride_bytes;
        const uint8_t* row_c = curr + static_cast<size_t>(y) * stride_bytes;
        const uint32_t ty = std::min(15u, (y * 16u) / height);

        uint32_t x = 0;
        for (; x + 8u <= width; x += 8u) {
            const uint8_t* p = row_p + static_cast<size_t>(x) * 4u;
            const uint8_t* c = row_c + static_cast<size_t>(x) * 4u;
            __m256i vp = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(p));
            __m256i vc = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c));
            __m256i vmax = _mm256_max_epu8(vp, vc);
            __m256i vmin = _mm256_min_epu8(vp, vc);
            __m256i diff = _mm256_and_si256(_mm256_sub_epi8(vmax, vmin), rgb_mask);
            // Unsigned > threshold: subs_epu8(diff, thresh) != 0
            __m256i over = _mm256_subs_epu8(diff, thresh_v);
            __m256i eq0 = _mm256_cmpeq_epi32(over, _mm256_setzero_si256());
            int mask = ~_mm256_movemask_epi8(eq0);
            if (mask == 0) {
                continue;
            }
            for (uint32_t k = 0; k < 8u; ++k) {
                if ((mask & (0xF << (k * 4u))) != 0) {
                    record_pixel(x + k, y, width, ty, changed, min_x, min_y, max_x, max_y, tile_mask);
                }
            }
        }
        for (; x < width; ++x) {
            const size_t off = static_cast<size_t>(x) * 4u;
            uint8_t db = row_p[off]     > row_c[off]     ? row_p[off] - row_c[off]         : row_c[off] - row_p[off];
            uint8_t dg = row_p[off + 1] > row_c[off + 1] ? row_p[off + 1] - row_c[off + 1] : row_c[off + 1] - row_p[off + 1];
            uint8_t dr = row_p[off + 2] > row_c[off + 2] ? row_p[off + 2] - row_c[off + 2] : row_c[off + 2] - row_p[off + 2];
            if (db > channel_threshold || dg > channel_threshold || dr > channel_threshold) {
                record_pixel(x, y, width, ty, changed, min_x, min_y, max_x, max_y, tile_mask);
            }
        }
    }

#else
    const uint32_t backend = 0;
    for (uint32_t y = 0; y < height; ++y) {
        const uint8_t* row_p = prev + static_cast<size_t>(y) * stride_bytes;
        const uint8_t* row_c = curr + static_cast<size_t>(y) * stride_bytes;
        const uint32_t ty = std::min(15u, (y * 16u) / height);
        for (uint32_t x = 0; x < width; ++x) {
            const size_t off = static_cast<size_t>(x) * 4u;
            uint8_t db = row_p[off]     > row_c[off]     ? row_p[off] - row_c[off]         : row_c[off] - row_p[off];
            uint8_t dg = row_p[off + 1] > row_c[off + 1] ? row_p[off + 1] - row_c[off + 1] : row_c[off + 1] - row_p[off + 1];
            uint8_t dr = row_p[off + 2] > row_c[off + 2] ? row_p[off + 2] - row_c[off + 2] : row_c[off + 2] - row_p[off + 2];
            if (db > channel_threshold || dg > channel_threshold || dr > channel_threshold) {
                record_pixel(x, y, width, ty, changed, min_x, min_y, max_x, max_y, tile_mask);
            }
        }
    }
#endif

    out->changed_pixels = changed;
    if (changed > 0) {
        out->min_x = min_x;
        out->min_y = min_y;
        out->max_x = max_x;
        out->max_y = max_y;
    } else {
        out->min_x = 0;
        out->min_y = 0;
        out->max_x = 0;
        out->max_y = 0;
    }
    std::memcpy(out->tile_mask, tile_mask, sizeof(tile_mask));
    out->simd_backend = backend;
    out->_pad = 0;
    return 0;
}

} // extern "C"
