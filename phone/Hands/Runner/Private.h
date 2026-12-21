// The few private XCTest calls Hands needs. Everything else is public XCUITest.
#import <UIKit/UIKit.h>
#import <Foundation/Foundation.h>
#import <XCTest/XCTest.h>

NS_ASSUME_NONNULL_BEGIN

@interface HandsPrivate : NSObject
/// XCTest raises Objective-C exceptions, which would end the server.
+ (nullable NSString *)catching:(void (NS_NOESCAPE ^)(void))block;
/// Processes that accessibility reports as on screen.
+ (NSArray<NSNumber *> *)activePIDs;
/// The process that owns whatever is drawn at this point, or 0.
+ (NSInteger)pidAtPoint:(CGPoint)point;
+ (nullable NSString *)bundleIDForPID:(NSInteger)pid;
+ (NSInteger)orientationOf:(XCUIApplication *)app;
/// One finger. Each step is @[x, y, seconds]; the first touches down, the last lifts.
/// Strokes that overlap in time are separate fingers. Returns an error message.
+ (nullable NSString *)touch:(NSArray<NSArray<NSArray<NSNumber *> *> *> *)strokes display:(long long)display orientation:(NSInteger)orientation;
/// All the key taps travel in one event, so none can be dropped between events.
+ (nullable NSString *)type:(NSString *)text speed:(NSUInteger)charactersPerSecond display:(long long)display orientation:(NSInteger)orientation;
+ (nullable NSString *)key:(NSString *)key modifiers:(NSUInteger)modifiers display:(long long)display orientation:(NSInteger)orientation;
/// The display a screen object stands for. A folding phone has two.
+ (long long)displayOf:(XCUIScreen *)screen;
/// The display as it is now. Safe to call off the main thread.
+ (nullable UIImage *)frameOfDisplay:(long long)display;
/// Parameterized frame capture (rect = CGRectNull for full display). Safe to call off the main thread.
+ (nullable UIImage *)frameOfDisplay:(long long)display rect:(CGRect)rect uti:(NSString *)uti quality:(CGFloat)quality;
+ (nullable NSString *)lock;
/// XCTest holds an app being opened until it reports itself idle. Hands watches the picture
/// instead, so that wait is turned off. False when this Xcode no longer has it.
+ (BOOL)skipIdleWaits;
/// Has the app scroll until this is on screen, in one step. False when it would not.
+ (BOOL)scrollToVisible:(XCUIElement *)element;
@end

NS_ASSUME_NONNULL_END
