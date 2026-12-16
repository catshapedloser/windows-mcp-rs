// Standalone, read-only probe for signed builds. Never starts capture.
#import "../../native/direct_capture.m"
#include <stdio.h>
int main(void) {
    @autoreleasepool {
        if (!pilotNotice(@"“CircuitPaw Pilot” is requesting to bypass the system private window picker and directly access your screen and audio.") ||
            !pilotNotice(@"Pilot for iPhone would like to record the screen.") ||
            pilotNotice(@"An unrelated app would like to record the screen.") ||
            pilotNotice(@"CircuitPaw Pilot has quit unexpectedly.") ||
            pilotNotice(@"A test mentioning Pilot alone and a private window picker")) return 2;
        int pending = pendingNotice();
        int direct = cp_direct_capture_status();
        if (pending == CPDirectReview && direct == CPDirectReady) return 3;
        setenv("PILOT_STATE_DIR", "/test/isolated", 1);
        if (cp_direct_capture_status() != CPDirectIsolated) return 4;
        printf("notice=%d direct=%d isolated=4 (zero captures)\n",pending,direct);
        return 0;
    }
}
