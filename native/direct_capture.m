#import "direct_capture.h"
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>

// Never start direct capture from a temporary build, an isolated proof or
// a guest. The system selection sheet can still supply a scoped filter.
// The in-bundle core sets PILOT_STATE_DIR explicitly, even in production.
static bool isolated(void) {
    const char *dir = getenv("PILOT_STATE_DIR");
    if (!dir) return false;
    NSString *path = [NSString stringWithUTF8String:dir];
    NSString *home = [NSHomeDirectory() stringByAppendingPathComponent:
        @"Library/Application Support/CircuitPaw Pilot"];
    return ![path isEqualToString:home] &&
           ![path isEqualToString:[home stringByAppendingString:@"/Phone"]];
}

static id readAttribute(AXUIElementRef item, CFStringRef name) {
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(item, name, &value) != kAXErrorSuccess) return nil;
    return CFBridgingRelease(value);
}

static bool pilotNotice(NSString *s) {
    if (![s isKindOfClass:NSString.class]) return false;
    s = s.lowercaseString;
    bool own = [s containsString:@"circuitpaw pilot"] || [s containsString:@"pilot for iphone"]
            || [s containsString:@"mac-mcp-rs"] || [s containsString:@"windows-mcp-rs"];
    return own && ([s containsString:@"window picker"] || [s containsString:@"your screen"]
                || [s containsString:@"screen recording"] || [s containsString:@"record the screen"]);
}

// A read-only look at system alert captions, never a general desktop scan.
// No values from edit controls, button reads or actions. Never copy the
// caption into a log, cache, network packet or a model prompt.
static int checkAlert(AXUIElementRef alert, int depth, int *remaining) {
    if (depth > 6 || --*remaining < 0) return CPDirectUnknown;
    NSString *role = readAttribute(alert, kAXRoleAttribute);
    if (!role) return CPDirectUnknown;
    if ([role isEqualToString:(__bridge NSString *)kAXStaticTextRole]) {
        id caption = readAttribute(alert, kAXValueAttribute);
        if (pilotNotice(caption) || pilotNotice(readAttribute(alert, kAXTitleAttribute))) {
            return CPDirectReview;
        }
        return CPDirectReady;
    }
    if (![role isEqualToString:(__bridge NSString *)kAXWindowRole] &&
        ![role isEqualToString:(__bridge NSString *)kAXGroupRole] &&
        ![role isEqualToString:(__bridge NSString *)kAXSheetRole]) return CPDirectReady;
    NSArray *children = readAttribute(alert, kAXChildrenAttribute);
    if (![children isKindOfClass:NSArray.class]) return CPDirectUnknown;
    for (id child in children) {
        int state = checkAlert((__bridge AXUIElementRef)child, depth+1, remaining);
        if (state != CPDirectReady) return state;
    }
    return CPDirectReady;
}

static int pendingNotice(void) {
    NSArray *centers = [NSRunningApplication runningApplicationsWithBundleIdentifier:@"com.apple.UserNotificationCenter"];
    if (!centers.count) return CPDirectReady;
    if (!AXIsProcessTrusted()) return CPDirectUnknown;
    for (NSRunningApplication *process in centers) {
        AXUIElementRef app = AXUIElementCreateApplication(process.processIdentifier);
        if (!app) return CPDirectUnknown;
        AXUIElementSetMessagingTimeout(app, 0.05);
        NSArray *windows = readAttribute(app, kAXWindowsAttribute);
        CFRelease(app);
        if (![windows isKindOfClass:NSArray.class]) return CPDirectUnknown;
        int remaining = 96;
        for (id window in windows) {
            int result = checkAlert((__bridge AXUIElementRef)window, 0, &remaining);
            if (result != CPDirectReady) return result;
        }
    }
    return CPDirectReady;
}

int32_t cp_direct_capture_status(void) {
    @autoreleasepool {
        if (isolated()) return CPDirectIsolated;
        int pending = pendingNotice();
        if (pending == CPDirectReview) return pending;
        if (!CGPreflightScreenCaptureAccess()) return CPDirectNeedsPermission;
        return pending;
    }
}
