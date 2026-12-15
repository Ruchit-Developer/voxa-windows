#import <os/lock.h>
#import <mach/mach_time.h>

// Main thread owns the queue and timers. Hold the lock only while routing a
// single 40 ms buffer, never while starting or disposing an Audio Queue.
static os_unfair_lock audioLock = OS_UNFAIR_LOCK_INIT;
static void *activeSink;
static uint64_t resumeAt;
static BOOL hasHostTime;
static NSTimer *warmTimer;
static BOOL closeAfterCapture;
static BOOL testingMic;
static unsigned testPeak, testFrames;

#include "meeting_audio.h"

static void routeAudio(const int16_t *pcm, size_t count, const AudioTimeStamp *t) {
    os_unfair_lock_lock(&audioLock);
    hasHostTime=t && (t->mFlags & kAudioTimeStampHostTimeValid);
    if (testingMic) {
        testFrames++;
        for (size_t i=0;i<count;i++) testPeak=MAX(testPeak,(unsigned)abs(pcm[i]));
    } else if (activeSink) {
        // Never include a buffer that started during idle warm-up.
        if (!resumeAt || (hasHostTime && t->mHostTime>=resumeAt)) {
            resumeAt=0;
            if (remoteCount && count<=640) {
                int16_t mixed[640];
                mixRemote(pcm,mixed,count);
                voxa_audio(activeSink,mixed,count);
            } else voxa_audio(activeSink,pcm,count);
        }
    }
    os_unfair_lock_unlock(&audioLock);
}

static void receive(void *context, AudioQueueRef q, AudioQueueBufferRef b,
                    const AudioTimeStamp *t, UInt32 packets, const AudioStreamPacketDescription *desc) {
    (void)context; (void)packets; (void)desc;
    routeAudio(b->mAudioData,b->mAudioDataByteSize/sizeof(int16_t),t);
    AudioQueueEnqueueBuffer(q,b,0,NULL);
}

static void closeInput(void) {
    [warmTimer invalidate];
    warmTimer=nil;
    if (queue) {
        AudioQueueStop(queue,true);
        AudioQueueDispose(queue,true);
        queue=NULL;
    }
}

static void closeWarmInput(void) {
    // Settings can change mid-recording. Finish on the original input,
    // then open the newly selected device for the next session.
    if (activeSink) closeAfterCapture=YES;
    if (warmTimer) closeInput();
}

static bool openInput(void) {
    AudioStreamBasicDescription fmt = {16000,kAudioFormatLinearPCM,
        kLinearPCMFormatFlagIsSignedInteger|kLinearPCMFormatFlagIsPacked,2,1,2,1,16,0};
    if (AudioQueueNewInput(&fmt,receive,NULL,NULL,NULL,0,&queue)) return false;
    CFStringRef uid = (__bridge CFStringRef)[prefs() stringForKey:@"input"];
    if (uid && AudioQueueSetProperty(queue,kAudioQueueProperty_CurrentDevice,&uid,sizeof(uid))) {
        closeInput(); return false;
    }
    for (int i=0;i<4;i++) {
        AudioQueueBufferRef b;
        if (AudioQueueAllocateBuffer(queue,1280,&b) || AudioQueueEnqueueBuffer(queue,b,0,NULL)) {
            closeInput(); return false;
        }
    }
    if (AudioQueueStart(queue,NULL)) { closeInput(); return false; }
    return true;
}

bool start_audio(void *sink) {
    if (testingMic || activeSink) return false;
    BOOL warm=warmTimer!=nil;
    [warmTimer invalidate];
    warmTimer=nil;
    if (!warm && !openInput()) return false;
    closeAfterCapture=NO;
    os_unfair_lock_lock(&audioLock);
    // Only buffers from this recording can qualify its queue for reuse.
    hasHostTime=NO;
    resumeAt=warm ? mach_absolute_time() : 0;
    activeSink=sink;
    os_unfair_lock_unlock(&audioLock);
    return true;
}

void stop_audio(void) {
    os_unfair_lock_lock(&audioLock);
    activeSink=NULL;
    BOOL canReuse=hasHostTime;
    hasHostTime=NO;
    os_unfair_lock_unlock(&audioLock);
    if (queue && canReuse && !closeAfterCapture && [prefs() boolForKey:@"keepWarm"]) {
        warmTimer=[NSTimer timerWithTimeInterval:5 repeats:NO block:^(NSTimer *timer) {
            if (timer==warmTimer) closeInput();
        }];
        [NSRunLoop.mainRunLoop addTimer:warmTimer forMode:NSRunLoopCommonModes];
    } else closeInput();
}

static BOOL startMeter(void) {
    if (testingMic || activeSink || !microphone()) return NO;
    closeWarmInput();
    if (!openInput()) return NO;
    os_unfair_lock_lock(&audioLock);
    testingMic=YES;
    testPeak=testFrames=0;
    os_unfair_lock_unlock(&audioLock);
    return YES;
}

static void stopMeter(void) {
    if (!testingMic) return;
    os_unfair_lock_lock(&audioLock);
    testingMic=NO;
    os_unfair_lock_unlock(&audioLock);
    closeInput();
}
