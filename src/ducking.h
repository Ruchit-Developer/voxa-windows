// Only touched by main-thread dictation transitions. Core Audio uses UInt32
// for mute and Float32 for the normalized output level.
#import <AudioToolbox/AudioToolbox.h>
typedef union { UInt32 mute; Float32 volume; } PlaybackValue;
enum { PlaybackNormal, PlaybackHalf, PlaybackQuarter, PlaybackMute };

static struct {
    AudioDeviceID device;
    NSString *uid;
    AudioObjectPropertyAddress control;
    PlaybackValue original, applied;
    BOOL pending;
    NSUInteger generation;
} duck;

static BOOL readPlayback(AudioObjectID device, AudioObjectPropertyAddress property,
                         void *value, UInt32 size) {
    UInt32 bytes=size;
    return AudioObjectGetPropertyData(device,&property,0,NULL,&bytes,value)==noErr && bytes==size;
}

static NSString *outputUID(AudioDeviceID device) {
    AudioObjectPropertyAddress property={kAudioDevicePropertyDeviceUID,kAudioObjectPropertyScopeGlobal,
                                         kAudioObjectPropertyElementMain};
    CFStringRef uid=NULL;
    if (!readPlayback(device,property,&uid,sizeof(uid))) return nil;
    return CFBridgingRelease(uid);
}

// Match the driver's actual step once, then compare exactly on restore.
// Allow rounding by half a step on a 16-step device.
static void confirmPlayback(void) {
    PlaybackValue actual;
    if (!readPlayback(duck.device,duck.control,&actual,sizeof(actual)) ||
        !memcmp(&actual,&duck.original,sizeof(actual))) return;
    duck.pending=NO;
    if (duck.control.mSelector!=kAudioDevicePropertyMute &&
        actual.volume>=0 && actual.volume<duck.original.volume &&
        fabsf(actual.volume-duck.applied.volume)<=1.f/32)
        duck.applied=actual;
}

static void lowerPlayback(NSInteger mode) {
    if (duck.uid || mode<PlaybackHalf || mode>PlaybackMute) return;
    AudioObjectPropertyAddress output={kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,kAudioObjectPropertyElementMain};
    AudioDeviceID device;
    if (!readPlayback(kAudioObjectSystemObject,output,&device,sizeof(device)) || !device) return;
    NSString *uid=outputUID(device);
    if (!uid.length) return;

    AudioObjectPropertyAddress control={kAudioDevicePropertyMute,kAudioDevicePropertyScopeOutput,
                                        kAudioObjectPropertyElementMain};
    PlaybackValue original, target;
    BOOL hasMute=AudioObjectHasProperty(device,&control);
    if (hasMute &&
        (!readPlayback(device,control,&original,sizeof(original)) || original.mute)) return;
    if (mode==PlaybackMute) {
        if (!hasMute) return;
        target.mute=1;
    } else {
        // The virtual main control preserves the balance of stereo outputs.
        control.mSelector=kAudioHardwareServiceDeviceProperty_VirtualMainVolume;
        if (!readPlayback(device,control,&original,sizeof(original)) ||
            !(original.volume>0 && original.volume<=1)) return;
        target.volume=original.volume*(mode==PlaybackHalf ? .5f : .25f);
    }
    Boolean writable=false;
    if (AudioObjectIsPropertySettable(device,&control,&writable)!=noErr || !writable ||
        AudioObjectSetPropertyData(device,&control,0,NULL,sizeof(target),&target)!=noErr) return;
    duck.device=device;
    duck.uid=uid;
    duck.control=control;
    duck.original=original;
    duck.applied=target;
    duck.pending=YES;
    NSUInteger generation=++duck.generation;
    confirmPlayback();
    if (duck.pending) {
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,60*NSEC_PER_MSEC),dispatch_get_main_queue(),^{
            if (duck.uid && duck.generation==generation) confirmPlayback();
        });
    }
}

static void restorePlayback(void) {
    if (!duck.uid) return;
    if (duck.pending) confirmPlayback();
    NSString *uid=duck.uid;
    duck.uid=nil;
    // Never redirect a restore to the new default or to a reused device ID.
    PlaybackValue current;
    if ([uid isEqual:outputUID(duck.device)] &&
        readPlayback(duck.device,duck.control,&current,sizeof(current)) &&
        // On a quick cancel the driver may still be processing the first
        // write. Queue the original value behind it if nothing else changed.
        (!memcmp(&current,&duck.applied,sizeof(current)) ||
         (duck.pending && !memcmp(&current,&duck.original,sizeof(current)))))
        AudioObjectSetPropertyData(duck.device,&duck.control,0,NULL,sizeof(duck.original),&duck.original);
}
