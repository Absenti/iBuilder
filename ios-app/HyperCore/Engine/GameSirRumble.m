// Rumble for the GameSir G8+ MFi over USB-C.
//
// iOS gives GameController no rumble motor for this pad, so the engine finds none (no "haptics: player n controller ..." line in the log). The pad takes its
// motor levels through ExternalAccessory instead, on the protocol com.xiaoji.M2boot (report 0x04: left motor, enable, right motor, enable). The engine has a hook for
// controllers it does not drive itself, dm_haptics_apple_set_sink (Rumble strength and Rumble cutoff already applied, amplitudes 0..1): this file installs a sink there
// for that pad and writes its levels to the accessory.
//
// The protocol and the packet are those of XeniOS (xenia hid/sdl/gamesir_g8_mfi_rumble_profile_ios.cc, ea_rumble_ios.mm; BSD licence, Ben Vanik / the Xenia project).
// The app's Info.plist must list the protocol (UISupportedExternalAccessoryProtocols), or iOS refuses the session.

#import <Foundation/Foundation.h>
#import <GameController/GameController.h>
#import <ExternalAccessory/ExternalAccessory.h>
#import <UIKit/UIKit.h>
#include <stdatomic.h>

typedef struct { float amplitude_low, frequency_low, amplitude_high, frequency_high; } IBVibration;
typedef struct { int player; uint64_t epoch; IBVibration motor[2]; } IBHapticState;   // the engine's dm_haptic_state (hle_haptics.h)

// app/gameapp_shim_rust.c: dm_haptics_apple_set_sink of the loaded host (0 when the host has none)
extern int gameapp_haptics_set_sink(int player, void (*sink)(const void *state));

static NSString *const kIBProtocol = @"com.xiaoji.M2boot";
static const NSTimeInterval kIBResend = 0.167253;   // the pad stops its motors when a level is not refreshed for a while
enum { kIBPacketSize = 9 };

@interface IBGameSirRumble : NSObject <NSStreamDelegate>
+ (instancetype)shared;
- (void)requestLeft:(uint8_t)left right:(uint8_t)right;
- (void)probeAndTestPulse;
- (void)stopAndClose;
@end

@implementation IBGameSirRumble {
    EASession *_session;
    NSTimer *_resend;
    BOOL _appActive;
    uint8_t _current[kIBPacketSize];
    uint8_t _writing[kIBPacketSize];
    NSInteger _writingOffset;
    BOOL _isWriting, _hasQueued;
    uint8_t _queued[kIBPacketSize];
    uint8_t _lastLeft, _lastRight;
    BOOL _didTestPulse;
}

+ (instancetype)shared {
    static IBGameSirRumble *s;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ s = [IBGameSirRumble new]; });
    return s;
}

- (instancetype)init {
    if ((self = [super init])) {
        _appActive = YES;
        NSNotificationCenter *nc = NSNotificationCenter.defaultCenter;
        [nc addObserver:self selector:@selector(resigned) name:UIApplicationWillResignActiveNotification object:nil];
        [nc addObserver:self selector:@selector(became) name:UIApplicationDidBecomeActiveNotification object:nil];
    }
    return self;
}
- (void)resigned { _appActive = NO; [self stopAndClose]; }
- (void)became { _appActive = YES; }

// Called on the engine's rumble queue: only hand the levels over, the accessory is driven from the main queue
- (void)requestLeft:(uint8_t)left right:(uint8_t)right {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!self->_appActive) return;
        self->_lastLeft = left; self->_lastRight = right;
        [self encode:left right:right into:self->_current];
        if (left || right) [self startResend]; else { [self stopResend]; if (!self->_session) return; }
        [self queue:self->_current];
    });
}

// Logs connected ExternalAccessory devices and sends a single gentle pulse on attach
// so the USB-C rumble path is verified independently of whether the game has rumbled yet.
- (void)probeAndTestPulse {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSArray<EAAccessory *> *list = EAAccessoryManager.sharedAccessoryManager.connectedAccessories;
        NSLog(@"[ibuilder] GameSir rumble: probing ExternalAccessory (%lu connected)", (unsigned long)list.count);
        for (EAAccessory *x in list) {
            NSLog(@"[ibuilder]   accessory '%@' manufacturer '%@' model '%@' protocols %@ connected %d",
                  x.name, x.manufacturer, x.modelNumber, x.protocolStrings, x.connected);
        }
        if (!self->_appActive || self->_didTestPulse) return;
        if ([self open]) {
            self->_didTestPulse = YES;
            NSLog(@"[ibuilder] GameSir rumble: sending 150ms test pulse");
            [self requestLeft:100 right:100];
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.15 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
                [self requestLeft:0 right:0];
            });
        }
    });
}

