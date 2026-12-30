// Native macOS AVFoundation camera capture, hardware controls, and ScreenCaptureKit desktop
// capture bridge for LeCam (compiled with `-fobjc-arc` via `cc` in build.rs).

#import <AVFoundation/AVFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*LeCamDeviceCb)(void *ctx,
                              const char *unique_id,
                              const char *name,
                              const char *model_id,
                              const char *manufacturer);

typedef void (*LeCamFormatCb)(void *ctx,
                              uint32_t width,
                              uint32_t height,
                              uint32_t fps_num,
                              uint32_t fps_den,
                              uint32_t fourcc);

typedef void (*LeCamCtrlCb)(void *ctx,
                            uint32_t id,
                            const char *name,
                            int32_t is_bool,
                            int64_t min_val,
                            int64_t max_val,
                            int64_t step_val,
                            int64_t cur_val,
                            int64_t def_val,
                            int32_t inactive);

// fmt_code: 1 = NV12, 2 = BGRA
typedef void (*LeCamFrameCb)(void *ctx,
                             const uint8_t *data,
                             size_t len,
                             uint32_t width,
                             uint32_t height,
                             uint32_t fmt_code);

typedef void (*LeCamErrCb)(void *ctx, const char *msg);

static NSArray<AVCaptureDevice *> *lecam_discover_video_devices(void) {
    NSMutableArray<AVCaptureDeviceType> *types = [NSMutableArray array];
    [types addObject:AVCaptureDeviceTypeBuiltInWideAngleCamera];
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 140000
    if (@available(macOS 14.0, *)) {
        [types addObject:AVCaptureDeviceTypeExternal];
        [types addObject:AVCaptureDeviceTypeContinuityCamera];
    } else {
        [types addObject:AVCaptureDeviceTypeExternalUnknown];
    }
#else
    [types addObject:AVCaptureDeviceTypeExternalUnknown];
#endif
    AVCaptureDeviceDiscoverySession *session =
        [AVCaptureDeviceDiscoverySession discoverySessionWithDeviceTypes:types
                                                               mediaType:AVMediaTypeVideo
                                                                position:AVCaptureDevicePositionUnspecified];
    return session.devices ?: @[];
}

static AVCaptureDevice *lecam_find_device_by_uid(const char *uid_cstr) {
    if (!uid_cstr) return nil;
    NSString *uid = [NSString stringWithUTF8String:uid_cstr];
    if (!uid) return nil;
    AVCaptureDevice *dev = [AVCaptureDevice deviceWithUniqueID:uid];
    if (dev) return dev;
    for (AVCaptureDevice *d in lecam_discover_video_devices()) {
        if ([d.uniqueID isEqualToString:uid]) return d;
    }
    return nil;
}

void lecam_avf_enumerate_devices(LeCamDeviceCb cb, void *ctx) {
    if (!cb) return;
    @autoreleasepool {
        for (AVCaptureDevice *dev in lecam_discover_video_devices()) {
            const char *uid = dev.uniqueID ? dev.uniqueID.UTF8String : "";
            const char *name = dev.localizedName ? dev.localizedName.UTF8String : "macOS Camera";
            const char *model = dev.modelID ? dev.modelID.UTF8String : "";
            const char *mfg = dev.manufacturer ? dev.manufacturer.UTF8String : "Apple";
            cb(ctx, uid, name, model, mfg);
        }
    }
}

void lecam_avf_enumerate_formats(const char *uid_cstr, LeCamFormatCb cb, void *ctx) {
    if (!cb || !uid_cstr) return;
    @autoreleasepool {
        AVCaptureDevice *dev = lecam_find_device_by_uid(uid_cstr);
        if (!dev) return;
        for (AVCaptureDeviceFormat *fmt in dev.formats) {
            CMFormatDescriptionRef desc = fmt.formatDescription;
            if (!desc) continue;
            CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(desc);
            if (dims.width < 16 || dims.height < 16) continue;
            FourCharCode sub = CMFormatDescriptionGetMediaSubType(desc);
            for (AVFrameRateRange *r in fmt.videoSupportedFrameRateRanges) {
                uint32_t fps = (uint32_t)(r.maxFrameRate + 0.5);
                if (fps < 1) fps = 30;
                if (fps > 120) fps = 120;
                cb(ctx, (uint32_t)dims.width, (uint32_t)dims.height, fps, 1, (uint32_t)sub);
            }
        }
    }
}

