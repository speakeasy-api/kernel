#import <UIKit/UIKit.h>

typedef void (^KernelFinish)(NSString *error, NSString *code, NSArray<NSDictionary *> *files);
void KernelScan(UIViewController *presenter, BOOL fromPhoto, KernelFinish finish);
void KernelAttach(UIViewController *presenter, BOOL images, BOOL audio, NSInteger limit, KernelFinish finish);