- (void)encode:(uint8_t)l right:(uint8_t)r into:(uint8_t *)out {
    memset(out, 0, kIBPacketSize);
    out[0] = 0x04; out[1] = l; out[2] = 0x01; out[3] = r; out[4] = 0x01;
}
- (void)encode:(uint8_t)l right:(uint8_t)r { [self encode:l right:r into:_current]; }

- (void)startResend {
    if (_resend) return;
    __weak IBGameSirRumble *weak = self;
    _resend = [NSTimer timerWithTimeInterval:kIBResend repeats:YES block:^(NSTimer *t) {
        IBGameSirRumble *s = weak;
        if (!s || !s->_appActive) { [t invalidate]; return; }
        [s queue:s->_current];
    }];
    [NSRunLoop.mainRunLoop addTimer:_resend forMode:NSRunLoopCommonModes];
}
- (void)stopResend { [_resend invalidate]; _resend = nil; }

- (EAAccessory *)accessory {
    EAAccessory *fallback = nil;
    for (EAAccessory *a in EAAccessoryManager.sharedAccessoryManager.connectedAccessories) {
        if (!a.connected || ![a.protocolStrings containsObject:kIBProtocol]) continue;
        if ([a.manufacturer caseInsensitiveCompare:@"GameSir"] == NSOrderedSame && [a.modelNumber caseInsensitiveCompare:@"G8+ MFi"] == NSOrderedSame) {
            return a;
        }
        if (!fallback) fallback = a;
    }
    if (fallback) {
        NSLog(@"[ibuilder] GameSir rumble: using %@ accessory '%@' manufacturer '%@' model '%@'",
              kIBProtocol, fallback.name, fallback.manufacturer, fallback.modelNumber);
    }
    return fallback;
}

