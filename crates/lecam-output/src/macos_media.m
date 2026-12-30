// Native macOS CoreAudio microphone capture & AVAssetWriter (VideoToolbox H.264/HEVC + AAC)
// recording bridge for LeCam (zero GStreamer / FFmpeg dependencies, compiled with `-fobjc-arc`).

#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreFoundation/CoreFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*LeCamMicInfoCb)(void *ctx, const char *uid, const char *name, int32_t is_default);
typedef void (*LeCamAudioF32Cb)(void *ctx, const float *samples, size_t sample_count);

static uint32_t lecam_device_input_channel_count(AudioObjectID dev_id) {
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyStreamConfiguration,
        kAudioDevicePropertyScopeInput,
        kAudioObjectPropertyElementMain
    };
    UInt32 data_size = 0;
    if (AudioObjectGetPropertyDataSize(dev_id, &addr, 0, NULL, &data_size) != noErr || data_size == 0) {
        return 0;
    }
    AudioBufferList *list = (AudioBufferList *)malloc(data_size);
    if (!list) return 0;
    uint32_t channels = 0;
    if (AudioObjectGetPropertyData(dev_id, &addr, 0, NULL, &data_size, list) == noErr) {
        for (UInt32 i = 0; i < list->mNumberBuffers; ++i) {
            channels += list->mBuffers[i].mNumberChannels;
        }
    }
    free(list);
    return channels;
}

static NSString *lecam_audio_device_string(AudioObjectID dev_id, AudioObjectPropertySelector sel) {
    AudioObjectPropertyAddress addr = {
        sel,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain
    };
    CFStringRef cf = NULL;
    UInt32 size = sizeof(cf);
    if (AudioObjectGetPropertyData(dev_id, &addr, 0, NULL, &size, &cf) != noErr || !cf) {
        return nil;
    }
    return (__bridge_transfer NSString *)cf;
}

void lecam_macos_enumerate_mics(LeCamMicInfoCb cb, void *ctx) {
    if (!cb) return;
    @autoreleasepool {
        AudioObjectID default_dev = kAudioObjectUnknown;
        AudioObjectPropertyAddress def_addr = {
            kAudioHardwarePropertyDefaultInputDevice,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain
        };
        UInt32 def_size = sizeof(default_dev);
        AudioObjectGetPropertyData(kAudioObjectSystemObject, &def_addr, 0, NULL, &def_size, &default_dev);

        AudioObjectPropertyAddress list_addr = {
            kAudioHardwarePropertyDevices,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain
        };
        UInt32 data_size = 0;
        if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &list_addr, 0, NULL, &data_size) != noErr ||
            data_size == 0) {
            return;
        }
        UInt32 count = data_size / sizeof(AudioObjectID);
        AudioObjectID *ids = (AudioObjectID *)malloc(data_size);
        if (!ids) return;
        if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &list_addr, 0, NULL, &data_size, ids) == noErr) {
            for (UInt32 i = 0; i < count; ++i) {
                if (lecam_device_input_channel_count(ids[i]) == 0) continue;
                NSString *uid = lecam_audio_device_string(ids[i], kAudioDevicePropertyDeviceUID);
                NSString *name = lecam_audio_device_string(ids[i], kAudioObjectPropertyName);
                if (!uid || uid.length == 0) continue;
                const char *uid_s = uid.UTF8String;
                const char *name_s = (name && name.length > 0) ? name.UTF8String : "macOS Microphone";
                cb(ctx, uid_s, name_s, ids[i] == default_dev ? 1 : 0);
            }
        }
        free(ids);
    }
}

// ---------- CoreAudio AudioQueue 48 kHz Stereo Float32 Microphone Capture ----------

typedef struct {
    AudioQueueRef queue;
    AudioQueueBufferRef buffers[3];
    LeCamAudioF32Cb cb;
    void *user_ctx;
    int stopped;
} LeCamMicQueue;

static void lecam_aq_input_callback(void *inUserData,
                                    AudioQueueRef inAQ,
                                    AudioQueueBufferRef inBuffer,
                                    const AudioTimeStamp *inStartTime,
                                    UInt32 inNumberPacketDescriptions,
                                    const AudioStreamPacketDescription *inPacketDescs) {
    (void)inStartTime;
    (void)inNumberPacketDescriptions;
    (void)inPacketDescs;
    LeCamMicQueue *mq = (LeCamMicQueue *)inUserData;
    if (!mq || mq->stopped) return;
    if (inBuffer && inBuffer->mAudioData && inBuffer->mAudioDataByteSize >= sizeof(float) * 2 && mq->cb) {
        size_t sample_count = inBuffer->mAudioDataByteSize / sizeof(float);
        mq->cb(mq->user_ctx, (const float *)inBuffer->mAudioData, sample_count);
    }
    if (!mq->stopped) {
        AudioQueueEnqueueBuffer(inAQ, inBuffer, 0, NULL);
    }
}