// Hardware control IDs for macOS AVFoundation:
// 1001 = Auto Exposure (bool)
// 1002 = Auto Focus (bool)
// 1003 = Auto White Balance (bool)
// 1004 = Torch (bool, if supported)
void lecam_avf_enumerate_controls(const char *uid_cstr, LeCamCtrlCb cb, void *ctx) {
    if (!cb || !uid_cstr) return;
    @autoreleasepool {
        AVCaptureDevice *dev = lecam_find_device_by_uid(uid_cstr);
        if (!dev) return;

        if ([dev isExposureModeSupported:AVCaptureExposureModeContinuousAutoExposure] &&
            [dev isExposureModeSupported:AVCaptureExposureModeLocked]) {
            int64_t is_auto = (dev.exposureMode == AVCaptureExposureModeContinuousAutoExposure) ? 1 : 0;
            cb(ctx, 1001, "Auto Exposure", 1, 0, 1, 1, is_auto, 1, 0);
        }
        if ([dev isFocusModeSupported:AVCaptureFocusModeContinuousAutoFocus] &&
            [dev isFocusModeSupported:AVCaptureFocusModeLocked]) {
            int64_t is_auto = (dev.focusMode == AVCaptureFocusModeContinuousAutoFocus) ? 1 : 0;
            cb(ctx, 1002, "Auto Focus", 1, 0, 1, 1, is_auto, 1, 0);
        }
        if ([dev isWhiteBalanceModeSupported:AVCaptureWhiteBalanceModeContinuousAutoWhiteBalance] &&
            [dev isWhiteBalanceModeSupported:AVCaptureWhiteBalanceModeLocked]) {
            int64_t is_auto =
                (dev.whiteBalanceMode == AVCaptureWhiteBalanceModeContinuousAutoWhiteBalance) ? 1 : 0;
            cb(ctx, 1003, "Auto White Balance", 1, 0, 1, 1, is_auto, 1, 0);
        }
        if (dev.hasTorch &&
            [dev isTorchModeSupported:AVCaptureTorchModeOn] &&
            [dev isTorchModeSupported:AVCaptureTorchModeOff]) {
            int64_t on = (dev.torchMode == AVCaptureTorchModeOn) ? 1 : 0;
            cb(ctx, 1004, "Torch Light", 1, 0, 1, 1, on, 0, 0);
        }
    }
}

int32_t lecam_avf_set_control(const char *uid_cstr, uint32_t ctrl_id, int64_t value, int64_t *out_value) {
    if (!uid_cstr) return -1;
    @autoreleasepool {
        AVCaptureDevice *dev = lecam_find_device_by_uid(uid_cstr);
        if (!dev) return -1;
        NSError *err = nil;
        if (![dev lockForConfiguration:&err]) {
            return -2;
        }
        int32_t rc = 0;
        switch (ctrl_id) {
            case 1001: {
                AVCaptureExposureMode mode =
                    (value != 0) ? AVCaptureExposureModeContinuousAutoExposure : AVCaptureExposureModeLocked;
                if ([dev isExposureModeSupported:mode]) {
                    dev.exposureMode = mode;
                    if (out_value) *out_value = (value != 0) ? 1 : 0;
                } else {
                    rc = -3;
                }
                break;
            }
            case 1002: {
                AVCaptureFocusMode mode =
                    (value != 0) ? AVCaptureFocusModeContinuousAutoFocus : AVCaptureFocusModeLocked;
                if ([dev isFocusModeSupported:mode]) {
                    dev.focusMode = mode;
                    if (out_value) *out_value = (value != 0) ? 1 : 0;
                } else {
                    rc = -3;
                }
                break;
            }
            case 1003: {
                AVCaptureWhiteBalanceMode mode =
                    (value != 0) ? AVCaptureWhiteBalanceModeContinuousAutoWhiteBalance
                                 : AVCaptureWhiteBalanceModeLocked;
                if ([dev isWhiteBalanceModeSupported:mode]) {
                    dev.whiteBalanceMode = mode;
                    if (out_value) *out_value = (value != 0) ? 1 : 0;
                } else {
                    rc = -3;
                }
                break;
            }
            case 1004: {
                AVCaptureTorchMode mode = (value != 0) ? AVCaptureTorchModeOn : AVCaptureTorchModeOff;
                if (dev.hasTorch && [dev isTorchModeSupported:mode]) {
                    dev.torchMode = mode;
                    if (out_value) *out_value = (value != 0) ? 1 : 0;
                } else {
                    rc = -3;
                }
                break;
            }
            default:
                rc = -4;
                break;
        }
        [dev unlockForConfiguration];
        return rc;
    }
}

