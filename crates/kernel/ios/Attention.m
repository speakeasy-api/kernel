#import <TargetConditionals.h>
#import <UserNotifications/UserNotifications.h>
#if TARGET_OS_OSX
#import <AppKit/AppKit.h>
#else
#import <UIKit/UIKit.h>
#endif

// Keep a tap through cold launch until the GPUI window and catalog are ready.
@interface KernelAttention : NSObject <UNUserNotificationCenterDelegate>
@end

static KernelAttention *listener;
static NSString *pendingTarget;
static NSUInteger badgeCount;

static UNUserNotificationCenter *center(void) {
    // UNUserNotificationCenter raises an exception outside a macOS app bundle.
    if (!NSBundle.mainBundle.bundleIdentifier ||
        ![NSBundle.mainBundle.bundlePath.pathExtension isEqualToString:@"app"]) return nil;
    return UNUserNotificationCenter.currentNotificationCenter;
}

@implementation KernelAttention
+ (void)load {
#if TARGET_OS_OSX
    // Match WebKit's grayscale antialiasing. GPUI reads this once on first paint.
    // Registration is process-local and respects explicit user preferences.
    [NSUserDefaults.standardUserDefaults registerDefaults:@{ @"AppleFontSmoothing": @0 }];
    NSString *launch = NSApplicationWillFinishLaunchingNotification;
#else
    NSString *launch = UIApplicationDidFinishLaunchingNotification;
#endif
    [NSNotificationCenter.defaultCenter addObserverForName:launch object:nil queue:nil
        usingBlock:^(__unused NSNotification *note) {
            listener = [KernelAttention new];
            center().delegate = listener;
        }];
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
    didReceiveNotificationResponse:(UNNotificationResponse *)response
             withCompletionHandler:(void (^)(void))completion {
    NSString *target = response.notification.request.content.userInfo[@"thread"];
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier] &&
        [target isKindOfClass:NSString.class]) {
        dispatch_async(dispatch_get_main_queue(), ^{
            pendingTarget = [target copy];
#if TARGET_OS_OSX
            [NSApp unhide:nil];
            for (NSWindow *window in NSApp.windows) {
                if (window.miniaturized) [window deminiaturize:nil];
            }
#endif
            completion();
        });
    } else {
        completion();
    }
}
@end

// All four entry points run on GPUI's main thread.
char *kernel_notification_take(void) {
    if (!pendingTarget) return NULL;
    char *result = strdup(pendingTarget.UTF8String);
    pendingTarget = nil;
    return result;
}

void kernel_notification_badge(size_t count) {
    badgeCount = count;
#if TARGET_OS_OSX
    NSApp.dockTile.badgeLabel = count ? @(count).stringValue : nil;
#else
    if (@available(iOS 16.0, *)) {
        [center() setBadgeCount:count withCompletionHandler:nil];
    } else {
        UIApplication.sharedApplication.applicationIconBadgeNumber = count;
    }
#endif
}

void kernel_notification_request(void) {
    [center() requestAuthorizationWithOptions:UNAuthorizationOptionAlert | UNAuthorizationOptionBadge
                          completionHandler:^(BOOL granted, __unused NSError *error) {
        if (granted) dispatch_async(dispatch_get_main_queue(), ^{
            kernel_notification_badge(badgeCount);
        });
    }];
}

void kernel_notification_send(const char *title, const char *body, const char *target) {
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = @(title);
    content.body = @(body);
    content.userInfo = @{@"thread": @(target)};
    UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:NSUUID.UUID.UUIDString
                                                                        content:content trigger:nil];
    [center() addNotificationRequest:request withCompletionHandler:nil];
}

#if TARGET_OS_OSX
bool kernel_app_running(const char *bundle) {
    NSString *path = @(bundle).stringByResolvingSymlinksInPath;
    for (NSRunningApplication *app in NSWorkspace.sharedWorkspace.runningApplications) {
        if ([app.bundleURL.path.stringByResolvingSymlinksInPath isEqualToString:path]) return true;
    }
    return false;
}
#endif

#if !TARGET_OS_OSX
bool kernel_reduce_motion(void) {
    return UIAccessibilityIsReduceMotionEnabled();
}

// Dynamic Type relative to the default Large category.
float kernel_text_scale(void) {
    return [[UIFontMetrics metricsForTextStyle:UIFontTextStyleBody] scaledValueForValue:100] / 100;
}
#endif
