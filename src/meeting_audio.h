#import <ScreenCaptureKit/ScreenCaptureKit.h>

// The microphone clock drives delivery. Hold at most 250 ms of remote
// speech and never route it into the next recording or the input meter.
enum { RemoteCapacity=4000 };
static int16_t remotePCM[RemoteCapacity];
static size_t remoteStart,remoteCount;
static NSUInteger audioGeneration;
static void resetRemote(void) {
    os_unfair_lock_lock(&audioLock);
    audioGeneration++;
    remoteStart=remoteCount=0;
    memset(remotePCM,0,sizeof(remotePCM));
    os_unfair_lock_unlock(&audioLock);
}
static void appendRemote(NSUInteger generation,const float *samples,size_t count) {
    os_unfair_lock_lock(&audioLock);
    if (generation==audioGeneration && activeSink) {
        for (size_t i=0;i<count;i++) {
            float value=samples[i];
            int16_t pcm=isfinite(value) ? (int16_t)(fminf(1,fmaxf(-1,value))*32767) : 0;
            remotePCM[(remoteStart+remoteCount)%RemoteCapacity]=pcm;
            if (remoteCount<RemoteCapacity) remoteCount++;
            else remoteStart=(remoteStart+1)%RemoteCapacity;
        }
    }
    os_unfair_lock_unlock(&audioLock);
}
// Called under audioLock.
static void mixRemote(const int16_t *mic,int16_t *out,size_t count) {
    for (size_t i=0;i<count;i++) {
        int value=mic[i];
        if (remoteCount) {
            value+=remotePCM[remoteStart];
            remoteStart=(remoteStart+1)%RemoteCapacity;
            remoteCount--;
        }
        out[i]=(int16_t)MAX(INT16_MIN,MIN(INT16_MAX,value));
    }
}

@interface VoxaRemoteAudio : NSObject <SCStreamOutput,SCStreamDelegate>
@property NSUInteger generation;
@property BOOL reported;
@end
static SCStream *remoteStream;
static VoxaRemoteAudio *remoteOutput;
static void remoteStatus(NSString *message);
static void stopRemote(void) {
    resetRemote();
    SCStream *stream=remoteStream;
    remoteStream=nil;
    remoteOutput=nil;
    [stream stopCaptureWithCompletionHandler:nil];
}
@implementation VoxaRemoteAudio
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    dispatch_async(dispatch_get_main_queue(),^{
        if (stream==remoteStream) {stopRemote();remoteStatus(@"Mac audio stopped. Recording the microphone only.");}
    });
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (type!=SCStreamOutputTypeAudio || !CMSampleBufferDataIsReady(sample)) return;
    const AudioStreamBasicDescription *fmt=CMAudioFormatDescriptionGetStreamBasicDescription(CMSampleBufferGetFormatDescription(sample));
    CMItemCount frames=CMSampleBufferGetNumSamples(sample);
    if (frames<=0) return;
    float samples[4096];
    AudioBufferList buffers={1,{{1,sizeof(samples),samples}}};
    if (!fmt || fmt->mSampleRate!=16000 || fmt->mChannelsPerFrame!=1 || fmt->mBitsPerChannel!=32 ||
        !(fmt->mFormatFlags&kAudioFormatFlagIsFloat) || frames>4096 ||
        CMSampleBufferCopyPCMDataIntoAudioBufferList(sample,0,(int32_t)frames,&buffers)!=noErr) {
        if (!self.reported) dispatch_async(dispatch_get_main_queue(),^{
            if (stream==remoteStream) {stopRemote();remoteStatus(@"Mac audio format unavailable. Microphone only.");}
        });
        self.reported=YES;
        return;
    }
    appendRemote(self.generation,samples,(size_t)frames);
}
@end

static void startRemote(void) {
    stopRemote();
    NSUInteger generation=audioGeneration;
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES completionHandler:^(SCShareableContent *content,NSError *error){
        dispatch_async(dispatch_get_main_queue(),^{
            if (!meetingLive || generation!=audioGeneration) return;
            SCDisplay *display=content.displays.firstObject;
            if (error || !display) {remoteStatus(@"Check Screen & System Audio Recording access. Mic only.");return;}
            SCContentFilter *filter=[[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
            SCStreamConfiguration *config=[SCStreamConfiguration new];
            config.capturesAudio=YES;
            config.excludesCurrentProcessAudio=YES;
            config.channelCount=1;
            config.sampleRate=16000;
            remoteOutput=[VoxaRemoteAudio new];
            remoteOutput.generation=generation;
            SCStream *stream=[[SCStream alloc] initWithFilter:filter configuration:config delegate:remoteOutput];
            remoteStream=stream;
            // Subscribe only to audio, never to video frames.
            if (![stream addStreamOutput:remoteOutput type:SCStreamOutputTypeAudio
                sampleHandlerQueue:dispatch_queue_create("sh.codework.voxa.meeting-audio",DISPATCH_QUEUE_SERIAL) error:NULL]) {
                stopRemote();remoteStatus(@"Mac audio unavailable. Recording the microphone only.");return;
            }
            [stream startCaptureWithCompletionHandler:^(NSError *startError){
                dispatch_async(dispatch_get_main_queue(),^{
                    if (generation!=audioGeneration) {[stream stopCaptureWithCompletionHandler:nil];return;}
                    if (startError) {stopRemote();remoteStatus(@"Mac audio unavailable. Recording the microphone only.");}
                    else remoteStatus(nil);
                });
            }];
        });
    }];
}
