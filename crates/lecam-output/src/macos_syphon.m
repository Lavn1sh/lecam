// Zero-entitlement macOS Syphon v1/v2 server (IOSurface + CFMessagePort + NSDistributedNotificationCenter)
// Shares 60 fps BGRA GPU-ready IOSurface frames directly to OBS Studio's built-in "Syphon Client"
// source with zero paid Apple Developer entitlements and zero third-party .framework dependencies.

#import <CoreFoundation/CoreFoundation.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static NSString *const kSyphonAnnounce = @"info.v002.Syphon.ServerAnnounce";
static NSString *const kSyphonAnnounceReq = @"info.v002.Syphon.ServerAnnounceRequest";
static NSString *const kSyphonUpdate = @"info.v002.Syphon.ServerUpdate";
static NSString *const kSyphonRetire = @"info.v002.Syphon.ServerRetire";

enum {
    kSyphonMsgAddClientForInfo = 0,
    kSyphonMsgAddClientForFrames = 1,
    kSyphonMsgRemoveClientForInfo = 2,
    kSyphonMsgRemoveClientForFrames = 3,
    kSyphonMsgUpdateSurfaceID = 4,
    kSyphonMsgNewFrame = 5,
};

@interface LeCamSyphonServer : NSObject
@property (nonatomic, copy) NSString *uuid;
@property (nonatomic, copy) NSString *serverName;
@property (nonatomic, assign) IOSurfaceRef surface;
@property (nonatomic, assign) uint32_t width;
@property (nonatomic, assign) uint32_t height;
@property (nonatomic, assign) CFMessagePortRef localPort;
@property (nonatomic, assign) CFRunLoopSourceRef portSource;
@property (nonatomic, strong) NSMutableDictionary<NSString *, NSValue *> *infoClients;
@property (nonatomic, strong) NSMutableDictionary<NSString *, NSValue *> *frameClients;
@property (nonatomic, strong) NSThread *runLoopThread;
@property (nonatomic, assign) CFRunLoopRef portRunLoop;
@property (nonatomic, assign) BOOL stopped;
@property (nonatomic, strong) id announceObserver;
@end

static NSData *lecam_encode_plist(id obj) {
    if (!obj) return nil;
    return [NSPropertyListSerialization dataWithPropertyList:obj
                                                      format:NSPropertyListBinaryFormat_v1_0
                                                     options:0
                                                       error:nil];
}

static id lecam_decode_plist(CFDataRef data) {
    if (!data) return nil;
    NSData *ns = (__bridge NSData *)data;
    if (ns.length == 0) return nil;
    return [NSPropertyListSerialization propertyListWithData:ns
                                                     options:NSPropertyListImmutable
                                                      format:NULL
                                                       error:nil];
}

static void lecam_send_to_port(CFMessagePortRef remote, int32_t msgid, NSData *payload) {
    if (!remote || !CFMessagePortIsValid(remote)) return;
    CFDataRef cfData = payload ? (__bridge CFDataRef)payload : NULL;
    CFMessagePortSendRequest(remote, msgid, cfData, 0.05, 0.0, NULL, NULL);
}

static CFDataRef lecam_syphon_port_callback(CFMessagePortRef local,
                                            SInt32 msgid,
                                            CFDataRef data,
                                            void *info) {
    (void)local;
    if (!info) return NULL;
    @autoreleasepool {
        LeCamSyphonServer *srv = (__bridge LeCamSyphonServer *)info;
        if (srv.stopped) return NULL;

        id decoded = lecam_decode_plist(data);
        if (![decoded isKindOfClass:[NSString class]]) return NULL;
        NSString *clientPortName = (NSString *)decoded;
        if (clientPortName.length == 0) return NULL;

        @synchronized(srv) {
            switch (msgid) {
                case kSyphonMsgAddClientForInfo: {
                    CFMessagePortRef remote = CFMessagePortCreateRemote(
                        kCFAllocatorDefault, (__bridge CFStringRef)clientPortName);
                    if (remote) {
                        NSValue *old = srv.infoClients[clientPortName];
                        if (old) {
                            CFMessagePortRef oldPort = (CFMessagePortRef)old.pointerValue;
                            if (oldPort) CFRelease(oldPort);
                        }
                        srv.infoClients[clientPortName] = [NSValue valueWithPointer:remote];
                        if (srv.surface) {
                            NSNumber *sid = @(IOSurfaceGetID(srv.surface));
                            lecam_send_to_port(remote, kSyphonMsgUpdateSurfaceID, lecam_encode_plist(sid));
                        }
                    }
                    break;
                }
                case kSyphonMsgAddClientForFrames: {
                    CFMessagePortRef remote = CFMessagePortCreateRemote(
                        kCFAllocatorDefault, (__bridge CFStringRef)clientPortName);
                    if (remote) {
                        NSValue *old = srv.frameClients[clientPortName];
                        if (old) {
                            CFMessagePortRef oldPort = (CFMessagePortRef)old.pointerValue;
                            if (oldPort) CFRelease(oldPort);
                        }
                        srv.frameClients[clientPortName] = [NSValue valueWithPointer:remote];
                    }
                    break;
                }
                case kSyphonMsgRemoveClientForInfo: {
                    NSValue *old = srv.infoClients[clientPortName];
                    if (old) {
                        CFMessagePortRef oldPort = (CFMessagePortRef)old.pointerValue;
                        if (oldPort) CFRelease(oldPort);
                        [srv.infoClients removeObjectForKey:clientPortName];
                    }
                    break;
                }
                case kSyphonMsgRemoveClientForFrames: {
                    NSValue *old = srv.frameClients[clientPortName];
                    if (old) {
                        CFMessagePortRef oldPort = (CFMessagePortRef)old.pointerValue;
                        if (oldPort) CFRelease(oldPort);
                        [srv.frameClients removeObjectForKey:clientPortName];
                    }
                    break;
                }
                default:
                    break;
            }
        }
    }
    return NULL;
}

