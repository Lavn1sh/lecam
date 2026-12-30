// Native macOS VideoToolbox Annex-B H.264 hardware decoder for LeCam RTMP push ingest.
// Zero external dependencies — links only Apple VideoToolbox, CoreMedia, CoreVideo, Foundation.

#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*LeCamVtNv12Cb)(
    void *ctx,
    uint32_t width,
    uint32_t height,
    const uint8_t *nv12,
    size_t nv12_len
);

typedef struct LeCamVtH264 {
    LeCamVtNv12Cb cb;
    void *ctx;
    uint8_t *sps;
    size_t sps_len;
    uint8_t *pps;
    size_t pps_len;
    CMVideoFormatDescriptionRef fmt_desc;
    VTDecompressionSessionRef session;
    uint8_t *nv12_scratch;
    size_t nv12_cap;
} LeCamVtH264;

static void lecam_vt_output_cb(
    void *decompressionOutputRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTDecodeInfoFlags infoFlags,
    CVImageBufferRef imageBuffer,
    CMTime presentationTimeStamp,
    CMTime presentationDuration
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    (void)presentationTimeStamp;
    (void)presentationDuration;

    if (status != noErr || !imageBuffer || !decompressionOutputRefCon) {
        return;
    }

    LeCamVtH264 *dec = (LeCamVtH264 *)decompressionOutputRefCon;
    CVPixelBufferRef pb = (CVPixelBufferRef)imageBuffer;
    size_t w = CVPixelBufferGetWidth(pb);
    size_t h = CVPixelBufferGetHeight(pb);
    if (w < 16 || h < 16 || (w & 1) != 0 || (h & 1) != 0) {
        return;
    }
    if (CVPixelBufferGetPlaneCount(pb) < 2) {
        return;
    }

    size_t y_size = w * h;
    size_t uv_size = w * (h / 2);
    size_t total = y_size + uv_size;
    if (dec->nv12_cap < total) {
        uint8_t *grown = (uint8_t *)realloc(dec->nv12_scratch, total);
        if (!grown) {
            return;
        }
        dec->nv12_scratch = grown;
        dec->nv12_cap = total;
    }

    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return;
    }

    const uint8_t *y_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    const uint8_t *uv_src = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
    size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);

    if (y_src && uv_src && y_stride >= w && uv_stride >= w) {
        for (size_t row = 0; row < h; ++row) {
            memcpy(dec->nv12_scratch + row * w, y_src + row * y_stride, w);
        }
        uint8_t *uv_dst = dec->nv12_scratch + y_size;
        for (size_t row = 0; row < h / 2; ++row) {
            memcpy(uv_dst + row * w, uv_src + row * uv_stride, w);
        }
        dec->cb(dec->ctx, (uint32_t)w, (uint32_t)h, dec->nv12_scratch, total);
    }

    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
}

static void lecam_vt_teardown_session(LeCamVtH264 *dec) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt_desc) {
        CFRelease(dec->fmt_desc);
        dec->fmt_desc = NULL;
    }
}

static void lecam_vt_rebuild_session(LeCamVtH264 *dec) {
    if (!dec->sps || dec->sps_len == 0 || !dec->pps || dec->pps_len == 0) {
        return;
    }
    lecam_vt_teardown_session(dec);

    const uint8_t *param_ptrs[2] = { dec->sps, dec->pps };
    const size_t param_sizes[2] = { dec->sps_len, dec->pps_len };
    OSStatus st = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault,
        2,
        param_ptrs,
        param_sizes,
        4,
        &dec->fmt_desc
    );
    if (st != noErr || !dec->fmt_desc) {
        dec->fmt_desc = NULL;
        return;
    }

    @autoreleasepool {
        NSDictionary *dst_attrs = @{
            (NSString *)kCVPixelBufferPixelFormatTypeKey:
                @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
        };
        VTDecompressionOutputCallbackRecord cb_rec;
        cb_rec.decompressionOutputCallback = lecam_vt_output_cb;
        cb_rec.decompressionOutputRefCon = dec;

        st = VTDecompressionSessionCreate(
            kCFAllocatorDefault,
            dec->fmt_desc,
            NULL,
            (__bridge CFDictionaryRef)dst_attrs,
            &cb_rec,
            &dec->session
        );
        if (st != noErr) {
            dec->session = NULL;
        }
    }
}

static size_t find_start_code(const uint8_t *buf, size_t len, size_t from, size_t *sc_len_out) {
    for (size_t i = from; i + 2 < len; ++i) {
        if (buf[i] == 0x00 && buf[i + 1] == 0x00) {
            if (buf[i + 2] == 0x01) {
                *sc_len_out = 3;
                return i;
            }
            if (i + 3 < len && buf[i + 2] == 0x00 && buf[i + 3] == 0x01) {
                *sc_len_out = 4;
                return i;
            }
        }
    }
    *sc_len_out = 0;
    return len;
}