void *lecam_macos_mic_start(const char *uid_cstr, LeCamAudioF32Cb cb, void *ctx) {
    if (!cb) return NULL;
    @autoreleasepool {
        AVAuthorizationStatus auth = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
        if (auth == AVAuthorizationStatusNotDetermined) {
            __block BOOL granted = NO;
            dispatch_semaphore_t auth_sem = dispatch_semaphore_create(0);
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio
                                     completionHandler:^(BOOL ok) {
                                         granted = ok;
                                         dispatch_semaphore_signal(auth_sem);
                                     }];
            dispatch_semaphore_wait(auth_sem, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC));
            if (!granted) return NULL;
        } else if (auth != AVAuthorizationStatusAuthorized) {
            return NULL;
        }

        AudioStreamBasicDescription fmt;
        memset(&fmt, 0, sizeof(fmt));
        fmt.mSampleRate = 48000.0;
        fmt.mFormatID = kAudioFormatLinearPCM;
        fmt.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
        fmt.mBitsPerChannel = 32;
        fmt.mChannelsPerFrame = 2;
        fmt.mFramesPerPacket = 1;
        fmt.mBytesPerFrame = 8;
        fmt.mBytesPerPacket = 8;

        LeCamMicQueue *mq = (LeCamMicQueue *)calloc(1, sizeof(LeCamMicQueue));
        if (!mq) return NULL;
        mq->cb = cb;
        mq->user_ctx = ctx;

        OSStatus st = AudioQueueNewInput(&fmt, lecam_aq_input_callback, mq, NULL, NULL, 0, &mq->queue);
        if (st != noErr || !mq->queue) {
            free(mq);
            return NULL;
        }

        if (uid_cstr && uid_cstr[0] != '\0') {
            CFStringRef dev_uid = CFStringCreateWithCString(NULL, uid_cstr, kCFStringEncodingUTF8);
            if (dev_uid) {
                AudioQueueSetProperty(mq->queue, kAudioQueueProperty_CurrentDevice, &dev_uid, sizeof(dev_uid));
                CFRelease(dev_uid);
            }
        }

        // 20 ms buffers at 48 kHz stereo Float32 = 960 frames * 8 bytes = 7680 bytes
        UInt32 buf_bytes = 960 * 8;
        for (int i = 0; i < 3; ++i) {
            if (AudioQueueAllocateBuffer(mq->queue, buf_bytes, &mq->buffers[i]) != noErr) {
                AudioQueueDispose(mq->queue, true);
                free(mq);
                return NULL;
            }
            AudioQueueEnqueueBuffer(mq->queue, mq->buffers[i], 0, NULL);
        }

        if (AudioQueueStart(mq->queue, NULL) != noErr) {
            AudioQueueDispose(mq->queue, true);
            free(mq);
            return NULL;
        }
        return mq;
    }
}

void lecam_macos_mic_stop(void *handle) {
    if (!handle) return;
    LeCamMicQueue *mq = (LeCamMicQueue *)handle;
    mq->stopped = 1;
    if (mq->queue) {
        AudioQueueStop(mq->queue, true);
        AudioQueueDispose(mq->queue, true);
        mq->queue = NULL;
    }
    free(mq);
}

// ---------- AVAssetWriter (VideoToolbox H.264/HEVC + CoreAudio AAC) ----------

@interface LeCamMacRecorder : NSObject
@property (nonatomic, strong) AVAssetWriter *writer;
@property (nonatomic, strong) AVAssetWriterInput *videoInput;
@property (nonatomic, strong) AVAssetWriterInputPixelBufferAdaptor *pixelAdaptor;
@property (nonatomic, strong) AVAssetWriterInput *audioInput;
@property (nonatomic, assign) CMAudioFormatDescriptionRef pcmFormatDesc;
@property (nonatomic, assign) uint32_t width;
@property (nonatomic, assign) uint32_t height;
@property (nonatomic, assign) uint32_t fps;
@property (nonatomic, assign) BOOL sessionStarted;
@property (nonatomic, assign) uint64_t videoFrames;
@end

@implementation LeCamMacRecorder
- (void)dealloc {
    if (self.pcmFormatDesc) {
        CFRelease(self.pcmFormatDesc);
        self.pcmFormatDesc = NULL;
    }
}
@end