@implementation LeCamSyphonServer

- (NSDictionary *)serverDescription {
    return @{
        @"SyphonServerDescriptionDictionaryVersionKey": @(0),
        @"SyphonServerDescriptionUUIDKey": self.uuid ?: @"",
        @"SyphonServerDescriptionNameKey": self.serverName ?: @"LeCam",
        @"SyphonServerDescriptionAppNameKey": @"LeCam",
        @"SyphonServerDescriptionSurfacesKey": @[
            @{@"SyphonSurfaceType": @"SyphonSurfaceTypeIOSurface"}
        ],
    };
}

- (void)broadcastNotification:(NSString *)name {
    [[NSDistributedNotificationCenter defaultCenter]
        postNotificationName:name
                      object:nil
                    userInfo:[self serverDescription]
          deliverImmediately:YES];
}

- (BOOL)ensureSurfaceWidth:(uint32_t)w height:(uint32_t)h {
    if (self.surface && self.width == w && self.height == h) {
        return YES;
    }
    if (self.surface) {
        CFRelease(self.surface);
        self.surface = NULL;
    }
    size_t bpr = ((size_t)w * 4 + 15) & ~(size_t)15;
    size_t allocSize = bpr * h;
    NSDictionary *props = @{
        (NSString *)kIOSurfaceWidth: @(w),
        (NSString *)kIOSurfaceHeight: @(h),
        (NSString *)kIOSurfaceBytesPerElement: @(4),
        (NSString *)kIOSurfaceBytesPerRow: @(bpr),
        (NSString *)kIOSurfaceAllocSize: @(allocSize),
        (NSString *)kIOSurfacePixelFormat: @(kCVPixelFormatType_32BGRA),
        (NSString *)kIOSurfaceIsGlobal: @YES,
    };
    self.surface = IOSurfaceCreate((__bridge CFDictionaryRef)props);
    if (!self.surface) return NO;
    self.width = w;
    self.height = h;

    NSNumber *sid = @(IOSurfaceGetID(self.surface));
    NSData *payload = lecam_encode_plist(sid);
    @synchronized(self) {
        NSMutableArray<NSString *> *dead = [NSMutableArray array];
        for (NSString *key in self.infoClients) {
            CFMessagePortRef remote = (CFMessagePortRef)self.infoClients[key].pointerValue;
            if (!remote || !CFMessagePortIsValid(remote)) {
                [dead addObject:key];
            } else {
                lecam_send_to_port(remote, kSyphonMsgUpdateSurfaceID, payload);
            }
        }
        for (NSString *k in dead) {
            CFMessagePortRef p = (CFMessagePortRef)self.infoClients[k].pointerValue;
            if (p) CFRelease(p);
            [self.infoClients removeObjectForKey:k];
        }
    }
    [self broadcastNotification:kSyphonUpdate];
    return YES;
}

- (void)runPortThread:(dispatch_semaphore_t)readySem {
    @autoreleasepool {
        self.portRunLoop = CFRunLoopGetCurrent();
        if (self.portSource) {
            CFRunLoopAddSource(self.portRunLoop, self.portSource, kCFRunLoopCommonModes);
        }
        dispatch_semaphore_signal(readySem);
        while (!self.stopped) {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.2, false);
        }
        if (self.portSource) {
            CFRunLoopRemoveSource(self.portRunLoop, self.portSource, kCFRunLoopCommonModes);
        }
        self.portRunLoop = NULL;
    }
}

- (void)teardown {
    self.stopped = YES;
    if (self.announceObserver) {
        [[NSDistributedNotificationCenter defaultCenter] removeObserver:self.announceObserver];
        self.announceObserver = nil;
    }
    [self broadcastNotification:kSyphonRetire];
    if (self.portRunLoop) {
        CFRunLoopStop(self.portRunLoop);
    }
    if (self.localPort) {
        CFMessagePortInvalidate(self.localPort);
        CFRelease(self.localPort);
        self.localPort = NULL;
    }
    if (self.portSource) {
        CFRelease(self.portSource);
        self.portSource = NULL;
    }
    @synchronized(self) {
        for (NSString *k in self.infoClients) {
            CFMessagePortRef p = (CFMessagePortRef)self.infoClients[k].pointerValue;
            if (p) CFRelease(p);
        }
        [self.infoClients removeAllObjects];
        for (NSString *k in self.frameClients) {
            CFMessagePortRef p = (CFMessagePortRef)self.frameClients[k].pointerValue;
            if (p) CFRelease(p);
        }
        [self.frameClients removeAllObjects];
    }
    if (self.surface) {
        CFRelease(self.surface);
        self.surface = NULL;
    }
}