static void lecam_emit_cv_pixel_buffer(CVPixelBufferRef pb,
                                       uint8_t **scratch_ptr,
                                       size_t *scratch_cap,
                                       LeCamFrameCb frame_cb,
                                       void *ctx) {
    if (!pb || !frame_cb) return;
    CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);

    OSType pf = CVPixelBufferGetPixelFormatType(pb);
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(pb);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(pb);

    if (w >= 16 && h >= 16) {
        if (pf == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ||
            pf == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) {
            uint32_t ew = w & ~1u;
            uint32_t eh = h & ~1u;
            size_t y_size = (size_t)ew * eh;
            size_t uv_size = (size_t)ew * (eh / 2);
            size_t total = y_size + uv_size;
            if (*scratch_cap < total) {
                uint8_t *nb = (uint8_t *)realloc(*scratch_ptr, total);
                if (nb) {
                    *scratch_ptr = nb;
                    *scratch_cap = total;
                }
            }
            if (*scratch_ptr && *scratch_cap >= total) {
                const uint8_t *y_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
                size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
                const uint8_t *uv_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
                size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
                if (y_src && uv_src) {
                    uint8_t *dst = *scratch_ptr;
                    for (uint32_t row = 0; row < eh; ++row) {
                        memcpy(dst + (size_t)row * ew, y_src + (size_t)row * y_stride, ew);
                    }
                    uint8_t *uv_dst = dst + y_size;
                    for (uint32_t row = 0; row < eh / 2; ++row) {
                        memcpy(uv_dst + (size_t)row * ew, uv_src + (size_t)row * uv_stride, ew);
                    }
                    frame_cb(ctx, dst, total, ew, eh, 1 /* NV12 */);
                }
            }
        } else if (pf == kCVPixelFormatType_32BGRA) {
            const uint8_t *src = (const uint8_t *)CVPixelBufferGetBaseAddress(pb);
            size_t stride = CVPixelBufferGetBytesPerRow(pb);
            size_t row_bytes = (size_t)w * 4;
            size_t total = row_bytes * h;
            if (src) {
                if (stride == row_bytes) {
                    frame_cb(ctx, src, total, w, h, 2 /* BGRA */);
                } else {
                    if (*scratch_cap < total) {
                        uint8_t *nb = (uint8_t *)realloc(*scratch_ptr, total);
                        if (nb) {
                            *scratch_ptr = nb;
                            *scratch_cap = total;
                        }
                    }
                    if (*scratch_ptr && *scratch_cap >= total) {
                        for (uint32_t row = 0; row < h; ++row) {
                            memcpy(*scratch_ptr + (size_t)row * row_bytes,
                                   src + (size_t)row * stride,
                                   row_bytes);
                        }
                        frame_cb(ctx, *scratch_ptr, total, w, h, 2 /* BGRA */);
                    }
                }
            }
        }
    }

    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
}

@interface LeCamAvfDelegate : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate>
@property (nonatomic, strong) AVCaptureSession *session;
@property (nonatomic, assign) LeCamFrameCb frameCb;
@property (nonatomic, assign) void *userCtx;
@property (nonatomic, assign) uint8_t *scratch;
@property (nonatomic, assign) size_t scratchCap;
@property (nonatomic, assign) BOOL stopped;
@end

@implementation LeCamAvfDelegate
- (void)dealloc {
    free(self.scratch);
    self.scratch = NULL;
    self.scratchCap = 0;
}

- (void)captureOutput:(AVCaptureOutput *)output
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
       fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    if (self.stopped || !sampleBuffer) return;
    CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) return;
    uint8_t *sc = self.scratch;
    size_t cap = self.scratchCap;
    lecam_emit_cv_pixel_buffer(pb, &sc, &cap, self.frameCb, self.userCtx);
    self.scratch = sc;
    self.scratchCap = cap;
}
@end