- (BOOL)open {
    if (_session) return YES;
    if (!_appActive) return NO;
    EAAccessory *a = [self accessory];
    if (!a) {
        NSLog(@"[ibuilder] GameSir rumble: no G8+ MFi accessory with protocol %@ (the app's Info.plist must list it); connected accessories: %lu", kIBProtocol,
              (unsigned long)EAAccessoryManager.sharedAccessoryManager.connectedAccessories.count);
        for (EAAccessory *x in EAAccessoryManager.sharedAccessoryManager.connectedAccessories)
            NSLog(@"[ibuilder]   accessory '%@' manufacturer '%@' model '%@' protocols %@ connected %d", x.name, x.manufacturer, x.modelNumber, x.protocolStrings, x.connected);
        return NO;
    }
    EASession *s = [[EASession alloc] initWithAccessory:a forProtocol:kIBProtocol];
    if (!s.inputStream || !s.outputStream) { NSLog(@"[ibuilder] GameSir rumble: could not open a %@ session", kIBProtocol); return NO; }
    for (NSStream *st in @[s.inputStream, s.outputStream]) {
        st.delegate = self;
        [st scheduleInRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
        [st open];
    }
    _session = s;
    NSLog(@"[ibuilder] GameSir rumble: opened a %@ session", kIBProtocol);
    return YES;
}

- (void)closeSession {
    [self stopResend];
    _hasQueued = NO; _isWriting = NO;
    if (!_session) return;
    for (NSStream *st in @[_session.inputStream, _session.outputStream]) {
        st.delegate = nil;
        [st close];
        [st removeFromRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    }
    _session = nil;
}

- (void)queue:(const uint8_t *)packet {
    memcpy(_queued, packet, kIBPacketSize);
    _hasQueued = YES;
    if ([self open]) [self flush];
}

- (void)flush {
    NSOutputStream *out = _session.outputStream;
    while (out.hasSpaceAvailable) {
        if (!_isWriting) {
            if (!_hasQueued) return;
            memcpy(_writing, _queued, kIBPacketSize);
            _hasQueued = NO; _writingOffset = 0; _isWriting = YES;
        }
        NSInteger n = [out write:_writing + _writingOffset maxLength:kIBPacketSize - _writingOffset];
        if (n <= 0) { NSLog(@"[ibuilder] GameSir rumble: write failed (%ld)", (long)n); [self closeSession]; return; }
        _writingOffset += n;
        if (_writingOffset == kIBPacketSize) _isWriting = NO;
    }
}

// Best effort: a stop packet, then the session goes
- (void)stopAndClose {
    [self stopResend];
    if (_session) {
        uint8_t stop[kIBPacketSize];
        [self encode:0 right:0 into:stop];
        [self queue:stop];
    }
    [self closeSession];
}

- (void)stream:(NSStream *)stream handleEvent:(NSStreamEvent)event {
    switch (event) {
        case NSStreamEventHasBytesAvailable: {   // nothing to read, but the pad stalls when its reports pile up
            uint8_t buf[64];
            NSInputStream *in = (NSInputStream *)stream;
            while (in.hasBytesAvailable && [in read:buf maxLength:sizeof buf] > 0) {}
        } break;
        case NSStreamEventHasSpaceAvailable: [self flush]; break;
        case NSStreamEventErrorOccurred:
        case NSStreamEventEndEncountered:
            NSLog(@"[ibuilder] GameSir rumble: session ended");
            [self closeSession];
            break;
        default: break;
    }
}
@end

// ---- the engine's sink and the controller watch ----

static uint8_t ib_level(float a, float b) {
    float v = a > b ? a : b;
    if (!(v > 0)) return 0;
    if (v > 1) v = 1;
    return (uint8_t)(v * 255.0f + 0.5f);
}
static void ib_sink(const void *state) {
    const IBHapticState *st = (const IBHapticState *)state;
    if (!st) return;
    uint8_t l = ib_level(st->motor[0].amplitude_low, st->motor[0].amplitude_high);
    uint8_t r = ib_level(st->motor[1].amplitude_low, st->motor[1].amplitude_high);
    // diagnostics: the first calls, then every change of level (the log shows whether the game's rumble reaches this sink at all)
    static _Atomic int calls, last = -1;
    int n = atomic_fetch_add(&calls, 1), now = (l << 8) | r;
    if (n < 6 || atomic_exchange(&last, now) != now) NSLog(@"[ibuilder] GameSir rumble: sink call %d: left %d right %d (raw %.2f/%.2f %.2f/%.2f)", n, l, r,
        st->motor[0].amplitude_low, st->motor[0].amplitude_high, st->motor[1].amplitude_low, st->motor[1].amplitude_high);
    [[IBGameSirRumble shared] requestLeft:l right:r];
}

static BOOL ib_is_g8(GCController *c) {
    NSString *n = c.vendorName ?: @"";
    return [n rangeOfString:@"gamesir" options:NSCaseInsensitiveSearch].location != NSNotFound
        && [n rangeOfString:@"g8+" options:NSCaseInsensitiveSearch].location != NSNotFound
        && [n rangeOfString:@"mfi" options:NSCaseInsensitiveSearch].location != NSNotFound;
}

static int ib_attached_player = -1;

static void ib_attach(GCController *c) {
    if (!ib_is_g8(c)) return;
    int p = (int)c.playerIndex;                  // the engine gives the pad its player (the light) when it joins
    if (p < 0 || p > 7) p = 0;
    if (gameapp_haptics_set_sink(p, ib_sink)) {
        ib_attached_player = p;
        NSLog(@"[ibuilder] GameSir rumble: '%@' player %d goes through ExternalAccessory", c.vendorName, p + 1);
        [[IBGameSirRumble shared] probeAndTestPulse];
    } else {
        NSLog(@"[ibuilder] GameSir rumble: this host has no dm_haptics_apple_set_sink");
    }
}

// Called by the shim each time the game's pad is made (the engine's rumble system exists by then)
void ibuilder_gamesir_rumble_start(void) {
    setenv("DM_RUMBLE_LOG", "1", 1);   // the engine then logs the rumble the game sends (hle_hid.c)
    dispatch_async(dispatch_get_main_queue(), ^{
        static dispatch_once_t once;
        dispatch_once(&once, ^{
            NSNotificationCenter *nc = NSNotificationCenter.defaultCenter;
            [nc addObserverForName:GCControllerDidConnectNotification object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *n) {
                GCController *c = n.object;
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(1.5 * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{ ib_attach(c); });   // after the engine has set its player
            }];
            [nc addObserverForName:GCControllerDidDisconnectNotification object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *n) {
                if (ib_is_g8(n.object) && ib_attached_player >= 0) {
                    gameapp_haptics_set_sink(ib_attached_player, NULL);
                    ib_attached_player = -1;
                    [[IBGameSirRumble shared] stopAndClose];
                }
            }];
        });
        for (GCController *c in GCController.controllers) ib_attach(c);
    });
}
