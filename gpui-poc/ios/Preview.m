#import <TargetConditionals.h>
#import <WebKit/WebKit.h>
#if TARGET_OS_OSX
#import <AppKit/AppKit.h>
#else
#import <UIKit/UIKit.h>
#endif

// No file URL, shared cookies, or native script bridge. Keep the same opaque
// origin and iframe permissions as FileViewer.tsx, including for remote HTML.
bool kernel_preview_html(const uint8_t *bytes, size_t length) {
    if (![NSThread isMainThread]) return false;
    NSString *text = [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
    if (!text) return false;
    text = [text stringByReplacingOccurrencesOfString:@"&" withString:@"&amp;"];
    text = [text stringByReplacingOccurrencesOfString:@"\"" withString:@"&quot;"];
    NSString *page = [NSString stringWithFormat:
        @"<meta name=viewport content='width=device-width,initial-scale=1'>"
         "<style>iframe{border:0;position:fixed;inset:0;width:100%%;height:100%%}</style>"
         "<iframe sandbox='allow-scripts' referrerpolicy='no-referrer' srcdoc=\"%@\"></iframe>", text];
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    config.websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore;
    WKWebView *web = [[WKWebView alloc] initWithFrame:CGRectZero configuration:config];
    [web loadHTMLString:page baseURL:nil];
#if TARGET_OS_OSX
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 960, 700)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskResizable
        backing:NSBackingStoreBuffered defer:NO];
    window.releasedWhenClosed = NO;
    window.title = @"HTML preview";
    window.contentView = web;
    [window center];
    // Retain the standalone preview until its window closes.
    __block NSWindow *owner = window;
    __block id observer;
    observer = [NSNotificationCenter.defaultCenter addObserverForName:NSWindowWillCloseNotification
        object:window queue:nil usingBlock:^(__unused NSNotification *note) {
            [NSNotificationCenter.defaultCenter removeObserver:observer];
            owner.contentView = nil;
            owner = nil;
            observer = nil;
        }];
    [window makeKeyAndOrderFront:nil];
    return true;
#else
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class] || scene.activationState != UISceneActivationStateForegroundActive) continue;
        UIViewController *root = ((UIWindowScene *)scene).keyWindow.rootViewController;
        if (!root || root.presentedViewController) continue;
        UIViewController *preview = [UIViewController new];
        preview.view = web;
        preview.title = @"HTML preview";
        __weak UIViewController *weakPreview = preview;
        preview.navigationItem.rightBarButtonItem = [[UIBarButtonItem alloc]
            initWithBarButtonSystemItem:UIBarButtonSystemItemDone primaryAction:[UIAction actionWithHandler:^(__unused UIAction *action) {
                [weakPreview dismissViewControllerAnimated:YES completion:nil];
            }]];
        [root presentViewController:[[UINavigationController alloc] initWithRootViewController:preview] animated:YES completion:nil];
        return true;
    }
    return false;
#endif
}