void *lecam_avf_start_stream(const char *uid_cstr,
                             uint32_t req_w,
                             uint32_t req_h,
                             uint32_t req_fps,
                             uint32_t *out_w,
                             uint32_t *out_h,
                             uint32_t *out_fps,
                             LeCamFrameCb frame_cb,
                             LeCamErrCb err_cb,
                             void *ctx) {
    if (!uid_cstr || !frame_cb) return NULL;
    @autoreleasepool {
        // Ensure macOS Camera TCC permission is requested cleanly before opening AVCaptureDevice.
        AVAuthorizationStatus auth = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        if (auth == AVAuthorizationStatusNotDetermined) {
            __block BOOL granted = NO;
            dispatch_semaphore_t auth_sem = dispatch_semaphore_create(0);
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo
                                     completionHandler:^(BOOL ok) {
                                         granted = ok;
                                         dispatch_semaphore_signal(auth_sem);
                                     }];
            dispatch_semaphore_wait(auth_sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC));
            if (!granted) {
                if (err_cb) {
                    err_cb(ctx, "Camera permission denied — allow LeCam in System Settings -> Privacy & Security -> Camera");
                }
                return NULL;
            }
        } else if (auth != AVAuthorizationStatusAuthorized) {
            if (err_cb) {
                err_cb(ctx, "Camera permission denied — allow LeCam in System Settings -> Privacy & Security -> Camera");
            }
            return NULL;
        }

        AVCaptureDevice *dev = lecam_find_device_by_uid(uid_cstr);
        if (!dev) {
            if (err_cb) err_cb(ctx, "macOS camera device not found");
            return NULL;
        }

        // Choose closest hardware format matching requested resolution & FPS
        AVCaptureDeviceFormat *best_fmt = nil;
        int64_t best_score = INT64_MAX;
        uint32_t best_w = req_w > 0 ? req_w : 1280;
        uint32_t best_h = req_h > 0 ? req_h : 720;
        uint32_t best_fps = req_fps > 0 ? req_fps : 30;

        for (AVCaptureDeviceFormat *fmt in dev.formats) {
            CMFormatDescriptionRef desc = fmt.formatDescription;
            if (!desc) continue;
            CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(desc);
            if (dims.width < 16 || dims.height < 16) continue;
            int64_t sz_pen = llabs((int64_t)dims.width - (int64_t)req_w) +
                             llabs((int64_t)dims.height - (int64_t)req_h);
            for (AVFrameRateRange *r in fmt.videoSupportedFrameRateRanges) {
                uint32_t f = (uint32_t)(r.maxFrameRate + 0.5);
                if (f < 1) f = 30;
                int64_t fps_pen = llabs((int64_t)f - (int64_t)req_fps);
                int64_t score = sz_pen * 4 + fps_pen;
                if (score < best_score) {
                    best_score = score;
                    best_fmt = fmt;
                    best_w = (uint32_t)dims.width;
                    best_h = (uint32_t)dims.height;
                    best_fps = f;
                }
            }
        }

        NSError *err = nil;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:dev error:&err];
        if (!input || err) {
            if (err_cb) {
                const char *msg = err ? err.localizedDescription.UTF8String : "Failed opening macOS camera (check Camera privacy permission)";
                err_cb(ctx, msg);
            }
            return NULL;
        }

        AVCaptureSession *session = [[AVCaptureSession alloc] init];
        [session beginConfiguration];
        if ([session canAddInput:input]) {
            [session addInput:input];
        } else {
            [session commitConfiguration];
            if (err_cb) err_cb(ctx, "AVCaptureSession rejected camera input");
            return NULL;
        }

        LeCamAvfDelegate *delegate = [[LeCamAvfDelegate alloc] init];
        delegate.session = session;
        delegate.frameCb = frame_cb;
        delegate.userCtx = ctx;
        delegate.stopped = NO;

        AVCaptureVideoDataOutput *output = [[AVCaptureVideoDataOutput alloc] init];
        output.alwaysDiscardsLateVideoFrames = YES;
        output.videoSettings = @{
            (NSString *)kCVPixelBufferPixelFormatTypeKey:
                @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
        };
        dispatch_queue_t q = dispatch_queue_create("org.lecam.avf.capture", DISPATCH_QUEUE_SERIAL);
        [output setSampleBufferDelegate:delegate queue:q];

        if ([session canAddOutput:output]) {
            [session addOutput:output];
        } else {
            [session commitConfiguration];
            if (err_cb) err_cb(ctx, "AVCaptureSession rejected video output");
            return NULL;
        }

        [session commitConfiguration];

        // Apply activeFormat AFTER commitConfiguration so AVCaptureSession's default preset
        // never overrides the user's selected resolution or frame rate.
        if (best_fmt && [dev lockForConfiguration:nil]) {
            dev.activeFormat = best_fmt;
            CMTime dur = CMTimeMake(1, (int32_t)(best_fps > 0 ? best_fps : 30));
            @try {
                dev.activeVideoMinFrameDuration = dur;
                dev.activeVideoMaxFrameDuration = dur;
            } @catch (NSException *ex) {
                (void)ex;
            }
            [dev unlockForConfiguration];
        }

        [session startRunning];

        if (out_w) *out_w = best_w & ~1u;
        if (out_h) *out_h = best_h & ~1u;
        if (out_fps) *out_fps = best_fps;

        return (__bridge_retained void *)delegate;
    }
}

