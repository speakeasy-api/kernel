#import "Bridge.h"
#import <AVFoundation/AVFoundation.h>
#import <ImageIO/ImageIO.h>
#import <PhotosUI/PhotosUI.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <objc/runtime.h>

static const NSUInteger FileLimit = 10 * 1024 * 1024;
static const NSUInteger TotalLimit = 20 * 1024 * 1024;
static NSString *const CountError = @"At most 8 attachments can be pending.";
static NSString *const SizeError = @"Files larger than 10 MiB cannot be attached.";
static NSString *const ReadError = @"Could not read the attachment.";

// Decode only the primary image, applying its orientation and bounding the raster.
static NSData *ConvertHEIC(NSData *data) {
    CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)data, NULL);
    if (!source) return nil;
    NSDictionary *options = @{
        (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
        (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
        (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @4096,
    };
    CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, CGImageSourceGetPrimaryImageIndex(source),
                                                           (__bridge CFDictionaryRef)options);
    CFRelease(source);
    if (!image) return nil;
    NSData *jpeg = UIImageJPEGRepresentation([UIImage imageWithCGImage:image], 0.9);
    CGImageRelease(image);
    return jpeg;
}

@interface KernelMedia : NSObject <PHPickerViewControllerDelegate, UIDocumentPickerDelegate,
                                   UIImagePickerControllerDelegate, UINavigationControllerDelegate>
@property(nonatomic, weak) UIViewController *presenter;
@property(nonatomic, copy) KernelFinish finish;
@property(nonatomic) NSUInteger limit;
@property(nonatomic, copy) NSArray<UTType *> *types;
@property(nonatomic, strong) NSMutableArray<NSDictionary *> *files;
@property(nonatomic) NSUInteger total;
@end

@implementation KernelMedia

- (void)complete:(NSString *)error {
    dispatch_async(dispatch_get_main_queue(), ^{
        KernelFinish finish = self.finish;
        self.finish = nil;
        if (finish) finish(error, nil, !error && self.files.count ? self.files : nil);
    });
}

- (NSString *)append:(NSData *)data name:(NSString *)name type:(UTType *)type {
    if (!data.length) return ReadError;
    if (data.length > FileLimit) return SizeError;
    if ([type isEqual:UTTypeHEIC] || [type isEqual:UTTypeHEIF]) {
        data = ConvertHEIC(data);
        if (!data.length) return @"Could not convert the image to JPEG.";
        if (data.length > FileLimit) return SizeError;
        type = UTTypeJPEG;
    }
    if (self.total + data.length > TotalLimit) return @"Attachments can total at most 20 MiB.";
    self.total += data.length;
    if ([type isEqual:UTTypeData]) {
        [self.files addObject:@{ @"name": name, @"mime": @"application/octet-stream", @"bytes": data }];
        return nil;
    }
    NSString *mime = type.preferredMIMEType;
    if ([type isEqual:UTTypeWAV]) mime = @"audio/wav";
    if ([type isEqual:UTTypeMP3]) mime = @"audio/mpeg";
    NSString *base = name.lastPathComponent.stringByDeletingPathExtension;
    if (!base.length) base = @"image";
    NSString *filename = [base stringByAppendingPathExtension:type.preferredFilenameExtension];
    [self.files addObject:@{ @"name": filename, @"mime": mime, @"bytes": data }];
    return nil;
}

- (NSString *)read:(NSURL *)url name:(NSString *)name type:(UTType *)type {
    if (!url) return ReadError;
    if (!type) {
        NSNumber *regular;
        if (![url getResourceValue:&regular forKey:NSURLIsRegularFileKey error:nil] || !regular.boolValue) return ReadError;
        UTType *inferred = [UTType typeWithFilenameExtension:url.pathExtension];
        type = inferred && [self.types containsObject:inferred] ? inferred : UTTypeData;
    }
    NSNumber *size;
    if (![url getResourceValue:&size forKey:NSURLFileSizeKey error:nil]) return ReadError;
    if (size.unsignedLongLongValue > FileLimit) return SizeError;
    NSFileHandle *file = [NSFileHandle fileHandleForReadingFromURL:url error:nil];
    NSData *data = [file readDataUpToLength:FileLimit + 1 error:nil];
    [file closeAndReturnError:nil];
    if (data.length != size.unsignedIntegerValue) return ReadError;
    return [self append:data name:name type:type];
}

// A provider's temporary URL expires when its completion handler returns. Read
// one representation at a time, in selection order, inside that handler.
- (void)loadImages:(NSArray<NSItemProvider *> *)providers index:(NSUInteger)index {
    if (providers.count > self.limit) return [self complete:CountError];
    if (index == providers.count) return [self complete:nil];
    NSItemProvider *provider = providers[index];
    for (NSString *identifier in provider.registeredTypeIdentifiers) {
        UTType *type = [UTType typeWithIdentifier:identifier];
        if (![type conformsToType:UTTypeImage] || ![self.types containsObject:type]) continue;
        [provider loadFileRepresentationForTypeIdentifier:identifier completionHandler:^(NSURL *url, NSError *error) {
            @autoreleasepool {
                NSString *failure = [self read:url name:provider.suggestedName type:type];
                if (failure) [self complete:error.localizedDescription ?: failure];
                else [self loadImages:providers index:index + 1];
            }
        }];
        return;
    }
    [self complete:@"Choose a PNG, JPEG, WebP, GIF or HEIC image."];
}

- (void)picker:(PHPickerViewController *)picker didFinishPicking:(NSArray<PHPickerResult *> *)results {
    [picker dismissViewControllerAnimated:YES completion:^{
        NSMutableArray *providers = [NSMutableArray array];
        for (PHPickerResult *result in results) [providers addObject:result.itemProvider];
        [self loadImages:providers index:0];
    }];
}

- (void)documentPicker:(UIDocumentPickerViewController *)picker didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    [picker dismissViewControllerAnimated:YES completion:^{
        if (urls.count > self.limit) return [self complete:CountError];
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            for (NSURL *url in urls) {
                @autoreleasepool {
                    NSString *failure = [self read:url name:url.lastPathComponent type:nil];
                    if (failure) return [self complete:failure];
                }
            }
            [self complete:nil];
        });
    }];
}

