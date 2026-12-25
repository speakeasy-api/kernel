#import "Bridge.h"
#import <AVFoundation/AVFoundation.h>
#import <PhotosUI/PhotosUI.h>
#import <CoreImage/CoreImage.h>
#import <objc/runtime.h>

static NSString *const NoCamera = @"No camera available. Choose a QR image instead.";

@interface KernelQRPhoto : NSObject <PHPickerViewControllerDelegate>
@property(nonatomic, copy) KernelFinish finish;
@end

@implementation KernelQRPhoto
- (void)picker:(PHPickerViewController *)picker didFinishPicking:(NSArray<PHPickerResult *> *)results {
    KernelFinish finish = self.finish;
    if (!finish) return;
    self.finish = nil;
    NSItemProvider *provider = results.firstObject.itemProvider;
    [picker dismissViewControllerAnimated:YES completion:^{
        if (!provider) {
            finish(nil, nil, nil);
            return;
        }
        // The temporary file is valid only during the provider's background callback.
        [provider loadFileRepresentationForTypeIdentifier:@"public.image" completionHandler:^(NSURL *url, NSError *error) {
            NSString *message = error.localizedDescription ?: @"Could not load the QR image.";
            NSString *code = nil;
            if (url) {
                // QR-only Core Image detection avoids requiring a Vision inference
                // context (unavailable on some iOS simulators).
                CIImage *image = [CIImage imageWithContentsOfURL:url
                    options:@{kCIImageApplyOrientationProperty: @YES}];
                CIContext *context = [CIContext contextWithOptions:@{kCIContextUseSoftwareRenderer: @YES}];
                CIDetector *detector = [CIDetector detectorOfType:CIDetectorTypeQRCode context:context
                    options:@{CIDetectorAccuracy: CIDetectorAccuracyHigh}];
                if (image && detector) {
                    message = @"No QR code found. Choose a clear image of the whole code.";
                    for (CIQRCodeFeature *result in [detector featuresInImage:image]) {
                        if (result.messageString.length) {
                            code = result.messageString;
                            break;
                        }
                    }
                }
            }
            dispatch_async(dispatch_get_main_queue(), ^{ finish(code ? nil : message, code, nil); });
        }];
    }];
}
@end

@interface KernelQRCamera : UIViewController <AVCaptureMetadataOutputObjectsDelegate>
@property(nonatomic, copy) KernelFinish finish;
@property(nonatomic, strong) AVCaptureVideoPreviewLayer *preview;
@property(nonatomic, strong) dispatch_queue_t captureQueue;
@end

@implementation KernelQRCamera
- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.blackColor;
    self.captureQueue = dispatch_queue_create("kernel.qr.capture", DISPATCH_QUEUE_SERIAL);
    self.preview = [AVCaptureVideoPreviewLayer layer];
    self.preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    [self.view.layer addSublayer:self.preview];

    UILabel *title = [UILabel new];
    title.text = @"Scan the code in Kernel";
    title.font = [UIFont preferredFontForTextStyle:UIFontTextStyleHeadline];
    title.textColor = UIColor.whiteColor;
    title.backgroundColor = [UIColor.blackColor colorWithAlphaComponent:0.6];
    UIButton *cancel = [UIButton buttonWithType:UIButtonTypeSystem];
    cancel.configuration = [UIButtonConfiguration filledButtonConfiguration];
    [cancel setTitle:@"Cancel scan" forState:UIControlStateNormal];
    [cancel addTarget:self action:@selector(cancelScan) forControlEvents:UIControlEventTouchUpInside];
    UIView *guide = [UIView new];
    guide.layer.borderColor = UIColor.whiteColor.CGColor;
    guide.layer.borderWidth = 2;
    guide.layer.cornerRadius = 16;
    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    for (UIView *item in @[title, guide, cancel]) {
        item.translatesAutoresizingMaskIntoConstraints = NO;
        [self.view addSubview:item];
        [item.centerXAnchor constraintEqualToAnchor:safe.centerXAnchor].active = YES;
    }
    NSLayoutConstraint *size = [guide.widthAnchor constraintEqualToAnchor:safe.widthAnchor multiplier:0.7];
    size.priority = UILayoutPriorityDefaultHigh;
    [NSLayoutConstraint activateConstraints:@[
        [title.topAnchor constraintEqualToAnchor:safe.topAnchor constant:16],
        [cancel.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-16],
        [guide.centerYAnchor constraintEqualToAnchor:safe.centerYAnchor],
        [guide.heightAnchor constraintEqualToAnchor:guide.widthAnchor],
        [guide.heightAnchor constraintLessThanOrEqualToAnchor:safe.heightAnchor multiplier:0.55], size
    ]];
}

- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    self.preview.frame = self.view.bounds;
    UIInterfaceOrientation orientation = self.view.window.windowScene.interfaceOrientation;
    if (orientation != UIInterfaceOrientationUnknown && self.preview.connection.isVideoOrientationSupported) {
        self.preview.connection.videoOrientation = (AVCaptureVideoOrientation)orientation;
    }
}

