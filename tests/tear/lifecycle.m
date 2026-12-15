#import <AudioToolbox/AudioToolbox.h>

// Replace only the system audio queue. The native capture code owns routing,
// warm-up, queue reuse and teardown. No recording devices are accessed.
static int opens;
static NSString *device;
#define AudioQueueNewInput(fmt,callback,ctx,loop,mode,flags,out) (opens++,*(out)=(AudioQueueRef)&opens,0)
#define AudioQueueSetProperty(q,key,value,size) (device=(__bridge NSString *)*(value),0)
#define AudioQueueAllocateBuffer(q,size,out) (*(out)=NULL,0)
#define AudioQueueEnqueueBuffer(q,b,n,desc) 0
#define AudioQueueStart(q,time) 0
#define AudioQueueStop(q,sync) (void)0
#define AudioQueueDispose(q,sync) (void)0
#include "../delivery.m"

static void beginTrial(void) {
    closeInput();
    activeSink=NULL;
    testingMic=hasHostTime=NO;
    opens=routed=0;
    [prefs() registerDefaults:@{@"keepWarm":@YES,@"input":@"one"}];
}

static void sample(bool stamped) {
    int16_t pcm[]={1234};
    AudioTimeStamp t={.mHostTime=mach_absolute_time(), .mFlags=kAudioTimeStampHostTimeValid};
    routeAudio(pcm,1,stamped ? &t : NULL);
}

bool lifecycleSwitch(int when) {
    @autoreleasepool {
        beginTrial();
        assert(start_audio(&routed));
        sample(true);
        if (when==1) stop_audio();
        if (when) {
            // The Settings action closes idle input before changing the UID.
            closeWarmInput();
            [prefs() registerDefaults:@{@"input":@"two"}];
        }
        if (when!=1) stop_audio();
        assert(start_audio(&routed));
        BOOL correct=[device isEqual:[prefs() stringForKey:@"input"]];
        stop_audio();
        closeInput();
        return correct;
    }
}

int lifecycleOpens(int source) {
    @autoreleasepool {
        beginTrial();
        if (source==2) {
            assert(openInput());
            testingMic=YES;
            sample(true);
            stopMeter();
            opens=0;
        }
        assert(start_audio(&routed));
        if (source!=2) sample(source==1);
        stop_audio();
        assert(start_audio(&routed));
        stop_audio();
        closeInput();
        return opens;
    }
}

int lifecycleCapture(bool concurrent) {
    @autoreleasepool {
        beginTrial();
        if (!start_audio(&routed)) return -1;
        if (concurrent && start_audio(&opens)) return -1;
        sample(true);
        stop_audio();
        sample(true);
        if (!start_audio(&routed)) return -1;
        sample(true);
        stop_audio();
        closeInput();
        return routed;
    }
}

int lifecycleControls(int status,bool loaded) {
    @autoreleasepool {
        unloadButton=[NSButton new];
        verifyButton=[NSButton new];
        fileButton=[NSButton new];
        modelStatus=status;
        speech_memory(loaded);
        return verifyButton.enabled+2*fileButton.enabled+4*unloadButton.enabled;
    }
}
