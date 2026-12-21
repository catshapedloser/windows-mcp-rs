#import "Private.h"
#import <objc/message.h>
#import <objc/runtime.h>

// Declared here only. Classes are looked up by name, so nothing private is linked.
@interface XCPointerEventPath : NSObject
- (instancetype)initForTouchAtPoint:(CGPoint)point offset:(double)offset;
- (instancetype)initForTextInput;
- (void)moveToPoint:(CGPoint)point atOffset:(double)offset;
- (void)liftUpAtOffset:(double)offset;
- (void)typeText:(NSString *)text atOffset:(double)offset typingSpeed:(NSUInteger)speed shouldRedact:(BOOL)redact;
- (void)typeKey:(NSString *)key modifiers:(NSUInteger)modifiers atOffset:(double)offset;
@end

@interface XCSynthesizedEventRecord : NSObject
- (instancetype)initWithName:(NSString *)name displayID:(long long)display interfaceOrientation:(long long)orientation;
- (void)addPointerEventPath:(XCPointerEventPath *)path;
@end

@protocol HandsSynthesizer
- (void)synthesizeEvent:(XCSynthesizedEventRecord *)record completion:(void (^)(BOOL, NSError *_Nullable))completion;
@end

@protocol HandsAccessibility
- (NSArray *)activeApplications;
@end

@protocol HandsElement
@property (readonly) int processIdentifier;
@end

@protocol HandsMonitor
- (nullable id)monitoredApplicationWithProcessIdentifier:(int)pid;
@end

@protocol HandsSession
+ (id)sharedSession;
- (void)requestElementAtPoint:(CGPoint)point reply:(void (^)(id _Nullable, NSError *_Nullable))reply;
@end

@protocol HandsShot
- (UIImage *)platformImage;
@end

@protocol HandsScreenData
- (void)requestScreenshotWithRequest:(id)request withReply:(void (^)(id<HandsShot> _Nullable, NSError *_Nullable))reply;
@end

@protocol HandsEncoding
- (instancetype)initWithUniformTypeIdentifier:(NSString *)type compressionQuality:(CGFloat)quality;
@end

@protocol HandsShotRequest
- (instancetype)initWithScreenID:(long long)screen rect:(CGRect)rect encoding:(id)encoding;
@end

@protocol HandsDevice
- (id<HandsScreenData>)screenDataSource;
- (id<HandsSynthesizer>)eventSynthesizer;
- (id<HandsAccessibility>)accessibilityInterface;
- (id<HandsMonitor>)applicationMonitor;
- (void)pressLockButton;
@end

@interface XCUIScreen (Hands)
- (long long)displayID;
@end

@interface XCUIApplication (Hands)
- (long long)interfaceOrientation;
- (NSString *)bundleID;
@end

static id<HandsDevice> Device(void) { return (id<HandsDevice>)XCUIDevice.sharedDevice; }

/// Runs the run loop until a private completion handler answers.
static BOOL Spin(BOOL *done, NSTimeInterval seconds) {
    NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
    while (!*done && until.timeIntervalSinceNow > 0) {
        [NSRunLoop.currentRunLoop runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.001]];
    }
    return *done;
}

static NSString *Synthesize(NSArray<XCPointerEventPath *> *paths, long long display, NSInteger orientation, NSTimeInterval budget) {
    XCSynthesizedEventRecord *record = [[NSClassFromString(@"XCSynthesizedEventRecord") alloc]
        initWithName:@"hands" displayID:display interfaceOrientation:orientation];
    for (XCPointerEventPath *path in paths) [record addPointerEventPath:path];
    __block BOOL done = NO;
    __block NSError *failure = nil;
    [[Device() eventSynthesizer] synthesizeEvent:record completion:^(BOOL ok, NSError *error) {
        failure = error;
        done = YES;
    }];
    if (!Spin(&done, budget)) return @"the input event was not delivered in time";
    return failure.localizedDescription;
}

@implementation HandsPrivate

+ (NSString *)catching:(void (NS_NOESCAPE ^)(void))block {
    @try {
        block();
        return nil;
    } @catch (NSException *exception) {
        return [NSString stringWithFormat:@"%@: %@", exception.name, exception.reason];
    }
}

+ (NSArray<NSNumber *> *)activePIDs {
    NSMutableArray<NSNumber *> *pids = [NSMutableArray array];
    for (id element in [[Device() accessibilityInterface] activeApplications]) {
        [pids addObject:@([(id<HandsElement>)element processIdentifier])];
    }
    return pids;
}

