// Simulate Core Audio with no access to real audio controls.
#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#import <AudioToolbox/AudioToolbox.h>
#include <assert.h>

static NSInteger mode;
@interface FakePlaybackSettings : NSObject
@end
@implementation FakePlaybackSettings
- (NSInteger)integerForKey:(NSString *)key { assert([key isEqual:@"playbackLevel"]); return mode; }
- (BOOL)boolForKey:(NSString *)key { assert([key isEqual:@"pauseMedia"]); return NO; }
@end
static FakePlaybackSettings *prefs(void) { return [FakePlaybackSettings new]; }

static AudioDeviceID output=42;
static NSString *uid=@"speakers";
static Float32 volume;
static UInt32 muted;
static int writes;
static BOOL deferWrite, roundWrite;
static Float32 queued;
static void (^confirmLater)(void);
static BOOL fakeWritable=YES, failed, offline;

static OSStatus readControl(AudioObjectID device, const AudioObjectPropertyAddress *a,
                            UInt32 ignored, const void *data, UInt32 *size, void *value) {
    assert(a->mElement==kAudioObjectPropertyElementMain);
    if (a->mSelector==kAudioHardwarePropertyDefaultOutputDevice) {
        assert(device==kAudioObjectSystemObject && a->mScope==kAudioObjectPropertyScopeGlobal);
        *(AudioDeviceID *)value=output;
        return noErr;
    }
    assert(device==42);
    if (offline) return kAudioHardwareBadDeviceError;
    if (a->mSelector==kAudioDevicePropertyDeviceUID) {
        assert(a->mScope==kAudioObjectPropertyScopeGlobal);
        *(CFStringRef *)value=CFBridgingRetain(uid);
        return noErr;
    }
    assert(a->mScope==kAudioDevicePropertyScopeOutput && *size==4);
    if (a->mSelector==kAudioDevicePropertyMute) *(UInt32 *)value=muted;
    else {
        assert(a->mSelector==kAudioHardwareServiceDeviceProperty_VirtualMainVolume);
        *(Float32 *)value=volume;
    }
    return noErr;
}

static OSStatus writeControl(AudioObjectID device, const AudioObjectPropertyAddress *a,
                             UInt32 ignored, const void *data, UInt32 size, const void *value) {
    assert(device==42 && !offline && a->mScope==kAudioDevicePropertyScopeOutput && size==4);
    if (failed) return kAudioHardwareUnspecifiedError;
    writes++;
    if (a->mSelector==kAudioDevicePropertyMute) muted=*(const UInt32 *)value;
    else {
        assert(a->mSelector==kAudioHardwareServiceDeviceProperty_VirtualMainVolume);
        queued=*(const Float32 *)value;
        if (!deferWrite) volume=roundWrite ? roundf(queued*16)/16 : queued;
    }
    return noErr;
}

#define AudioObjectGetPropertyData readControl
#define AudioObjectSetPropertyData writeControl
#define AudioObjectIsPropertySettable(device,a,result) (*(result)=fakeWritable,noErr)
#define AudioObjectHasProperty(device,a) true
#define dispatch_after(when,queue,block) (confirmLater=(block))
#include "../src/media.h"

int main(void) {
    @autoreleasepool {
        volume=.8f;
        begin_media_pause();
        end_media_pause();
        assert(!writes);
        mode=PlaybackHalf;
        begin_media_pause();
        begin_media_pause();
        assert(writes==1 && volume==.4f);
        output=99; // Restore the original speakers, never the new output.
        end_media_pause();
        end_media_pause();
        assert(volume==.8f && writes==2);
        output=42;

        mode=PlaybackQuarter;
        begin_media_pause();
        assert(volume==.2f);
        volume=.35f;
        end_media_pause();
        assert(volume==.35f && writes==3);

        mode=PlaybackMute;
        begin_media_pause();
        assert(muted && volume==.35f);
        end_media_pause();
        assert(!muted && writes==5);
        begin_media_pause();
        muted=0;
        end_media_pause();
        assert(!muted && writes==6);

        muted=1;
        begin_media_pause();
        end_media_pause();
        muted=0;
        fakeWritable=NO;
        begin_media_pause();
        end_media_pause();
        fakeWritable=YES;
        failed=YES;
        begin_media_pause();
        failed=NO;
        end_media_pause();
        assert(writes==6);

        begin_media_pause();
        uid=@"replacement";
        end_media_pause();
        assert(writes==7);
        muted=0;
        begin_media_pause();
        offline=YES;
        end_media_pause();
        assert(writes==8);
        offline=NO;
        muted=0;
        begin_media_pause();
        [NSNotificationCenter.defaultCenter postNotificationName:NSApplicationWillTerminateNotification object:nil];
        assert(writes==10 && !muted);

        mode=PlaybackHalf;
        volume=.8f;
        roundWrite=YES;
        begin_media_pause();
        assert(volume==.375f);
        roundWrite=NO;
        end_media_pause();
        assert(volume==.8f);

        deferWrite=YES;
        begin_media_pause();
        assert(queued==.4f);
        end_media_pause();
        assert(queued==.8f);
        confirmLater();
        begin_media_pause();
        volume=.375f;
        confirmLater();
        deferWrite=NO;
        end_media_pause();
        assert(volume==.8f);
    }
    puts("Playback volume and mute tests passed");
}
