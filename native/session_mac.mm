// Read-only. Never create a session, change power settings or wake a display.
#import <CoreGraphics/CGSession.h>
#import <Foundation/Foundation.h>
#import <IOKit/IOKitLib.h>
#import <unistd.h>

// The screen lock field is an OS implementation detail. Also require a logged
// in, on-console session belonging to this user. Unknown is not permission.
extern "C" int pilot_console_state() {
    @autoreleasepool {
        NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
        if (!session) return 0;
        if ([session[@"CGSSessionScreenIsLocked"] boolValue]) return 2;
        NSNumber *uid = session[(__bridge NSString *) kCGSessionUserIDKey];
        if (!uid || uid.unsignedIntValue != getuid() ||
            ![session[(__bridge NSString *) kCGSessionOnConsoleKey] boolValue] ||
            ![session[(__bridge NSString *) kCGSessionLoginDoneKey] boolValue]) return 3;
        return 1;
    }
}

// IOPM reports a closed lid even in supported external-display configurations.
// It is context for the user, never a reason to override the OS session state.
extern "C" int pilot_lid_state() {
    @autoreleasepool {
        io_service_t root = IOServiceGetMatchingService(kIOMainPortDefault,
                                                       IOServiceMatching("IOPMrootDomain"));
        if (!root) return -1;
        NSNumber *closed = CFBridgingRelease(IORegistryEntryCreateCFProperty(
            root, CFSTR("AppleClamshellState"), kCFAllocatorDefault, 0));
        IOObjectRelease(root);
        return closed ? closed.boolValue : -1;
    }
}