+ (NSInteger)pidAtPoint:(CGPoint)point {
    Class<HandsSession> session = (Class<HandsSession>)NSClassFromString(@"XCTRunnerDaemonSession");
    __block BOOL done = NO;
    __block NSInteger pid = 0;
    [(id<HandsSession>)[session sharedSession] requestElementAtPoint:point reply:^(id element, NSError *error) {
        if (element) pid = [(id<HandsElement>)element processIdentifier];
        done = YES;
    }];
    Spin(&done, 1);
    return pid;
}

+ (NSString *)bundleIDForPID:(NSInteger)pid {
    id app = [[Device() applicationMonitor] monitoredApplicationWithProcessIdentifier:(int)pid];
    return [app respondsToSelector:@selector(bundleID)] ? [app bundleID] : nil;
}

+ (NSInteger)orientationOf:(XCUIApplication *)app {
    long long value = [app interfaceOrientation];
    return (value >= 1 && value <= 4) ? (NSInteger)value : 1;
}

+ (NSString *)touch:(NSArray<NSArray<NSArray<NSNumber *> *> *> *)strokes display:(long long)display orientation:(NSInteger)orientation {
    NSMutableArray *paths = [NSMutableArray array];
    double end = 0;
    for (NSArray<NSArray<NSNumber *> *> *steps in strokes) {
        CGPoint first = CGPointMake(steps[0][0].doubleValue, steps[0][1].doubleValue);
        XCPointerEventPath *path = [[NSClassFromString(@"XCPointerEventPath") alloc]
            initForTouchAtPoint:first offset:steps[0][2].doubleValue];
        // Lifting takes no point, so every step, the last too, moves the finger first.
        for (NSUInteger i = 1; i < steps.count; i++) {
            [path moveToPoint:CGPointMake(steps[i][0].doubleValue, steps[i][1].doubleValue) atOffset:steps[i][2].doubleValue];
        }
        [path liftUpAtOffset:steps.lastObject[2].doubleValue];
        end = MAX(end, steps.lastObject[2].doubleValue);
        [paths addObject:path];
    }
    return Synthesize(paths, display, orientation, end + 10);
}

+ (NSString *)type:(NSString *)text speed:(NSUInteger)speed display:(long long)display orientation:(NSInteger)orientation {
    XCPointerEventPath *path = [[NSClassFromString(@"XCPointerEventPath") alloc] initForTextInput];
    [path typeText:text atOffset:0 typingSpeed:speed shouldRedact:NO];
    return Synthesize(@[ path ], display, orientation, (double)text.length / speed + 15);
}

+ (NSString *)key:(NSString *)key modifiers:(NSUInteger)modifiers display:(long long)display orientation:(NSInteger)orientation {
    XCPointerEventPath *path = [[NSClassFromString(@"XCPointerEventPath") alloc] initForTextInput];
    [path typeKey:key modifiers:modifiers atOffset:0];
    return Synthesize(@[ path ], display, orientation, 10);
}

+ (UIImage *)frameOfDisplay:(long long)display rect:(CGRect)rect uti:(NSString *)uti quality:(CGFloat)quality {
    id<HandsEncoding> encoding = [(id<HandsEncoding>)[NSClassFromString(@"XCTImageEncoding") alloc]
        initWithUniformTypeIdentifier:uti compressionQuality:quality];
    id<HandsShotRequest> request = [(id<HandsShotRequest>)[NSClassFromString(@"XCTScreenshotRequest") alloc]
        initWithScreenID:display rect:rect encoding:encoding];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block UIImage *picture = nil;
    [[Device() screenDataSource] requestScreenshotWithRequest:request withReply:^(id<HandsShot> shot, NSError *error) {
        picture = [shot platformImage];
        dispatch_semaphore_signal(done);
    }];
    return dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC)) == 0 ? picture : nil;
}

+ (UIImage *)frameOfDisplay:(long long)display {
    return [self frameOfDisplay:display rect:CGRectNull uti:@"public.jpeg" quality:0.5];
}

+ (long long)displayOf:(XCUIScreen *)screen {
    return [screen displayID];
}

+ (NSString *)lock {
    [Device() pressLockButton];
    return nil;
}

+ (BOOL)skipIdleWaits {
    Method wait = class_getInstanceMethod(objc_getClass("XCUIApplicationProcess"),
                                          NSSelectorFromString(@"waitForQuiescenceIncludingAnimationsIdle:isPreEvent:"));
    if (!wait) return NO;
    method_setImplementation(wait, imp_implementationWithBlock(^(id process, BOOL animations, BOOL preEvent) {}));
    return YES;
}

+ (BOOL)scrollToVisible:(XCUIElement *)element {
    SEL scroll = NSSelectorFromString(@"scrollToVisible");
    if (![element respondsToSelector:scroll]) return NO;
    return [self catching:^{ ((void (*)(id, SEL))objc_msgSend)(element, scroll); }] == nil;
}

@end
