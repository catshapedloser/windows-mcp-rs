#import <Foundation/Foundation.h>
#include <dlfcn.h>

// Test tool for the iPhone Duo SIMULATOR only: private SpringBoard API, broad simulator entitlements.
// It asks SpringBoard to fold or unfold, the way Apple's display tool does. Run it through fold.sh.
typedef struct { long long a; double duration; long long orientation; long long profile; BOOL wait; long long kind; double position; double h; } Settings;

@interface NSObject (DisplayTool)
- (void)swapDisplayWithSettings:(Settings)settings completion:(void (^)(long))done;
- (void)invalidate;
- (void)unlockForTestingWithCompletion:(void (^)(long))done;
@end

// The reply's argument differs by call, so it is only shown as a number: 0 means no error.
static void wait_for(void (^call)(void (^)(long))) {
    __block BOOL finished = NO;
    call(^(long result) {
        printf("reply 0x%lx\n", result);
        finished = YES;
    });
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:12];
    while (!finished && until.timeIntervalSinceNow > 0)
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
    if (!finished) printf("error: no reply\n");
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    @autoreleasepool {
        dlopen("/System/Library/PrivateFrameworks/SpringBoardFoundation.framework/SpringBoardFoundation", RTLD_NOW);
        dlopen("/System/Library/PrivateFrameworks/SpringBoardServices.framework/SpringBoardServices", RTLD_NOW);
        BOOL (*parse)(NSArray *, Settings *, NSError **) = dlsym(RTLD_DEFAULT, "SBFDisplayToolSwapSettingsFromArguments");
        NSMutableArray *args = [NSMutableArray array];
        for (int i = 1; i < argc; i++) [args addObject:@(argv[i])];
        Settings settings = {0};
        NSError *error = nil;
        if (!parse || !parse(args, &settings, &error)) { printf("error: %s\n", error.description.UTF8String); return 1; }
        printf("parsed kind=%lld position=%g wait=%d\n", settings.kind, settings.position, settings.wait);
        id service = [[NSClassFromString(@"SBSDisplayToolService") alloc] init];
        printf("service %s\n", [[service description] UTF8String]);
        wait_for(^(void (^done)(long)) { [service swapDisplayWithSettings:settings completion:done]; });
        printf("swapped\n");
        wait_for(^(void (^done)(long)) { [service unlockForTestingWithCompletion:done]; });
        [service invalidate];
    }
    return 0;
}