void *lecam_vt_h264_create(LeCamVtNv12Cb cb, void *ctx) {
    if (!cb) {
        return NULL;
    }
    LeCamVtH264 *dec = (LeCamVtH264 *)calloc(1, sizeof(LeCamVtH264));
    if (!dec) {
        return NULL;
    }
    dec->cb = cb;
    dec->ctx = ctx;
    return dec;
}

void lecam_vt_h264_push_annex_b(void *handle, const uint8_t *data, size_t len) {
    if (!handle || !data || len < 4) {
        return;
    }
    LeCamVtH264 *dec = (LeCamVtH264 *)handle;

    uint8_t *avcc = NULL;
    size_t avcc_len = 0;
    size_t avcc_cap = 0;
    BOOL params_changed = NO;

    size_t sc_len = 0;
    size_t pos = find_start_code(data, len, 0, &sc_len);
    while (pos < len) {
        size_t nalu_start = pos + sc_len;
        size_t next_sc_len = 0;
        size_t next_pos = find_start_code(data, len, nalu_start, &next_sc_len);
        if (next_pos > nalu_start) {
            const uint8_t *nalu = data + nalu_start;
            size_t nalu_len = next_pos - nalu_start;
            uint8_t nal_type = nalu[0] & 0x1F;

            if (nal_type == 7) {
                if (!dec->sps || dec->sps_len != nalu_len || memcmp(dec->sps, nalu, nalu_len) != 0) {
                    uint8_t *copy = (uint8_t *)malloc(nalu_len);
                    if (copy) {
                        memcpy(copy, nalu, nalu_len);
                        free(dec->sps);
                        dec->sps = copy;
                        dec->sps_len = nalu_len;
                        params_changed = YES;
                    }
                }
            } else if (nal_type == 8) {
                if (!dec->pps || dec->pps_len != nalu_len || memcmp(dec->pps, nalu, nalu_len) != 0) {
                    uint8_t *copy = (uint8_t *)malloc(nalu_len);
                    if (copy) {
                        memcpy(copy, nalu, nalu_len);
                        free(dec->pps);
                        dec->pps = copy;
                        dec->pps_len = nalu_len;
                        params_changed = YES;
                    }
                }
            } else if (nal_type == 1 || nal_type == 5) {
                size_t needed = avcc_len + 4 + nalu_len;
                if (needed > avcc_cap) {
                    size_t new_cap = needed + 4096;
                    uint8_t *grown = (uint8_t *)realloc(avcc, new_cap);
                    if (!grown) {
                        free(avcc);
                        return;
                    }
                    avcc = grown;
                    avcc_cap = new_cap;
                }
                uint32_t nl = (uint32_t)nalu_len;
                avcc[avcc_len] = (uint8_t)((nl >> 24) & 0xFF);
                avcc[avcc_len + 1] = (uint8_t)((nl >> 16) & 0xFF);
                avcc[avcc_len + 2] = (uint8_t)((nl >> 8) & 0xFF);
                avcc[avcc_len + 3] = (uint8_t)(nl & 0xFF);
                memcpy(avcc + avcc_len + 4, nalu, nalu_len);
                avcc_len += 4 + nalu_len;
            }
        }
        pos = next_pos;
        sc_len = next_sc_len;
    }

    if ((params_changed || !dec->session) && dec->sps && dec->pps) {
        lecam_vt_rebuild_session(dec);
    }

    if (dec->session && dec->fmt_desc && avcc && avcc_len > 4) {
        CMBlockBufferRef block = NULL;
        OSStatus st = CMBlockBufferCreateWithMemoryBlock(
            kCFAllocatorDefault,
            NULL,
            avcc_len,
            kCFAllocatorDefault,
            NULL,
            0,
            avcc_len,
            0,
            &block
        );
        if (st == kCMBlockBufferNoErr && block) {
            if (CMBlockBufferReplaceDataBytes(avcc, block, 0, avcc_len) == kCMBlockBufferNoErr) {
                CMSampleBufferRef sbuf = NULL;
                const size_t sample_sizes[1] = { avcc_len };
                st = CMSampleBufferCreateReady(
                    kCFAllocatorDefault,
                    block,
                    dec->fmt_desc,
                    1,
                    0,
                    NULL,
                    1,
                    sample_sizes,
                    &sbuf
                );
                if (st == noErr && sbuf) {
                    VTDecodeInfoFlags flags = 0;
                    VTDecompressionSessionDecodeFrame(dec->session, sbuf, 0, NULL, &flags);
                    CFRelease(sbuf);
                }
            }
            CFRelease(block);
        }
    }

    free(avcc);
}

void lecam_vt_h264_destroy(void *handle) {
    if (!handle) {
        return;
    }
    LeCamVtH264 *dec = (LeCamVtH264 *)handle;
    lecam_vt_teardown_session(dec);
    free(dec->sps);
    free(dec->pps);
    free(dec->nv12_scratch);
    free(dec);
}