void *lecam_macos_rec_start(const char *path_cstr,
                            uint32_t width,
                            uint32_t height,
                            uint32_t fps,
                            uint32_t bitrate_kbps,
                            int32_t use_hevc,
                            int32_t include_audio,
                            char *err_buf,
                            size_t err_buf_len) {
    if (!path_cstr) return NULL;
    @autoreleasepool {
        NSString *path = [NSString stringWithUTF8String:path_cstr];
        NSURL *url = [NSURL fileURLWithPath:path];
        [[NSFileManager defaultManager] removeItemAtURL:url error:nil];

        NSError *err = nil;
        AVAssetWriter *writer = [AVAssetWriter assetWriterWithURL:url fileType:AVFileTypeMPEG4 error:&err];
        if (!writer || err) {
            if (err_buf && err_buf_len > 0) {
                const char *m = err ? err.localizedDescription.UTF8String : "AVAssetWriter init failed";
                snprintf(err_buf, err_buf_len, "%s", m);
            }
            return NULL;
        }

        NSString *codec = use_hevc ? AVVideoCodecTypeHEVC : AVVideoCodecTypeH264;
        NSDictionary *videoSettings = @{
            AVVideoCodecKey: codec,
            AVVideoWidthKey: @(width),
            AVVideoHeightKey: @(height),
            AVVideoCompressionPropertiesKey: @{
                AVVideoAverageBitRateKey: @((uint64_t)bitrate_kbps * 1000ULL),
                AVVideoExpectedSourceFrameRateKey: @(fps),
                AVVideoAllowFrameReorderingKey: @NO,
            },
        };
        if (![writer canApplyOutputSettings:videoSettings forMediaType:AVMediaTypeVideo]) {
            if (err_buf && err_buf_len > 0) {
                snprintf(err_buf, err_buf_len, "AVAssetWriter rejected video codec settings");
            }
            return NULL;
        }

        AVAssetWriterInput *vInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo
                                                                        outputSettings:videoSettings];
        vInput.expectsMediaDataInRealTime = YES;

        NSDictionary *pbAttrs = @{
            (NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (NSString *)kCVPixelBufferWidthKey: @(width),
            (NSString *)kCVPixelBufferHeightKey: @(height),
        };
        AVAssetWriterInputPixelBufferAdaptor *adaptor =
            [AVAssetWriterInputPixelBufferAdaptor assetWriterInputPixelBufferAdaptorWithAssetWriterInput:vInput
                                                                             sourcePixelBufferAttributes:pbAttrs];
        if (![writer canAddInput:vInput]) {
            if (err_buf && err_buf_len > 0) {
                snprintf(err_buf, err_buf_len, "AVAssetWriter could not add video input");
            }
            return NULL;
        }
        [writer addInput:vInput];

        AVAssetWriterInput *aInput = nil;
        CMAudioFormatDescriptionRef pcmDesc = NULL;
        if (include_audio) {
            NSDictionary *audioSettings = @{
                AVFormatIDKey: @(kAudioFormatMPEG4AAC),
                AVSampleRateKey: @(48000.0),
                AVNumberOfChannelsKey: @(2),
                AVEncoderBitRateKey: @(160000),
            };
            if ([writer canApplyOutputSettings:audioSettings forMediaType:AVMediaTypeAudio]) {
                aInput = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio
                                                            outputSettings:audioSettings];
                aInput.expectsMediaDataInRealTime = YES;
                if ([writer canAddInput:aInput]) {
                    [writer addInput:aInput];
                    AudioStreamBasicDescription asbd;
                    memset(&asbd, 0, sizeof(asbd));
                    asbd.mSampleRate = 48000.0;
                    asbd.mFormatID = kAudioFormatLinearPCM;
                    asbd.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked;
                    asbd.mBitsPerChannel = 16;
                    asbd.mChannelsPerFrame = 2;
                    asbd.mFramesPerPacket = 1;
                    asbd.mBytesPerFrame = 4;
                    asbd.mBytesPerPacket = 4;
                    CMAudioFormatDescriptionCreate(kCFAllocatorDefault, &asbd, 0, NULL, 0, NULL, NULL, &pcmDesc);
                } else {
                    aInput = nil;
                }
            }
        }

        if (![writer startWriting]) {
            if (pcmDesc) CFRelease(pcmDesc);
            if (err_buf && err_buf_len > 0) {
                const char *m = writer.error ? writer.error.localizedDescription.UTF8String : "startWriting failed";
                snprintf(err_buf, err_buf_len, "%s", m);
            }
            return NULL;
        }

        LeCamMacRecorder *rec = [[LeCamMacRecorder alloc] init];
        rec.writer = writer;
        rec.videoInput = vInput;
        rec.pixelAdaptor = adaptor;
        rec.audioInput = aInput;
        rec.pcmFormatDesc = pcmDesc;
        rec.width = width;
        rec.height = height;
        rec.fps = fps > 0 ? fps : 30;
        rec.sessionStarted = NO;
        rec.videoFrames = 0;

        return (__bridge_retained void *)rec;
    }
}

