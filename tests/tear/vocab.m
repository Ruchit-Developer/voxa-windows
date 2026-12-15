#include "../delivery.m"

// Each action supplies a complete synthetic visible field and caret.
const char *tearVocabulary(const char *text, int caret, const char *policy) {
    static char *result;
    @autoreleasepool {
        NSString *mode=@(policy);
        [prefs() registerDefaults:@{@"screenTerms":@(![mode isEqual:@"off"]),
            @"copyOnly":@([mode isEqual:@"copy"])}];
        editor=@(text);
        selected=CFSTR("");
        offset=caret;
        secure=[mode isEqual:@"secure"];
        remember();
        sessionMode=[mode isEqual:@"clean"] ? CleanMode : DeveloperMode;
        reads=0;
        NSArray *terms=visibleVocabulary();
        free(result);
        result=strdup([NSString stringWithFormat:@"%d:%@",reads,[terms componentsJoinedByString:@" "]].UTF8String);
        secure=false;
        return result;
    }
}
