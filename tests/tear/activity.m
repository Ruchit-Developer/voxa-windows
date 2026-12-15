#import <Cocoa/Cocoa.h>

// Exercise native history operations without using the user's preferences.
static NSMutableDictionary *dataStore;
@interface ActivityDefaults : NSUserDefaults
@end
@implementation ActivityDefaults
- (id)objectForKey:(NSString *)key {return dataStore[key];}
- (void)setObject:(id)obj forKey:(NSString *)key {dataStore[key]=obj;}
- (NSInteger)integerForKey:(NSString *)key {return [dataStore[key] integerValue];}
- (void)setInteger:(NSInteger)n forKey:(NSString *)key {dataStore[key]=@(n);}
- (double)doubleForKey:(NSString *)key {return [dataStore[key] doubleValue];}
- (void)setDouble:(double)n forKey:(NSString *)key {dataStore[key]=@(n);}
- (BOOL)boolForKey:(NSString *)key {return [dataStore[key] boolValue];}
- (NSArray *)arrayForKey:(NSString *)key {return dataStore[key];}
@end
@interface NSUserDefaults (ActivityOnly)
+ (NSUserDefaults *)activityDefaults;
@end
@implementation NSUserDefaults (ActivityOnly)
+ (NSUserDefaults *)activityDefaults {
    static ActivityDefaults *store;
    if (!store) store=[ActivityDefaults new];
    return store;
}
@end
#define standardUserDefaults activityDefaults
#include "../delivery.m"

static char *result;
static const char *reply(NSString *s) {
    free(result);
    return result=strdup(s.UTF8String);
}

const char *activityMeeting(int warning, int rename) {
    @autoreleasepool {
        dataStore=[@{@"saveHistory":@YES} mutableCopy];
        resetMeeting();
        meetingBusy=YES;
        shortcutCount=0;
        meetingNote=[NSTextField new];
        meeting_update(1,"Recording");
        if (warning==1) remoteStatus(@"Mac audio stopped. Recording the microphone only.");
        finishMeeting();
        if (warning==2) meeting_update(4,"Audio interrupted. Check transcript for gaps.");
        meeting_update(3,"{\"summary\":\"Decisions\",\"turns\":[{\"start_ms\":61000,\"speaker\":1,\"text\":\"Done.\"},{\"start_ms\":62000,\"speaker\":null,\"text\":\"Fine.\"}],\"seconds\":63}");
        if (rename) speakerNames[@1]=@"Sam";
        if (rename<0) return reply(meetingNote.stringValue);
        return reply([NSString stringWithFormat:@"%@|%@",fullNotes(),[dataStore[@"history"] firstObject][@"text"]]);
    }
}

int activityTotals(int save, int raw) {
    @autoreleasepool {
        dataStore=[@{@"saveHistory":@(save),@"saveRaw":@(raw)} mutableCopy];
        recordActivity(prefs(),@"Blue sky.",2,@"blue",0.25,0.5);
        saveTranscript(prefs(),@"Meeting",nil,@"",60,-1,0,YES);
        NSArray *history=dataStore[@"history"];
        if ([prefs() integerForKey:@"count"]!=1 || [prefs() integerForKey:@"timedCount"]!=1 ||
            [prefs() integerForKey:@"words"]!=2 || [prefs() doubleForKey:@"seconds"]!=2 ||
            [prefs() doubleForKey:@"decodeTotal"]!=0.25 || [prefs() doubleForKey:@"cleanupTotal"]!=0.5) return -1;
        return history.count + ([history.lastObject[@"raw"] isEqual:@"blue"] ? 1 : 0);
    }
}

bool activityNavigate(int section) {
    @autoreleasepool {
        for (int i=0;i<SectionCount;i++) {
            if (!pages[i]) pages[i]=[NSView new];
            if (!navigation[i]) navigation[i]=[VoxaButton new];
        }
        showPage(section);
        for (int i=0;i<SectionCount;i++)
            if (pages[i].hidden!=(i!=section) || (((VoxaButton *)navigation[i]).fill==Selected)!=(i==section)) return false;
        return true;
    }
}
bool activityImportStatus(int cancel) {
    @autoreleasepool {
        statusLabel=[NSTextField new];
        importBusy=YES;
        atomic_store(&cancelImport,false);
        if (cancel) [[VoxaController new] transcribeFile:nil];
        updateStatus();
        BOOL ok=[statusLabel.stringValue containsString:cancel ? @"Cancelling" : @"Transcribing"];
        statusLabel=nil;
        importBusy=NO;
        atomic_store(&cancelImport,false);
        return ok;
    }
}

bool activitySearch(int raw, const char *query) {
    @autoreleasepool {
        dataStore=[@{@"saveHistory":@YES,@"saveRaw":@(raw)} mutableCopy];
        recordActivity(prefs(),@"Blue sky.",2,@"clouds",0.25,0.5);
        return matchesHistory([dataStore[@"history"] firstObject],@(query));
    }
}
