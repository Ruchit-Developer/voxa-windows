// Simulate the players' scripting replies without touching real playback.
#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#include <assert.h>
static NSUserDefaults *prefs(void) { return nil; }
#include "../src/media.h"

@interface TestPause : VoxaMediaPause
@property OSType playback;
@property NSString *identity;
@property double seconds;
@property BOOL denied, cancelDuringPause;
@property int pauses, plays;
@end

@implementation TestPause
- (MediaEvent)send:(OSType)command property:(MediaEvent)property {
    if (command==kAEGetData) {
        assert(property.descriptorType==typeObjectSpecifier);
        switch ([property descriptorForKeyword:keyAEKeyData].typeCodeValue) {
            case 'pPlS': return [NSAppleEventDescriptor descriptorWithEnumCode:self.playback];
            case 'pPos': return [NSAppleEventDescriptor descriptorWithDouble:self.seconds];
            case 'pPIS': return self.identity ? [NSAppleEventDescriptor descriptorWithString:self.identity] : nil;
        }
    }
    if (command=='Paus') {
        self.pauses++;
        if (self.denied) return nil;
        if (self.cancelDuringPause) self.ended=YES;
        self.playback='kPSp';
    } else if (command=='Play') {
        self.plays++;
        self.playback='kPSP';
    } else assert(false);
    return NSAppleEventDescriptor.nullDescriptor;
}
@end

int main(void) {
    @autoreleasepool {
        begin_media_pause();
        assert(!mediaSession);
        for (int i=0;i<11;i++) {
            TestPause *p=[TestPause new];
            p.playback=i==1 ? 'kPSp' : 'kPSP';
            p.identity=i==2 ? nil : @"ABCD1234";
            p.seconds=i==10 ? NAN : 12.7;
            p.ended=i==3;
            p.denied=i==4;
            p.cancelDuringPause=i==9;
            [p pause];
            assert(p.pauses==(i==0 || (i>=4 && i<=9)));
            p.ended=YES;
            if (i==4) p.playback='kPSp'; // User paused after a failed command.
            if (i==5) p.playback='kPSP';
            if (i==6) p.identity=@"OTHER";
            if (i==7) p.seconds+=1;
            if (i==8) p.identity=nil;
            [p resume];
            [p resume];
            assert(p.plays==(i==0 || i==9));
        }
    }
    puts("Media pause tests passed");
}
