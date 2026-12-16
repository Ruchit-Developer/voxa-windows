#include "ducking.h"

// Music and TV share the scripting codes below. Address the running process
// directly so a playback command never launches (or relaunches) a player.
typedef NSAppleEventDescriptor *MediaEvent;

static MediaEvent mediaProperty(OSType code, MediaEvent container) {
    MediaEvent spec=[NSAppleEventDescriptor recordDescriptor];
    [spec setDescriptor:[NSAppleEventDescriptor descriptorWithTypeCode:typeProperty] forKeyword:keyAEDesiredClass];
    [spec setDescriptor:[NSAppleEventDescriptor descriptorWithEnumCode:formPropertyID] forKeyword:keyAEKeyForm];
    [spec setDescriptor:[NSAppleEventDescriptor descriptorWithTypeCode:code] forKeyword:keyAEKeyData];
    [spec setDescriptor:container ?: NSAppleEventDescriptor.nullDescriptor forKeyword:keyAEContainer];
    return [spec coerceToDescriptorType:typeObjectSpecifier];
}

@interface VoxaMediaPause : NSObject
@property(nonatomic,strong) NSRunningApplication *player;
@property(atomic) BOOL ended;
@property(nonatomic,copy) NSString *track;
@property(nonatomic,strong) NSNumber *position;
@end

@implementation VoxaMediaPause
- (MediaEvent)send:(OSType)command property:(MediaEvent)property {
    if (!self.player || self.player.terminated) return nil;
    MediaEvent target=[NSAppleEventDescriptor descriptorWithProcessIdentifier:self.player.processIdentifier];
    MediaEvent event=[NSAppleEventDescriptor appleEventWithEventClass:property ? kAECoreSuite : 'hook'
        eventID:command targetDescriptor:target returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    if (property) [event setParamDescriptor:property forKeyword:keyDirectObject];
    MediaEvent reply=[event sendEventWithOptions:NSAppleEventSendWaitForReply|NSAppleEventSendNeverInteract
        timeout:0.5 error:nil];
    if ([reply paramDescriptorForKeyword:keyErrorNumber].int32Value) return nil;
    return property ? [reply paramDescriptorForKeyword:keyDirectObject] : reply;
}
- (OSType)state {
    return [self send:kAEGetData property:mediaProperty('pPlS',nil)].enumCodeValue;
}
- (NSString *)currentTrack {
    MediaEvent value=[self send:kAEGetData property:mediaProperty('pPIS',mediaProperty('pTrk',nil))];
    return value.descriptorType==typeNull || value.typeCodeValue==cMissingValue ? nil : value.stringValue;
}
- (NSNumber *)currentPosition {
    MediaEvent value=[[self send:kAEGetData property:mediaProperty('pPos',nil)] coerceToDescriptorType:typeIEEE64BitFloatingPoint];
    return value && isfinite(value.doubleValue) ? @(value.doubleValue) : nil;
}
- (void)pause {
    if (self.ended || self.state!='kPSP' || self.ended) return;
    NSString *track=self.currentTrack;
    if (!track.length || !self.currentPosition || self.state!='kPSP' || self.ended) return;
    if (![self send:'Paus' property:nil]) return;
    // Claim only a confirmed pause. Never toggle playback or guess on errors.
    NSNumber *position=self.currentPosition;
    if (position && self.state=='kPSp' && [track isEqual:self.currentTrack]) {
        self.track=track;
        self.position=position;
    }
}
- (void)resume {
    NSString *track=self.track;
    self.track=nil;
    if (track && [track isEqual:self.currentTrack] &&
        [self.position isEqual:self.currentPosition] && self.state=='kPSp')
        [self send:'Play' property:nil];
}
@end

// Only main-thread dictation transitions touch the session. Serialize commands
// per player across rapid recordings, away from the UI and audio callbacks.
static NSArray<VoxaMediaPause *> *mediaSession;
static dispatch_queue_t mediaQueues[2];
static dispatch_group_t mediaRestores;

void end_media_pause(void) {
    restorePlayback();
    [mediaSession enumerateObjectsUsingBlock:^(VoxaMediaPause *pause, NSUInteger i, BOOL *stop) {
        pause.ended=YES;
        dispatch_group_async(mediaRestores,mediaQueues[i], ^{ [pause resume]; });
    }];
    mediaSession=nil;
}

void begin_media_pause(void) {
    BOOL pausePlayers=[prefs() boolForKey:@"pauseMedia"];
    NSInteger level=[prefs() integerForKey:@"playbackLevel"];
    if (mediaSession || (!pausePlayers && !level)) return;
    if (!mediaRestores) {
        mediaRestores=dispatch_group_create();
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillTerminateNotification
            object:nil queue:nil usingBlock:^(NSNotification *note) {
                end_media_pause();
                // A hung player or an unanswered permission prompt must not block quit.
                dispatch_group_wait(mediaRestores,dispatch_time(DISPATCH_TIME_NOW,NSEC_PER_SEC));
            }];
    }
    lowerPlayback(level);
    if (!pausePlayers) return;
    NSMutableArray *session=[NSMutableArray array];
    for (NSString *bundle in @[@"com.apple.Music",@"com.apple.TV"]) {
        VoxaMediaPause *pause=[VoxaMediaPause new];
        pause.player=[NSRunningApplication runningApplicationsWithBundleIdentifier:bundle].firstObject;
        NSUInteger i=session.count;
        [session addObject:pause];
        if (!mediaQueues[i]) mediaQueues[i]=dispatch_queue_create("sh.codework.voxa.media",DISPATCH_QUEUE_SERIAL);
        dispatch_async(mediaQueues[i], ^{ [pause pause]; });
    }
    mediaSession=session;
}