- (void)viewDidAppear:(BOOL)animated {
    [super viewDidAppear:animated];
    if (self.preview.session || !self.finish) return;
    dispatch_async(self.captureQueue, ^{
        AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
        NSError *error = nil;
        AVCaptureDeviceInput *input = device ? [AVCaptureDeviceInput deviceInputWithDevice:device error:&error] : nil;
        AVCaptureSession *session = [AVCaptureSession new];
        AVCaptureMetadataOutput *output = [AVCaptureMetadataOutput new];
        if (input && [session canAddInput:input]) [session addInput:input];
        if (session.inputs.count && [session canAddOutput:output]) [session addOutput:output];
        if (![output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
            dispatch_async(dispatch_get_main_queue(), ^{ [self complete:error.localizedDescription ?: NoCamera code:nil]; });
            return;
        }
        output.metadataObjectTypes = @[AVMetadataObjectTypeQRCode];
        [output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!self.finish) return;
            self.preview.session = session;
            [self.view setNeedsLayout];
            [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(captureFailed:)
                name:AVCaptureSessionRuntimeErrorNotification object:session];
            dispatch_async(self.captureQueue, ^{ [session startRunning]; });
        });
    });
}

- (void)captureFailed:(NSNotification *)notification {
    NSError *error = notification.userInfo[AVCaptureSessionErrorKey];
    dispatch_async(dispatch_get_main_queue(), ^{ [self complete:error.localizedDescription ?: NoCamera code:nil]; });
}

- (void)captureOutput:(AVCaptureOutput *)output didOutputMetadataObjects:(NSArray<AVMetadataObject *> *)objects
       fromConnection:(AVCaptureConnection *)connection {
    for (AVMetadataMachineReadableCodeObject *qr in objects) {
        if (qr.stringValue.length) {
            [self complete:nil code:qr.stringValue];
            return;
        }
    }
}

- (void)cancelScan {
    [self complete:nil code:nil];
}

- (void)complete:(NSString *)error code:(NSString *)code {
    KernelFinish finish = self.finish;
    if (!finish) return;
    self.finish = nil;
    AVCaptureSession *session = self.preview.session;
    [NSNotificationCenter.defaultCenter removeObserver:self name:AVCaptureSessionRuntimeErrorNotification object:session];
    dispatch_async(self.captureQueue, ^{ [session stopRunning]; });
    [self dismissViewControllerAnimated:YES completion:^{ finish(error, code, nil); }];
}
@end

void KernelScan(UIViewController *presenter, BOOL fromPhoto, KernelFinish finish) {
    if (fromPhoto) {
        PHPickerConfiguration *config = [PHPickerConfiguration new];
        config.filter = PHPickerFilter.imagesFilter;
        config.selectionLimit = 1;
        PHPickerViewController *picker = [[PHPickerViewController alloc] initWithConfiguration:config];
        KernelQRPhoto *delegate = [KernelQRPhoto new];
        delegate.finish = finish;
        // PHPicker's delegate is weak; retain it for the lifetime of this picker.
        static char delegateKey;
        objc_setAssociatedObject(picker, &delegateKey, delegate, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        picker.delegate = delegate;
        picker.modalPresentationStyle = UIModalPresentationFullScreen;
        [presenter presentViewController:picker animated:YES completion:nil];
        return;
    }
    if (![AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo]) {
        finish(NoCamera, nil, nil);
        return;
    }
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
    if (status == AVAuthorizationStatusNotDetermined) {
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(__unused BOOL granted) {
            dispatch_async(dispatch_get_main_queue(), ^{ KernelScan(presenter, NO, finish); });
        }];
    } else if (status != AVAuthorizationStatusAuthorized) {
        NSString *message = @"Allow camera access in Settings, or choose a QR image.";
        UIAlertController *alert = [UIAlertController alertControllerWithTitle:@"Camera access required"
            message:message preferredStyle:UIAlertControllerStyleAlert];
        [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:^(__unused UIAlertAction *action) {
            finish(nil, nil, nil);
        }]];
        [alert addAction:[UIAlertAction actionWithTitle:@"Open Settings" style:UIAlertActionStyleDefault handler:^(__unused UIAlertAction *action) {
            NSURL *url = [NSURL URLWithString:UIApplicationOpenSettingsURLString];
            [UIApplication.sharedApplication openURL:url options:@{} completionHandler:^(BOOL opened) {
                finish(opened ? nil : message, nil, nil);
            }];
        }]];
        [presenter presentViewController:alert animated:YES completion:nil];
    } else {
        KernelQRCamera *camera = [KernelQRCamera new];
        camera.finish = finish;
        camera.modalPresentationStyle = UIModalPresentationFullScreen;
        [presenter presentViewController:camera animated:YES completion:nil];
    }
}