int32_t lecam_macos_rec_write_nv12(void *handle, const uint8_t *nv12, size_t len, uint64_t frame_idx) {
    if (!handle || !nv12) return -1;
    @autoreleasepool {
        LeCamMacRecorder *rec = (__bridge LeCamMacRecorder *)handle;
        size_t y_size = (size_t)rec.width * rec.height;
        size_t uv_size = (size_t)rec.width * (rec.height / 2);
        if (len < y_size + uv_size) return -2;

        CMTime pts = CMTimeMake((int64_t)frame_idx, (int32_t)rec.fps);
        if (!rec.sessionStarted) {
            [rec.writer startSessionAtSourceTime:kCMTimeZero];
            rec.sessionStarted = YES;
        }
        if (!rec.videoInput.readyForMoreMediaData) {
            return 1; // backpressure drop
        }

        CVPixelBufferPoolRef pool = rec.pixelAdaptor.pixelBufferPool;
        if (!pool) return -3;
        CVPixelBufferRef pb = NULL;
        if (CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, pool, &pb) != kCVReturnSuccess || !pb) {
            return -4;
        }

        CVPixelBufferLockBaseAddress(pb, 0);
        uint8_t *y_dst = (uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
        size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
        uint8_t *uv_dst = (uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
        size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);

        if (y_dst && uv_dst) {
            for (uint32_t row = 0; row < rec.height; ++row) {
                memcpy(y_dst + (size_t)row * y_stride, nv12 + (size_t)row * rec.width, rec.width);
            }
            const uint8_t *uv_src = nv12 + y_size;
            for (uint32_t row = 0; row < rec.height / 2; ++row) {
                memcpy(uv_dst + (size_t)row * uv_stride, uv_src + (size_t)row * rec.width, rec.width);
            }
        }
        CVPixelBufferUnlockBaseAddress(pb, 0);

        BOOL ok = [rec.pixelAdaptor appendPixelBuffer:pb withPresentationTime:pts];
        CVPixelBufferRelease(pb);
        if (ok) {
            rec.videoFrames += 1;
            return 0;
        }
        return -5;
    }
}

int32_t lecam_macos_rec_write_pcm16(void *handle, const uint8_t *pcm, size_t len, uint64_t sample_offset) {
    if (!handle || !pcm || len < 4) return -1;
    @autoreleasepool {
        LeCamMacRecorder *rec = (__bridge LeCamMacRecorder *)handle;
        if (!rec.audioInput || !rec.pcmFormatDesc || !rec.sessionStarted) return 0;
        if (!rec.audioInput.readyForMoreMediaData) return 1;

        CMBlockBufferRef block = NULL;
        if (CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault,
                                               NULL,
                                               len,
                                               kCFAllocatorDefault,
                                               NULL,
                                               0,
                                               len,
                                               0,
                                               &block) != kCMBlockBufferNoErr || !block) {
            return -2;
        }
        if (CMBlockBufferReplaceDataBytes(pcm, block, 0, len) != kCMBlockBufferNoErr) {
            CFRelease(block);
            return -3;
        }

        CMItemCount num_samples = (CMItemCount)(len / 4); // 2 ch * 2 bytes
        CMTime pts = CMTimeMake((int64_t)sample_offset, 48000);
        CMSampleBufferRef sbuf = NULL;
        OSStatus st = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            kCFAllocatorDefault,
            block,
            rec.pcmFormatDesc,
            num_samples,
            pts,
            NULL,
            &sbuf);
        CFRelease(block);
        if (st != noErr || !sbuf) {
            return -4;
        }
        BOOL ok = [rec.audioInput appendSampleBuffer:sbuf];
        CFRelease(sbuf);
        return ok ? 0 : -5;
    }
}

void lecam_macos_rec_finish(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        LeCamMacRecorder *rec = (__bridge_transfer LeCamMacRecorder *)handle;
        if (rec.videoFrames > 0) {
            [rec.videoInput markAsFinished];
            if (rec.audioInput) {
                [rec.audioInput markAsFinished];
            }
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [rec.writer finishWritingWithCompletionHandler:^{
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
        } else {
            [rec.writer cancelWriting];
        }
    }
}
