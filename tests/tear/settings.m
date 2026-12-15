#import <Cocoa/Cocoa.h>

// Read only this trial's settings, even if the application has saved preferences.
@interface SettingsTrial : NSObject
@property(nonatomic, strong) NSDictionary *values;
@end
static SettingsTrial *trial;
@implementation SettingsTrial
- (id)objectForKey:(NSString *)key { return self.values[key]; }
- (NSInteger)integerForKey:(NSString *)key { return [self.values[key] integerValue]; }
- (NSString *)stringForKey:(NSString *)key { return self.values[key]; }
- (NSDictionary *)dictionaryForKey:(NSString *)key { return self.values[key]; }
- (BOOL)boolForKey:(NSString *)key { return [self.values[key] boolValue]; }
@end
@interface NSUserDefaults (SettingsTrial)
+ (instancetype)tearDefaults;
@end
@implementation NSUserDefaults (SettingsTrial)
+ (instancetype)tearDefaults { return (NSUserDefaults *)trial; }
@end
#define standardUserDefaults tearDefaults
#include "../delivery.m"

const char *tearSettings(const char *operation,const char *json) {
    static char *result;
    @autoreleasepool {
        free(result);
        trial=[SettingsTrial new];
        trial.values=[NSJSONSerialization JSONObjectWithData:[@(json) dataUsingEncoding:NSUTF8StringEncoding] options:0 error:NULL];
        if (!strcmp(operation,"language")) {
            result=speech_language();
        } else if (!strcmp(operation,"mode")) {
            id mode=outputChoice(prefs(),@"editor",@"example.org");
            result=strdup(@(baseMode(prefs(),mode)).stringValue.UTF8String);
        } else {
            result=strdup(completeOutput(@"blue sky",ProfessionalMode,trial.values).UTF8String);
        }
        trial=nil;
        return result;
    }
}
