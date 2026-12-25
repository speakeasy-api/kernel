#import "Bridge.h"

// Borrowed by Rust only for the duration of the callback.
typedef struct {
    const char *name;
    const char *mime;
    const void *bytes;
    size_t length;
} KernelFile;

typedef void (*Completion)(void *, const char *, const char *, const KernelFile *, size_t);

static UIViewController *presenter(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (scene.activationState != UISceneActivationStateForegroundActive ||
            ![scene isKindOfClass:UIWindowScene.class]) continue;
        UIWindow *window = ((UIWindowScene *)scene).keyWindow;
        if (window.rootViewController) return window.rootViewController;
    }
    return nil;
}

void kernel_present(bool scan, bool fromPhoto, bool images, bool audio, size_t limit,
                    void *context, Completion callback) {
    // Leave the GPUI event handler before presenting UIKit or changing focus.
    dispatch_async(dispatch_get_main_queue(), ^{
        UIViewController *root = presenter();
        if (!root || root.presentedViewController) {
            callback(context, "Close the current sheet and try again.", NULL, NULL, 0);
            return;
        }
        __block BOOL completed = NO;
        KernelFinish finish = ^(NSString *error, NSString *code, NSArray<NSDictionary *> *files) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (completed) return;
                completed = YES;
                if (files.count > MIN(limit, 8)) {
                    callback(context, "Too many attachments selected.", NULL, NULL, 0);
                    return;
                }
                dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                    KernelFile media[8];
                    for (NSUInteger i = 0; i < files.count; ++i) {
                        NSDictionary *item = files[i];
                        NSData *bytes = item[@"bytes"];
                        media[i] = (KernelFile){[item[@"name"] UTF8String], [item[@"mime"] UTF8String],
                                                bytes.bytes, bytes.length};
                    }
                    callback(context, error.UTF8String, code.UTF8String, media, files.count);
                });
            });
        };
        if (scan) KernelScan(root, fromPhoto, finish);
        else KernelAttach(root, images, audio, MIN(limit, 8), finish);
    });
}