- (void)imagePickerController:(UIImagePickerController *)picker
 didFinishPickingMediaWithInfo:(NSDictionary<UIImagePickerControllerInfoKey, id> *)info {
    UIImage *image = info[UIImagePickerControllerOriginalImage];
    [picker dismissViewControllerAnimated:YES completion:^{
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            NSData *data = image ? UIImageJPEGRepresentation(image, 0.9) : nil;
            [self complete:[self append:data name:@"photo.jpg" type:UTTypeJPEG]];
        });
    }];
}

- (void)imagePickerControllerDidCancel:(UIImagePickerController *)picker {
    [picker dismissViewControllerAnimated:YES completion:^{ [self complete:nil]; }];
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)picker {
    [picker dismissViewControllerAnimated:YES completion:^{ [self complete:nil]; }];
}

- (void)present:(UIViewController *)picker {
    // UIKit picker delegates are weak. Keep this request alive until dismissal.
    objc_setAssociatedObject(picker, @selector(present:), self, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    picker.modalPresentationStyle = UIModalPresentationFullScreen;
    UIViewController *presenter = self.presenter;
    void (^show)(void) = ^{
        if (!presenter.view.window || presenter.presentedViewController) {
            [self complete:nil];
            return;
        }
        [presenter presentViewController:picker animated:YES completion:nil];
    };
    // On iPad the action sheet popover may still be dismissing.
    id<UIViewControllerTransitionCoordinator> transition = presenter.presentedViewController.transitionCoordinator;
    if (![transition animateAlongsideTransition:nil completion:^(__unused id context) { show(); }]) {
        dispatch_async(dispatch_get_main_queue(), show);
    }
}

- (void)show:(BOOL)images audio:(BOOL)audio {
    NSMutableArray *types = [NSMutableArray array];
    if (images) [types addObjectsFromArray:@[UTTypePNG, UTTypeJPEG, UTTypeWebP, UTTypeGIF, UTTypeHEIC, UTTypeHEIF]];
    if (audio) [types addObjectsFromArray:@[UTTypeWAV, UTTypeMP3]];
    self.types = types;
    UIAlertController *sheet = [UIAlertController alertControllerWithTitle:@"Attach" message:nil
                                                           preferredStyle:UIAlertControllerStyleActionSheet];
    if (images) {
        [sheet addAction:[UIAlertAction actionWithTitle:@"Photos" style:UIAlertActionStyleDefault handler:^(__unused UIAlertAction *action) {
            PHPickerConfiguration *config = [PHPickerConfiguration new];
            config.filter = PHPickerFilter.imagesFilter;
            config.selectionLimit = self.limit;
            config.selection = PHPickerConfigurationSelectionOrdered;
            config.preferredAssetRepresentationMode = PHPickerConfigurationAssetRepresentationModeCurrent;
            PHPickerViewController *picker = [[PHPickerViewController alloc] initWithConfiguration:config];
            picker.delegate = self;
            [self present:picker];
        }]];
        if ([AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo] &&
            [UIImagePickerController isSourceTypeAvailable:UIImagePickerControllerSourceTypeCamera]) {
            [sheet addAction:[UIAlertAction actionWithTitle:@"Take Photo" style:UIAlertActionStyleDefault handler:^(__unused UIAlertAction *action) {
                [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {
                    dispatch_async(dispatch_get_main_queue(), ^{
                        if (!granted) {
                            [self complete:@"Allow camera access in Settings, or choose an existing photo."];
                            return;
                        }
                        UIImagePickerController *picker = [UIImagePickerController new];
                        picker.sourceType = UIImagePickerControllerSourceTypeCamera;
                        picker.delegate = self;
                        [self present:picker];
                    });
                }];
            }]];
        }
    }
    [sheet addAction:[UIAlertAction actionWithTitle:@"Files" style:UIAlertActionStyleDefault handler:^(__unused UIAlertAction *action) {
        UIDocumentPickerViewController *picker = [[UIDocumentPickerViewController alloc]
            initForOpeningContentTypes:@[UTTypeData] asCopy:YES];
        picker.allowsMultipleSelection = self.limit > 1;
        picker.delegate = self;
        [self present:picker];
    }]];
    if (images && UIPasteboard.generalPasteboard.hasImages) {
        [sheet addAction:[UIAlertAction actionWithTitle:@"Paste Image" style:UIAlertActionStyleDefault handler:^(__unused UIAlertAction *action) {
            [self loadImages:UIPasteboard.generalPasteboard.itemProviders index:0];
        }]];
    }
    [sheet addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:^(__unused UIAlertAction *action) {
        [self complete:nil];
    }]];
    UIView *view = self.presenter.view;
    sheet.popoverPresentationController.sourceView = view;
    sheet.popoverPresentationController.sourceRect = CGRectMake(CGRectGetMidX(view.bounds), CGRectGetMidY(view.bounds), 1, 1);
    sheet.popoverPresentationController.permittedArrowDirections = 0;
    [self.presenter presentViewController:sheet animated:YES completion:nil];
}
@end

void KernelAttach(UIViewController *presenter, BOOL images, BOOL audio, NSInteger limit, KernelFinish finish) {
    if (limit <= 0) return finish(CountError, nil, nil);
    KernelMedia *media = [KernelMedia new];
    media.presenter = presenter;
    media.limit = MIN(8, limit);
    media.finish = finish;
    media.files = [NSMutableArray array];
    [media show:images audio:audio];
}
