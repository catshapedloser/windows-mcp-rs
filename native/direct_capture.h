#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

// Direct, unpicked capture only. No prompting, no updates to system settings.
// Distinguish a pending OS decision from a missing grant. Preflight alone
// can be true during a pending decision.
enum CPDirectCapture {
    CPDirectReady = 0,
    CPDirectNeedsPermission = 1,
    CPDirectReview = 2,
    CPDirectUnknown = 3,
    CPDirectIsolated = 4
};
int32_t cp_direct_capture_status(void);

#ifdef __cplusplus
}
#endif
