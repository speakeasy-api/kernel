#import <TargetConditionals.h>
#import <WebKit/WebKit.h>
#if TARGET_OS_OSX
#import <AppKit/AppKit.h>
#else
#import <UIKit/UIKit.h>
#endif

// No file URL, shared cookies, or native script bridge. Both local and remote
// HTML run in an opaque-origin sandbox.
static WKWebView *previewView(const uint8_t *bytes, size_t length) {
    if (![NSThread isMainThread]) return nil;
    NSString *text = [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
    if (!text) return nil;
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
    return web;
}

#if TARGET_OS_OSX
void *kernel_preview_html(const uint8_t *bytes, size_t length) {
    return (__bridge_retained void *)previewView(bytes, length);
}

void kernel_release_preview(void *view) {
    CFRelease(view);
}
#else
bool kernel_preview_html(const uint8_t *bytes, size_t length) {
    WKWebView *web = previewView(bytes, length);
    if (!web) return false;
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
}
#endif