@end

void *lecam_syphon_start(const char *name_cstr, uint32_t width, uint32_t height) {
    @autoreleasepool {
        LeCamSyphonServer *srv = [[LeCamSyphonServer alloc] init];
        srv.serverName = (name_cstr && name_cstr[0] != '\0')
                             ? [NSString stringWithUTF8String:name_cstr]
                             : @"LeCam";
        srv.uuid = [NSString stringWithFormat:@"info.v002.Syphon.%@", [NSUUID UUID].UUIDString];
        srv.infoClients = [NSMutableDictionary dictionary];
        srv.frameClients = [NSMutableDictionary dictionary];

        CFMessagePortContext ctx;
        memset(&ctx, 0, sizeof(ctx));
        ctx.info = (__bridge void *)srv;

        Boolean shouldFree = false;
        srv.localPort = CFMessagePortCreateLocal(kCFAllocatorDefault,
                                                 (__bridge CFStringRef)srv.uuid,
                                                 lecam_syphon_port_callback,
                                                 &ctx,
                                                 &shouldFree);
        if (!srv.localPort) {
            return NULL;
        }
        srv.portSource = CFMessagePortCreateRunLoopSource(kCFAllocatorDefault, srv.localPort, 0);

        if (![srv ensureSurfaceWidth:(width & ~1u) height:(height & ~1u)]) {
            [srv teardown];
            return NULL;
        }

        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        srv.runLoopThread = [[NSThread alloc] initWithTarget:srv
                                                    selector:@selector(runPortThread:)
                                                      object:ready];
        srv.runLoopThread.name = @"lecam-syphon-ipc";
        [srv.runLoopThread start];
        dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));

        __weak LeCamSyphonServer *weakSrv = srv;
        srv.announceObserver = [[NSDistributedNotificationCenter defaultCenter]
            addObserverForName:kSyphonAnnounceReq
                        object:nil
                         queue:nil
                    usingBlock:^(NSNotification *note) {
                        (void)note;
                        LeCamSyphonServer *strongSrv = weakSrv;
                        if (strongSrv && !strongSrv.stopped) {
                            [strongSrv broadcastNotification:kSyphonAnnounce];
                        }
                    }];

        [srv broadcastNotification:kSyphonAnnounce];
        return (__bridge_retained void *)srv;
    }
}

void lecam_syphon_publish_bgra(void *handle, const uint8_t *bgra, uint32_t width, uint32_t height) {
    if (!handle || !bgra || width < 16 || height < 16) return;
    @autoreleasepool {
        LeCamSyphonServer *srv = (__bridge LeCamSyphonServer *)handle;
        if (srv.stopped) return;
        uint32_t w = width & ~1u;
        uint32_t h = height & ~1u;
        if (![srv ensureSurfaceWidth:w height:h] || !srv.surface) return;

        IOSurfaceLock(srv.surface, 0, NULL);
        uint8_t *dst = (uint8_t *)IOSurfaceGetBaseAddress(srv.surface);
        size_t dst_bpr = IOSurfaceGetBytesPerRow(srv.surface);
        size_t src_bpr = (size_t)w * 4;
        if (dst) {
            // Syphon OpenGL/Metal texture origin is bottom-left; flip rows so OBS Syphon Client
            // displays LeCam upright with zero manual vertical flip needed.
            for (uint32_t row = 0; row < h; ++row) {
                uint32_t dst_row = h - 1 - row;
                memcpy(dst + (size_t)dst_row * dst_bpr, bgra + (size_t)row * src_bpr, src_bpr);
            }
        }
        IOSurfaceUnlock(srv.surface, 0, NULL);

        @synchronized(srv) {
            NSMutableArray<NSString *> *dead = [NSMutableArray array];
            for (NSString *key in srv.frameClients) {
                CFMessagePortRef remote = (CFMessagePortRef)srv.frameClients[key].pointerValue;
                if (!remote || !CFMessagePortIsValid(remote)) {
                    [dead addObject:key];
                } else {
                    lecam_send_to_port(remote, kSyphonMsgNewFrame, nil);
                }
            }
            for (NSString *k in dead) {
                CFMessagePortRef p = (CFMessagePortRef)srv.frameClients[k].pointerValue;
                if (p) CFRelease(p);
                [srv.frameClients removeObjectForKey:k];
            }
        }
    }
}

void lecam_syphon_stop(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        LeCamSyphonServer *srv = (__bridge_transfer LeCamSyphonServer *)handle;
        [srv teardown];
    }
}