void lecam_avf_stop_stream(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        LeCamAvfDelegate *delegate = (__bridge_transfer LeCamAvfDelegate *)handle;
        delegate.stopped = YES;
        [delegate.session stopRunning];
        delegate.session = nil;
    }
}

// ---------- ScreenCaptureKit Desktop Capture (macOS 12.3+) ----------

@interface LeCamSckDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, strong) SCStream *stream;
@property (nonatomic, assign) LeCamFrameCb frameCb;
@property (nonatomic, assign) LeCamErrCb errCb;
@property (nonatomic, assign) void *userCtx;
@property (nonatomic, assign) uint8_t *scratch;
@property (nonatomic, assign) size_t scratchCap;
@property (nonatomic, assign) BOOL stopped;
@end

@implementation LeCamSckDelegate
- (void)dealloc {
    free(self.scratch);
    self.scratch = NULL;
    self.scratchCap = 0;
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (self.stopped || type != SCStreamOutputTypeScreen || !sampleBuffer) return;
    CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) return;
    uint8_t *sc = self.scratch;
    size_t cap = self.scratchCap;
    lecam_emit_cv_pixel_buffer(pb, &sc, &cap, self.frameCb, self.userCtx);
    self.scratch = sc;
    self.scratchCap = cap;
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    if (!self.stopped && self.errCb && error) {
        self.errCb(self.userCtx, error.localizedDescription.UTF8String);
    }
}
@end

void *lecam_sck_start_stream(LeCamFrameCb frame_cb, LeCamErrCb err_cb, void *ctx) {
    if (!frame_cb) return NULL;
    @autoreleasepool {
        __block SCDisplay *primary = nil;
        __block NSString *err_text = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);

        [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *error) {
            if (error) {
                err_text = error.localizedDescription;
            } else if (content.displays.count > 0) {
                primary = content.displays.firstObject;
            } else {
                err_text = @"No shareable macOS display found";
            }
            dispatch_semaphore_signal(sem);
        }];

        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
        if (!primary) {
            if (err_cb) {
                err_cb(ctx, err_text ? err_text.UTF8String
                                     : "Screen Recording permission required in System Settings -> Privacy & Security");
            }
            return NULL;
        }

        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:primary excludingWindows:@[]];
        SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
        cfg.width = (size_t)primary.width & ~1u;
        cfg.height = (size_t)primary.height & ~1u;
        cfg.minimumFrameInterval = CMTimeMake(1, 30);
        cfg.pixelFormat = kCVPixelFormatType_32BGRA;
        cfg.showsCursor = YES;
        cfg.queueDepth = 2;

        LeCamSckDelegate *delegate = [[LeCamSckDelegate alloc] init];
        delegate.frameCb = frame_cb;
        delegate.errCb = err_cb;
        delegate.userCtx = ctx;
        delegate.stopped = NO;

        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
        delegate.stream = stream;

        NSError *add_err = nil;
        dispatch_queue_t q = dispatch_queue_create("org.lecam.sck.capture", DISPATCH_QUEUE_SERIAL);
        if (![stream addStreamOutput:delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:q error:&add_err]) {
            if (err_cb) {
                err_cb(ctx, add_err ? add_err.localizedDescription.UTF8String : "Failed attaching ScreenCaptureKit output");
            }
            return NULL;
        }

        __block NSString *start_err_text = nil;
        dispatch_semaphore_t start_sem = dispatch_semaphore_create(0);
        [stream startCaptureWithCompletionHandler:^(NSError *error) {
            if (error) start_err_text = error.localizedDescription;
            dispatch_semaphore_signal(start_sem);
        }];
        dispatch_semaphore_wait(start_sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));

        if (start_err_text) {
            if (err_cb) err_cb(ctx, start_err_text.UTF8String);
            return NULL;
        }

        return (__bridge_retained void *)delegate;
    }
}

void lecam_sck_stop_stream(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        LeCamSckDelegate *delegate = (__bridge_transfer LeCamSckDelegate *)handle;
        delegate.stopped = YES;
        if (delegate.stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [delegate.stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            delegate.stream = nil;
        }
    }
}
