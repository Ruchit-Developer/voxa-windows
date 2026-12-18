// Exercise the production delivery policy with fake focus and no system events.
#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#include <assert.h>

static bool trusted = true, secure, held, secureInput;
static CFStringRef focusedField = CFSTR("body"), focusedWindow = CFSTR("draft");
static pid_t frontPid = 123456;
static NSString *bundle = @"com.apple.TextEdit";
static CFStringRef selected;
static CFIndex offset;
static NSString *editor,*browserDocument;
static int reads;
static AXError readParameterized(AXUIElementRef element, CFStringRef name, CFTypeRef parameter, CFTypeRef *value) {
    CFRange r;
    *value=NULL;
    if (!editor || !CFEqual(name,kAXStringForRangeParameterizedAttribute) ||
        !AXValueGetValue(parameter,kAXValueCFRangeType,&r) || r.location<0 || r.length<0 ||
        r.location+r.length>editor.length) return kAXErrorNoValue;
    reads++;
    *value=CFBridgingRetain([editor substringWithRange:NSMakeRange(r.location,r.length)]);
    return kAXErrorSuccess;
}
static AXError readAttribute(AXUIElementRef element, CFStringRef name, CFTypeRef *value) {
    if (browserDocument && CFEqual(name,kAXDocumentAttribute)) {
        *value=CFBridgingRetain(browserDocument);
        return kAXErrorSuccess;
    }
    if (editor && CFEqual(name,kAXNumberOfCharactersAttribute)) {
        *value=CFBridgingRetain(@(editor.length));
        return kAXErrorSuccess;
    }
    if (editor && CFEqual(name,kAXVisibleCharacterRangeAttribute)) {
        CFRange r=CFRangeMake(0,editor.length);
        *value=AXValueCreate(kAXValueCFRangeType,&r);
        return kAXErrorSuccess;
    }
    if (selected && CFEqual(name,kAXSelectedTextRangeAttribute)) {
        CFRange range = CFRangeMake(offset,CFStringGetLength(selected));
        *value = AXValueCreate(kAXValueCFRangeType,&range);
        return kAXErrorSuccess;
    }
    CFStringRef v = CFEqual(name,kAXSelectedTextAttribute) ? selected : CFEqual(name,kAXFocusedUIElementAttribute) ? focusedField :
        CFEqual(name,kAXFocusedWindowAttribute) ? focusedWindow :
        secure ? kAXSecureTextFieldSubrole : NULL;
    *value = v ? CFRetain(v) : NULL;
    return v ? kAXErrorSuccess : kAXErrorNoValue;
}
@interface FakeWorkspace : NSWorkspace
+ (instancetype)sharedWorkspace;
- (NSRunningApplication *)frontmostApplication;
- (pid_t)processIdentifier;
@end
@implementation FakeWorkspace
+ (instancetype)sharedWorkspace { return [self new]; }
- (NSRunningApplication *)frontmostApplication { return (NSRunningApplication *)self; }
- (pid_t)processIdentifier { return frontPid; }
- (NSString *)bundleIdentifier { return bundle; }
@end

#define NSWorkspace FakeWorkspace
#define AXIsProcessTrusted() trusted
#define AXUIElementCopyAttributeValue readAttribute
#define AXUIElementCopyParameterizedAttributeValue readParameterized
#define AXUIElementSetAttributeValue(a,b,c) abort()
#define AXUIElementIsAttributeSettable(a,b,c) (*(c)=true,kAXErrorSuccess)
#define IsSecureEventInputEnabled() secureInput
#define CGEventSourceFlagsState(a) (held ? kCGEventFlagMaskShift : 0)
// In-memory pasteboard and event sink. No system clipboard or keyboard output.
@interface FakeBoard : NSObject
@property NSInteger changeCount;
@property BOOL failWrite, unsupported, copyDuringRestore;
@property NSPasteboardContentsOptions options;
@property(copy) NSString *value;
@property(copy) NSArray *items;
@end
@implementation FakeBoard
- (NSArray *)pasteboardItems { return self.items ?: @[]; }
- (NSInteger)clearContents { return [self prepareForNewContentsWithOptions:0]; }
- (NSInteger)prepareForNewContentsWithOptions:(NSPasteboardContentsOptions)options {
    self.options=options;
    self.value=nil;
    self.items=nil;
    NSInteger token = ++self.changeCount;
    if (self.copyDuringRestore) {
        self.copyDuringRestore = NO;
        self.value = @"intervening copy";
        self.changeCount++;
    }
    return token;
}
- (BOOL)writeObjects:(NSArray *)items {
    if (self.failWrite || self.unsupported) { self.unsupported=NO; return NO; }
    self.items=items;
    return YES;
}
- (BOOL)setString:(NSString *)text forType:(NSString *)type {
    assert([type isEqualToString:NSPasteboardTypeString]);
    if (self.failWrite) { self.failWrite=NO; return NO; }
    self.value=text;
    return YES;
}
@end
static FakeBoard *board;
static int events;
static void (^pendingRestore)(void);
// The adapter tests inspect actual unsent Quartz flags and key codes.
static bool copyBeforePost;
bool voxa_post_paste(void *context, bool (*check)(void *)) {
    if (copyBeforePost) {
        [board clearContents];
        board.value=@"new copy";
    }
    if (!check(context)) return false;
    assert((board.items.count==1 || board.value.length) && board.options==NSPasteboardContentsCurrentHostOnly);
    events+=2;
    return true;
}
static int64_t simulatedTime, restoreAt;
#define dispatch_time(start,delay) (simulatedTime+(delay))
#define dispatch_after(when,queue,block) (restoreAt=(when), pendingRestore = (block))
#define generalPasteboard fakeBoard
@interface NSPasteboard (Guard)
+ (instancetype)fakeBoard;
@end
@implementation NSPasteboard (Guard)
+ (instancetype)fakeBoard { assert(board); return (NSPasteboard *)board; }
@end
#include "../src/mac.m"
static int shortcuts[8], shortcutCount;
void voxa_event(int code) {
    assert(shortcutCount < 8);
    shortcuts[shortcutCount++] = code;
}
static void simulateKey(UInt32 id, UInt32 kind) {
    EventRef event;
    EventHotKeyID key = {'Voxa', id};
    assert(!CreateEvent(NULL,kEventClassKeyboard,kind,0,0,&event));
    assert(!SetEventParameter(event,kEventParamDirectObject,typeEventHotKeyID,sizeof(key),&key));
    assert(keyEvent(NULL,event,NULL) == noErr);
    ReleaseEvent(event);
}
static void shortcutTests(void) {
    simulateKey(13,kEventHotKeyPressed);
    simulateKey(13,kEventHotKeyPressed);
    simulateKey(13,kEventHotKeyReleased);
    assert(shortcutCount == 1 && shortcuts[0] == 13);
    simulateKey(13,kEventHotKeyPressed);
    simulateKey(13,kEventHotKeyReleased);
    assert(shortcutCount == 2 && shortcuts[1] == 13);
    shortcutCount = 0;
    FnHold hold = { .phase = FnBlocked };
    CGEventFlags fn = kCGEventFlagMaskSecondaryFn;
    sampleFn(&hold,fn,0,0);       // Already held at launch.
    sampleFn(&hold,fn,0,1);
    sampleFn(&hold,0,0,2);
    sampleFn(&hold,fn,0,3);       // Quick tap.
    sampleFn(&hold,0,0,3.09);
    sampleFn(&hold,fn|kCGEventFlagMaskControl,0,4);
    sampleFn(&hold,fn,0,5);       // Modifier released before Fn.
    sampleFn(&hold,0,0,6);
    sampleFn(&hold,fn,0,7);
    sampleFn(&hold,fn,1,7.08);    // Fn + another key before threshold.
    sampleFn(&hold,fn,1,8);
    sampleFn(&hold,0,1,9);
    assert(!shortcutCount);
    sampleFn(&hold,fn,1,10);
    sampleFn(&hold,fn,1,10.11);
    assert(!shortcutCount);
    sampleFn(&hold,fn,1,10.13);
    sampleFn(&hold,fn,1,11);
    sampleFn(&hold,0,1,12);
    sampleFn(&hold,0,1,13);
    assert(shortcutCount == 2 && shortcuts[0] == 1 && shortcuts[1] == 2);
    sampleFn(&hold,fn,1,14);
    sampleFn(&hold,fn,1,15);
    sampleFn(&hold,fn,2,16);      // A chord during recording cancels once.
    sampleFn(&hold,fn,2,17);
    sampleFn(&hold,0,2,18);
    assert(shortcutCount == 4 && shortcuts[2] == 1 && shortcuts[3] == 18);
    shortcutCount=0;
    gesture=1;
    sampleFn(&hold,fn,2,17);
    sampleFn(&hold,0,2,17.08);
    assert(shortcutCount==1 && shortcuts[0]==13);
    gesture=2;
    sampleFn(&hold,fn,2,18);
    sampleFn(&hold,0,2,18.06);
    assert(shortcutCount==1);
    sampleFn(&hold,fn,2,18.19);
    sampleFn(&hold,0,2,18.26);
    assert(shortcutCount==2 && shortcuts[1]==13);
    tapGesture(19);
    tapGesture(20);
    assert(shortcutCount==2);
    tapGesture(21);
    tapGesture(21.381);
    assert(shortcutCount==2);
    tapGesture(25);
    tapGesture(25.38);
    assert(shortcutCount==3 && shortcuts[2]==13);
    tapGesture(100.002);
    tapGesture(100.382);
    assert(shortcutCount==4 && shortcuts[3]==13);
    shortcutCount=0;
    gesture=0;
    simulateKey(19,kEventHotKeyPressed);
    simulateKey(19,kEventHotKeyPressed);
    simulateKey(19,kEventHotKeyReleased);
    assert(shortcutCount==2 && shortcuts[0]==1 && shortcuts[1]==2);
    shortcutCount=0;
    simulateKey(4,kEventHotKeyPressed);
    simulateKey(4,kEventHotKeyPressed);
    assert(shortcutCount==1 && shortcuts[0]==4);
    simulateKey(4,kEventHotKeyReleased);
    simulateKey(4,kEventHotKeyPressed);
    simulateKey(4,kEventHotKeyReleased);
    assert(shortcutCount==2 && shortcuts[1]==4);
    assert(validBindings(defaultsForKeys()));
    assert(!validBindings((@[@NO,@1,@3])));
    assert(!validBindings((@[@0,@YES,@3])));
    assert(!validBindings((@[@0,@1,@1.5])));
    assert(!validBindings((@[@0,@1,@3.5])));
    assert(!validBindings((@[@0,@1,@1])));
    assert(!validBindings((@[@3,@0,@2])));
    puts("Shortcut checks passed");
}
static int routed;
void voxa_audio(void *sink,const int16_t *pcm,size_t count) { routed++; }

static void recordingTests(void) {
    int16_t samples[]={-140,327,12};
    AudioTimeStamp time={.mHostTime=10,.mFlags=kAudioTimeStampHostTimeValid};
    routeAudio(samples,3,&time);
    assert(!routed);
    testingMic=YES;
    routeAudio(samples,3,&time);
    assert(!routed && testFrames==1 && testPeak==327);
    testingMic=NO;
    activeSink=&routed;
    float remote[]={0.5,-1.0,1.0};
    appendRemote(audioGeneration,remote,3);
    int16_t local[]={1,-2000,1000},mixed[3];
    mixRemote(local,mixed,3);
    assert(mixed[0]==16384 && mixed[1]==INT16_MIN && mixed[2]==INT16_MAX && !remoteCount);
    NSUInteger last=audioGeneration;
    resetRemote();
    appendRemote(last,remote,3);
    assert(!remoteCount);
    puts("Meeting audio mixing and session isolation passed");
    resumeAt=20;
    routeAudio(samples,3,&time);
    assert(!routed);
    time.mHostTime=21;
    routeAudio(samples,3,&time);
    assert(routed==1);
    activeSink=NULL;
    routeAudio(samples,3,&time);
    assert(routed==1);
    assert([spacedText(@"word",@"a",@"b") isEqual:@" word "]);
    assert([spacedText(@"word.",@" ",@"b") isEqual:@"word. "]);
    assert([spacedText(@"word",@".",@",") isEqual:@" word"]);
    assert([spacedText(@"word",@"(",@")") isEqual:@"word"]);
    assert([spacedText(@"\"hello\"",@"y",@"a") isEqual:@" \"hello\" "]);
    assert([spacedText(@"“hello”",@" ",@",") isEqual:@"“hello”"]);
    puts("Capture routing and spacing checks passed");
}

static void advancedTests(void) {
    assert([editSelection(@"replace .NET with Rust",@"Use .NET and NET") isEqual:@"Use Rust and NET"]);
    assert([editSelection(@"replace config with .env",@"Open config") isEqual:@"Open .env"]);
    assert([editSelection(@"insert urgent before request",@"My request") isEqual:@"My urgent request"]);
    assert([editSelection(@"insert today after call",@"Please call me") isEqual:@"Please call today me"]);
    assert([editSelection(@"remove word really",@"I really like it") isEqual:@"I like it"]);
    assert([editSelection(@"bullet list",@"tea, milk") isEqual:@"• tea\n• milk"]);
    assert([editSelection(@"numbered list",@"tea\nmilk") isEqual:@"1. tea\n2. milk"]);
    assert([editSelection(@"remove bullets",@"• tea\n2. milk") isEqual:@"tea\nmilk"]);
    assert([editSelection(@"camel case",@"payment status code") isEqual:@"paymentStatusCode"]);
    assert([editSelection(@"camel case",@"firstName") isEqual:@"firstName"]);
    assert([editSelection(@"snake case",@"firstName") isEqual:@"first_name"]);
    assert([editSelection(@"snake case",@"payment status code") isEqual:@"payment_status_code"]);
    assert([editSelection(@"wrap in quotes",@"ship") isEqual:@"“ship”"]);
    assert([editSelection(@"fix punctuation",@"are you coming") isEqual:@"Are you coming?"]);
    assert([fitSentence(@"The first one.",@"Please send ",@" to Maya.") isEqual:@"the first one"]);
    assert([fitSentence(@"We left.",@"Hello. ",@"") isEqual:@"We left."]);
    assert([fitSentence(@"It works.",@"Hi. ",@".") isEqual:@"It works"]);
    assert([fitSentence(@"The plan.",@"Title\r\n  ",@"") isEqual:@"The plan."]);
    assert([fitSentence(@"In the U.S.",@"",@".") isEqual:@"In the U.S"]);
    assert([fitSentence(@"In the U.S.",@"",@",") isEqual:@"In the U.S."]);
    assert([fitSentence(@"We left.",@"",@" Élodie stayed.") isEqual:@"We left."]);
    NSArray *names=technicalTerms(@"useState user_id normal words OpenAPI some@example.com apiToken");
    assert([names containsObject:@"useState"] && [names containsObject:@"user_id"] && ![names containsObject:@"normal"]);
    assert([spellingChange(@"Ask Sarah today.",@"Ask Sara today.") isEqual:(@[@"Sarah",@"Sara"])]);
    assert(spellingChange(@"Sarah called.",@"Sara called."));
    assert(spellingChange(@"Ask Sarah",@"Ask Sara"));
    assert(spellingChange(@"Sarah",@"Sara"));
    assert(!spellingChange(@"Email Sarah+news@example.org today.",@"Email Sara+news@example.org today."));
    assert(!spellingChange(@"Send to team+Sarah@example.org",@"Send to team+Sara@example.org"));
    assert(spellingChange(@"Ask Sarah at team@example.org",@"Ask Sara at team@example.org"));
    assert(!spellingChange(@"Ask Sarah now.",@"Ask Sara later."));
    assert(!spellingChange(@"Ask Sarah.",@"Ask James."));
    assert(!spellingChange(@"Send 235.",@"Send 236."));
    assert(!spellingChange(@"foo@example.org",@"foo@examples.org"));
    assert(!spellingChange(@"Ask Sarah.",@"Ask Sarah. new words"));
    [prefs() registerDefaults:@{@"autoLearn":@YES,@"nearbyText":@YES,@"screenTerms":@YES,
        @"snippets":@"my snippet => The first one."}];
    editor=@"Please send  to Maya.";
    selected=CFSTR("");
    offset=12;
    remember();
    sessionMode=CleanMode;
    assert([contextualText(@"The first one.") isEqual:@"the first one"]);
    int stage;
    char *snippet=prepare_text("my snippet","en",&stage);
    assert(stage==Expanded && !strcmp(snippet,"The first one."));
    secure=true; // Skip activity writes while exercising completion.
    free(finish_text(snippet,1,true,"my snippet",0,0,false));
    secure=false;
    free(snippet);
    remember(); // Start a new recording and cancel before completion.
    free(prepare_text("regular speech","en",&stage));
    remember(); // Replay still uses the completed snippet.
    assert(lastWasSnippet);
    secure=true;
    free(finish_text("regular speech",1,false,"regular speech",0,0,false));
    secure=false;
    assert(!lastWasSnippet);
    sessionMode=DeveloperMode;
    editor=@"Use useState here.";
    assert([visibleVocabulary() containsObject:@"useState"]);
    secure=true;
    int prior=reads;
    assert(!visibleVocabulary().count && reads==prior);
    secure=false;
    followPaste(editor,0,editor.length);
    [correctionWatch fire];
    assert(correctionWatch && reads==prior+1);
    frontPid++;
    [correctionWatch fire];
    assert(!correctionWatch && reads==prior+1);
    frontPid--;
    editor=nil;
    selected=NULL;
    offset=0;
    [prefs() registerDefaults:@{@"autoLearn":@NO,@"nearbyText":@NO,@"screenTerms":@NO,@"snippets":@""}];
    remember();
    puts("Advanced edits and context checks passed");
}
static void intelligenceTests(NSUserDefaults *store) {
    advancedTests();
    assert([finalPunctuation(@"how are you",CleanMode) isEqual:@"How are you?"]);
    assert([finalPunctuation(cleanSpeech(@"add .5 liters ."),CleanMode) isEqual:@"Add .5 liters."]);
    assert([finalPunctuation(cleanSpeech(@"add ,5 liters !"),CleanMode) isEqual:@"Add ,5 liters!"]);
    assert([finalPunctuation(@"what time is it.",CleanMode) isEqual:@"What time is it?"]);
    assert([finalPunctuation(@"yes i can do that",CleanMode) isEqual:@"Yes, I can do that."]);
    assert([finalPunctuation(@"i wonder where it is",CleanMode) isEqual:@"I wonder where it is."]);
    assert([finalPunctuation(@"okay! can you check this",CleanMode) isEqual:@"Okay! Can you check this?"]);
    assert([finalPunctuation(@"Really?!",CleanMode) isEqual:@"Really?!"]);
    assert([finalPunctuation(@"git status",DeveloperMode) isEqual:@"git status"]);
    assert([finalPunctuation(@"useState",CleanMode) isEqual:@"useState"]);
    assert([finalPunctuation(@"https://voxa.test/foo",CleanMode) isEqual:@"https://voxa.test/foo"]);
    assert([finalPunctuation(@"first line\nsecond line",CleanMode) isEqual:@"first line\nsecond line"]);
    assert([finalPunctuation(@"how are you",LiteralMode) isEqual:@"how are you"]);
    assert([cleanSpeech(@"Um, uh, send it, erm, today.") isEqual:@"send it today."]);
    assert([cleanSpeech(@"Um. Hello.") isEqual:@"Hello."]);
    assert([cleanSpeech(@"Um, uh.") isEqual:@""]);
    assert([cleanSpeech(@"I like summer, you know.") isEqual:@"I like summer, you know."]);
    assert([cleanSpeech(@"What I mean is clear.") isEqual:@"What I mean is clear."]);
    assert([cleanSpeech(@"Meet Monday, I mean Tuesday.") isEqual:@"Meet Tuesday."]);
    assert([cleanSpeech(@"Meet Monday no I mean Friday") isEqual:@"Meet Friday"]);
    assert([cleanSpeech(@"Send 12.75, make that .5 liters") isEqual:@"Send .5 liters"]);
    assert([cleanSpeech(@"Send .5 no I mean 3 liters") isEqual:@"Send 3 liters"]);
    assert([cleanSpeech(@"Send it, scratch that, save it, scratch that, call Jo.") isEqual:@"call Jo."]);
    assert([cleanSpeech(@"Send it, scratch that, save it.") isEqual:@"save it."]);
    assert([cleanSpeech(@"First, buy tea. Second, call Ana. Third, rest.") isEqual:@"1. buy tea\n2. call Ana\n3. rest."]);
    assert([cleanSpeech(@"Bullet point apples next item pears") isEqual:@"• apples\n• pears"]);
    assert([cleanSpeech(@"First time here.") isEqual:@"First time here."]);
    assert([cleanSpeech(@"First buy a second home second move in") isEqual:@"1. buy a second home\n2. move in"]);
    assert([cleanSpeech(@"First .5 liters second .25 liters") isEqual:@"1. .5 liters\n2. .25 liters"]);
    assert([cleanSpeech(@"Bullet point .5 liters next item ,25 liters") isEqual:@"• .5 liters\n• ,25 liters"]);
    [store setInteger:LiteralMode forKey:@"defaultMode"];
    [store setObject:@{@"editor":@(DeveloperMode)} forKey:@"appModes"];
    assert(baseMode(store,outputChoice(store,@"other",nil))==LiteralMode && baseMode(store,outputChoice(store,@"editor",nil))==DeveloperMode);
    assert(learnSpelling(store,@"Sarah as S A R A"));
    assert(!learnSpelling(store,@"Sarah as "));
    assert([rewrite(@"Sarah uses git hub and type script.",combinedRules(store,DeveloperMode),nil)
        isEqual:@"Sara uses GitHub and TypeScript."]);
    [store setObject:@"sarah => Sara H\ngit hub => type script" forKey:@"dictionary"];
    assert([rewrite(@"Sarah uses git hub.",combinedRules(store,DeveloperMode),nil)
        isEqual:@"Sara H uses type script."]);
    [store setObject:@"straße => manual" forKey:@"dictionary"];
    assert(learnSpelling(store,@"STRASSE as learned"));
    assert([rewrite(@"STRASSE and Straße",combinedRules(store,CleanMode),nil)
        isEqual:@"manual and manual"]);
    [prefs() registerDefaults:@{@"voiceCommands":@YES}];
    selected=CFSTR("Monday");
    remember();
    int stage;
    char *result=prepare_text("Voxa, replace Monday with Friday.","en",&stage);
    assert(stage==SelectionEdit && !strcmp(result,"Friday") && sameSelection());
    free(result);
    offset++;
    assert(!sameSelection());
    offset--;
    selected=CFSTR("Sunday");
    assert(!sameSelection());
    end_edit();
    remember();
    offset++;
    assert(!prepare_text("Voxa uppercase","en",&stage) && stage==NoSelection);
    offset--;
    secure=true;
    assert(!prepare_text("Voxa uppercase","en",&stage) && stage==NoSelection);
    assert(!prepare_text("Voxa learn Sarah as Sara","en",&stage) && stage==InvalidCommand);
    secure=false;
    selected=NULL;
    assert(!prepare_text("Voxa uppercase","en",&stage) && stage==NoSelection);
    assert(!prepare_text("Um.","en",&stage) && stage==Empty);
    result=prepare_text("how are you","en",&stage);
    assert(stage==Tag && !strcmp(result,"how are you"));
    free(result);
    sessionMode=DeveloperMode;
    result=prepare_text("git status","en",&stage);
    assert(stage==ApplyRules && !strcmp(result,"git status"));
    free(result);
    sessionMode=LiteralMode;
    result=prepare_text("Um, Voxa uppercase.","en",&stage);
    assert(stage==ApplyRules && !strcmp(result,"Um, Voxa uppercase."));
    free(result);
    puts("Intelligent dictation checks passed");
}

static NSArray *speechTerms(NSString *dictionary, NSString *learned) {
    [prefs() registerDefaults:@{@"dictionary":dictionary,@"learned":learned}];
    char *value=speech_vocabulary();
    NSString *text=[NSString stringWithUTF8String:value];
    free(value);
    return [text componentsSeparatedByString:@"\n"];
}

static void vocabularyTests(void) {
    NSString *max64=[@"" stringByPaddingToLength:64 withString:@"a" startingAtIndex:0];
    NSString *over65=[max64 stringByAppendingString:@"b"];
    NSMutableString *emoji32=[NSMutableString string];
    NSMutableString *emoji33=[NSMutableString string];
    for (int i=0;i<32;i++) [emoji32 appendString:@"😀"];
    for (int i=0;i<33;i++) [emoji33 appendString:@"😀"];
    assert(max64.length==64 && over65.length==65 && emoji32.length==64 && emoji33.length==66);
    NSArray *terms=speechTerms([NSString stringWithFormat:
        @"a => %@\nb => %@\nc => %@\nd => %@\ne => Bad\tTerm\nf => Keep",
        max64,over65,emoji32,emoji33],@"");
    assert(terms.count==3 && [terms containsObject:max64] && [terms containsObject:emoji32] &&
        [terms containsObject:@"Keep"] && ![terms containsObject:over65] &&
        ![terms containsObject:emoji33] && ![terms containsObject:@"Bad\tTerm"]);

    terms=speechTerms(@"a => Shared\nbb => Shared\nccc => FromDict",
        @"d => Learned\nee => Shared\nfff => Learned");
    assert(([terms isEqualToArray:@[@"FromDict",@"Shared",@"Learned"]]));

    NSMutableString *many=[NSMutableString string];
    for (int i=0;i<70;i++) [many appendFormat:@"sample%02d => Term %02d\n",i,i];
    terms=speechTerms(many,@"extra => Learned overflow");
    assert(terms.count==64 && [NSSet setWithArray:terms].count==64 &&
        ![terms containsObject:@"Learned overflow"]);
    for (NSString *term in terms) assert([term hasPrefix:@"Term "]);

    NSMutableString *filled=[NSMutableString string];
    for (int i=0;i<63;i++) [filled appendFormat:@"entry%02d => Valid %02d\n",i,i];
    [filled appendString:@"bad => Control\tTerm\n"];
    terms=speechTerms(filled,@"fill => Learned term");
    assert(terms.count==64 && [terms containsObject:@"Learned term"] &&
        ![terms containsObject:@"Control\tTerm"]);
    [prefs() registerDefaults:@{@"dictionary":@"",@"learned":@""}];
    puts("Vocabulary limits, filtering and deduplication checks passed");
}

static void workflowOrderTests(void) {
    assert([orderedSteps(@{}) isEqualToArray:defaultSteps()]);
    assert(([orderedSteps(@{@"steps":@[@"rules",@"unknown",@"rules",@"template"]})
        isEqualToArray:@[@"rules",@"template",@"apple",@"dictionary",@"style",@"typescript"]]));
    NSDictionary *off=@{@"scriptEnabled":@NO};
    assert(!stepEnabled(off,@"typescript") && stepEnabled(off,@"rules"));
    NSDictionary *blocked=@{@"scriptEnabled":@YES,@"disabledSteps":@[@"typescript",@"style"]};
    assert(!stepEnabled(blocked,@"typescript") && !stepEnabled(blocked,@"style") &&
        stepEnabled(blocked,@"rules"));
    assert(stepEnabled(@{@"scriptEnabled":@YES},@"typescript"));

    NSArray *mute=@[@"apple",@"dictionary",@"style",@"typescript"];
    NSDictionary *rulesFirst=@{@"base":@(CleanMode),@"steps":@[@"rules",@"template"],
        @"disabledSteps":mute,@"format":@"blue {text}",@"rules":@"blue => green"};
    assert([completeOutput(@"blue sky",CleanMode,rulesFirst) isEqual:@"blue green sky"]);
    NSDictionary *templateFirst=@{@"base":@(CleanMode),@"steps":@[@"template",@"rules"],
        @"disabledSteps":mute,@"format":@"blue {text}",@"rules":@"blue => green"};
    assert([completeOutput(@"blue sky",CleanMode,templateFirst) isEqual:@"green green sky"]);
    NSDictionary *rulesOff=@{@"base":@(CleanMode),@"steps":@[@"rules",@"template"],
        @"disabledSteps":@[@"rules",@"apple",@"dictionary",@"style",@"typescript"],
        @"format":@"Tag: {text}",@"rules":@"blue => green"};
    assert([completeOutput(@"blue sky",CleanMode,rulesOff) isEqual:@"Tag: blue sky"]);
    NSDictionary *templateOff=@{@"base":@(CleanMode),@"steps":@[@"rules",@"template"],
        @"disabledSteps":@[@"template",@"apple",@"dictionary",@"style",@"typescript"],
        @"format":@"Tag: {text}",@"rules":@"blue => green"};
    assert([completeOutput(@"blue sky",CleanMode,templateOff) isEqual:@"green sky"]);
    NSDictionary *twice=@{@"base":@(CleanMode),@"steps":@[@"rules",@"rules"],
        @"disabledSteps":@[@"apple",@"dictionary",@"style",@"template",@"typescript"],
        @"rules":@"sky => blue sky"};
    assert([completeOutput(@"sky",CleanMode,twice) isEqual:@"blue sky"]);

    NSDictionary *scriptOff=@{@"base":@(CleanMode),@"steps":@[@"typescript"],
        @"disabledSteps":@[@"apple",@"dictionary",@"rules",@"style",@"template"],
        @"scriptEnabled":@NO,@"script":@"function transform(text: string): string { return text }"};
    NSData *json=[NSJSONSerialization dataWithJSONObject:scriptOff options:0 error:nil];
    NSString *source=[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    int report=0;
    char *out=run_workflow("sky",source.UTF8String,false,&report);
    assert(out && !strcmp(out,"sky") && report==WorkflowDone);
    free(out);
    puts("Workflow order, toggle and script-gating checks passed");
}

static void preferencesTests(void) {
    NSInteger line = 0;
    NSArray *rules = parseRules(@"Voxa\nvoice => sound\nvoice app => Voxa\nsound => $1\nc++ => C++",YES,&line);
    assert([rewrite(@"VOXA, voice app, voice, sound, voicemail, c++.",rules,nil)
        isEqual:@"Voxa, Voxa, sound, $1, voicemail, C++."]);
    NSArray *snippets = parseRules(@"my sign off => Best,\\nSam",NO,&line);
    assert([rewrite(@"My sign off.",rules,snippets) isEqual:@"Best,\nSam"]);
    assert([rewrite(@"Use my sign off.",rules,snippets) isEqual:@"Use my sign off."]);
    assert([rewrite(@"STRASSE Straße",parseRules(@"straße => road",YES,&line),nil) isEqual:@"road road"]);
    NSArray *dotted = parseRules(@".NET => dotnet\nNET => network\nsign off! => Cheers",NO,&line);
    assert([expandSnippet(@".NET.",dotted) isEqual:@"dotnet"]);
    assert([expandSnippet(@"sign off!.",dotted) isEqual:@"Cheers"]);
    assert(!expandSnippet(@"!NET.",dotted));
    assert(!parseRules(@"one\nOne => two",YES,&line) && line == 2);
    assert(!parseRules(@"empty => ",NO,&line) && line == 1);
    assert(!parseRules(@"trigger",NO,&line));
    NSString *suite = [@"sh.codework.voxa.tests." stringByAppendingString:NSUUID.UUID.UUIDString];
    NSUserDefaults *store = [[NSUserDefaults alloc] initWithSuiteName:suite];
    recordActivity(store,@"Two words.",2.5,@"two words",0.3,0.1);
    assert(![store arrayForKey:@"history"] && [store integerForKey:@"words"] == 2);
    [store setBool:YES forKey:@"saveHistory"];
    for (int i=0;i<51;i++) recordActivity(store,[NSString stringWithFormat:@"entry %d",i],1,@"raw",0.3,0.1);
    NSArray *history = [store arrayForKey:@"history"];
    assert(history.count==50 && [history[0][@"text"] isEqual:@"entry 50"]);
    assert([history.lastObject[@"text"] isEqual:@"entry 1"]);
    assert([store integerForKey:@"count"]==52 && [store doubleForKey:@"seconds"]==53.5);
    assert(!history[0][@"raw"]);
    assert([store integerForKey:@"timedCount"]==52);
    assert(fabs([store doubleForKey:@"decodeTotal"]-15.6)<0.00001);
    [store setBool:YES forKey:@"saveRaw"];
    [store setInteger:10 forKey:@"historyLimit"];
    saveTranscript(store,@"Cleaned.",@"uh cleaned",@"en",3,0.1,0.05,NO);
    history=[store arrayForKey:@"history"];
    assert(history.count==10 && [history[0][@"raw"] isEqual:@"uh cleaned"]);
    assert([history[0][@"language"] isEqual:@"en"] && [history[0][@"decode"] doubleValue]==0.1);
    [store setInteger:1 forKey:@"historyDays"];
    NSArray *both=@[history[0],@{@"date":[NSDate dateWithTimeIntervalSinceNow:-90000],@"text":@"expired"}];
    assert(retained(store,both).count==1);
    [store setBool:NO forKey:@"saveHistory"];
    saveTranscript(store,@"Ignored",@"ignore",@"en",3,0.1,0,YES);
    assert([[store arrayForKey:@"history"] isEqual:history]);
    int stage;
    sessionMode=ProfessionalMode;
    char *spanish=prepare_text("hola cómo estás","es",&stage);
    assert(stage==ApplyRules && sessionMode==LiteralMode && !strcmp(spanish,"hola cómo estás"));
    free(spanish);
    for (NSArray *example in @[@[@"es",@"cómo estás",@"¿Cómo estás?"],
            @[@"fr",@"bonjour ,mon ami !",@"Bonjour, mon ami !"],
            @[@"de",@"guten Morgen ,Anna",@"Guten Morgen, Anna."],
            @[@"de",@"wie geht es dir",@"Wie geht es dir?"],
            @[@"es",@"dónde estás.",@"¿Dónde estás?"],
            @[@"hi",@"नमस्ते दुनिया.",@"नमस्ते दुनिया।"],
            @[@"xx",@"hello ,world",@"hello ,world"],@[@"es",@"foo@example.com",@"foo@example.com"]]) {
        for (NSInteger mode=CleanMode;mode<=LiteralMode;mode++) {
            sessionMode=mode;
            char *out=prepare_text([example[1] UTF8String],[example[0] UTF8String],&stage);
            assert(stage==ApplyRules && out && !strcmp(out,[example[mode==LiteralMode ? 1 : 2] UTF8String]));
            free(out);
        }
    }
    [prefs() registerDefaults:@{@"dictionary":@"zo cheel => Xochitl\nKubernetes",@"learned":@"cube => Kubernetes"}];
    char *terms=speech_vocabulary();
    assert(strstr(terms,"Xochitl") && strstr(terms,"Kubernetes") && !strstr(terms,"zo cheel"));
    free(terms);
    [prefs() registerDefaults:@{@"dictionary":@"",@"learned":@""}];
    vocabularyTests();
    sessionMode=CleanMode;
    puts("Retention, timing, comparison and multilingual checks passed");
    intelligenceTests(store);
    assert([styledText(@"see you soon.",CasualMode) isEqual:@"See you soon"]);
    assert([styledText(@"can you call",CasualMode) isEqual:@"Can you call?"]);
    assert([styledText(@"Can you send .5 liters.",CasualMode) isEqual:@"Can you send .5 liters?"]);
    assert([styledText(@"Can you send 2.5? I need 3.5.",CasualMode) isEqual:@"Can you send 2.5? I need 3.5"]);
    assert([styledText(@"I wonder if you can send 2.5 liters.",CasualMode) isEqual:@"I wonder if you can send 2.5 liters"]);
    assert([styledText(@"hey, I'm here and I can't stay",ProfessionalMode) isEqual:@"Hello, I am here and I cannot stay."]);
    assert([styledText(@"I’ll email team+thx@example.org and thx for helping",ProfessionalMode)
        isEqual:@"I will email team+thx@example.org and thank you for helping."]);
    assert([styledText(@"hey@example.com won't change",ProfessionalMode) isEqual:@"hey@example.com will not change."]);
    assert([styledText(@"buy milk next item call Jo",NotesMode) isEqual:@"• Buy milk\n• Call Jo"]);
    assert([styledText(@"• Buy milk\n• Call Jo",NotesMode) isEqual:@"• Buy milk\n• Call Jo"]);
    assert([styledText(@"1. Buy milk\n\t2) Tea\n  - Bread",NotesMode) isEqual:@"1. Buy milk\n\t2) Tea\n  - Bread"]);
    assert([styledText(@"Draft a note context: launch",PromptMode) isEqual:@"Draft a note.\nContext: launch."]);
    assert([styledText(@"Give examples of recursion",PromptMode) isEqual:@"Give examples of recursion."]);
    assert([styledText(@"could you draft an email context project launch constraints ten words?",PromptMode)
        isEqual:@"Draft an email.\nContext: project launch.\nConstraints: ten words."]);
    assert([styledText(@"abc@example.org",NotesMode) isEqual:@"abc@example.org"]);
    NSDictionary *flow=@{@"base":@(ProfessionalMode),@"format":@"Update\n{text}",@"rules":@"blue => green"};
    assert([completeOutput(@"blue sky",ProfessionalMode,flow) isEqual:@"Update\nGreen sky."]);
    assert([completeOutput(@"blue sky",LiteralMode,flow) isEqual:@"blue sky"]);
    assert([orderedSteps(flow) isEqual:defaultSteps()]);
    NSDictionary *custom=@{@"base":@(CleanMode),@"steps":@[@"template",@"template",@"unknown",@"rules"],
        @"disabledSteps":@[@"style"],@"format":@"blue {text}",@"rules":@"blue => green"};
    assert(orderedSteps(custom).count==defaultSteps().count);
    assert([completeOutput(@"sky",CleanMode,custom) isEqual:@"green sky"]);
    [prefs() registerDefaults:@{@"workflows":@{@"steps":custom},@"appModes":@{@"editor":@"steps"}}];
    captureChoice(@"editor");
    assert([sessionFlow isEqual:custom]);
    char *preparedStep=prepare_text("sky","en",&stage);
    assert(preparedStep && stage==Tag);
    NSString *snapshot=optionsJSON(sessionMode,sessionFlow,NO);
    NSDictionary *opts=[NSJSONSerialization JSONObjectWithData:[snapshot dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil];
    int report=0;
    char *done=run_workflow(preparedStep,[opts[@"workflow"] UTF8String],false,&report);
    assert(report==WorkflowDone && !strcmp(done,"green sky"));
    free(done); free(preparedStep);
    secure=true;
    free(prepare_text("private text","en",&stage));
    assert(stage==ApplyRules && !sessionFlow);
    secure=false;
    workflowOrderTests();
    [prefs() registerDefaults:@{@"appModes":@{},@"workflows":@{}}];
    assert([webHost(@"https://Docs.Example.com:443/path?secret=x",YES) isEqual:@"docs.example.com"]);
    assert([webHost(@"docs.example.com:443/?next=https://other.example/",YES) isEqual:@"docs.example.com"]);
    assert(!webHost(@"docs.example.com/?next=https://other.example/",NO));
    assert(!webHost(@"file:///Users/test",YES) && !webHost(@"https://user:pass@example.com",YES));
    assert(!webHost(@"*.example.com",YES) && !webHost(@"bad hostname",YES));
    [store setObject:@{@"id":flow} forKey:@"workflows"];
    [store setObject:@{@"docs.example.com":@"id"} forKey:@"siteModes"];
    assert(baseMode(store,outputChoice(store,@"editor",@"docs.example.com"))==ProfessionalMode);
    assert(baseMode(store,outputChoice(store,@"editor",@"sub.docs.example.com"))==DeveloperMode);
    assert(baseMode(store,@"missing")==CleanMode);
    [prefs() registerDefaults:@{@"siteModes":@{@"docs.example.com":@(NotesMode)}}];
    bundle=@"com.apple.Safari";
    browserDocument=@"https://docs.example.com/private";
    remember();
    assert(sessionMode==NotesMode && [sessionHost isEqual:@"docs.example.com"]);
    browserDocument=@"https://other.example.com/";
    assert(paste_text("Sample")==Changed);
    secure=true;
    remember();
    assert(!sessionHost);
    secure=false;
    browserDocument=nil;
    [prefs() registerDefaults:@{@"siteModes":@{}}];
    bundle=@"com.apple.TextEdit";
    remember();
    puts("Personalized output and website checks passed");
    [store removePersistentDomainForName:suite];
    puts("Preferences checks passed");
}

static void prepareCompatibilityProfile(NSString *identifier, bool hasField, bool hasWindow) {
    bundle = identifier;
    frontPid = 424242;
    focusedWindow = hasWindow ? CFSTR("compat-window") : NULL;
    focusedField = hasField ? CFSTR("compat-field") : NULL;
    editor = nil;
    selected = NULL;
    offset = 0;
    browserDocument = nil;
    secure = false;
    secureInput = false;
    held = false;
    trusted = true;
    [prefs() registerDefaults:@{
        @"copyOnly": @NO, @"livePreview": @NO, @"smartSpacing": @YES,
        @"autoLearn": @NO, @"screenTerms": @NO, @"nearbyText": @NO,
        @"snippets": @"", @"dictionary": @"", @"learned": @"",
        @"siteModes": @{}, @"appModes": @{}, @"defaultMode": @0,
        @"voiceCommands": @NO,
    }];
    board = [FakeBoard new];
    NSPasteboardItem *original = [NSPasteboardItem new];
    [original setString:@"Old copy" forType:NSPasteboardTypeString];
    [original setString:@"<b>Old copy</b>" forType:NSPasteboardTypeHTML];
    board.items = @[original];
    events = 0;
    simulatedTime = 0;
    pendingPaste = nil;
    pendingRestore = nil;
    restoring = false;
}

static void expectCompatibilityDelivery(const char *expected) {
    assert(events == 2);
    assert(restoring);
    void (^deadline)(void) = pendingRestore;
    simulatedTime = 10 * NSEC_PER_MSEC;
    assert([[board.items.firstObject stringForType:NSPasteboardTypeString]
        isEqual:[NSString stringWithUTF8String:expected]]);
    assert(restoring && restoreAt == simulatedTime + 150 * NSEC_PER_MSEC);
    void (^restore)(void) = pendingRestore;
    assert(restore);
    restore();
    assert(!restoring && !VoxaPaste.busy);
    deadline();
    pendingRestore = nil;
    assert(!restoring);
    assert(board.options == NSPasteboardContentsCurrentHostOnly);
    assert([[board.items.firstObject stringForType:NSPasteboardTypeString] isEqual:@"Old copy"]);
    assert([[board.items.firstObject stringForType:NSPasteboardTypeHTML] isEqual:@"<b>Old copy</b>"]);
}

static void compatibilityTests(void) {
    const char *single = "The quick brown fox jumps over the lazy dog.";
    const char *multiline = "héllo\n世界\n— Voilà";

    // Native editor: TextEdit exposes a focused field and window, receives one
    // ordinary paste, blocks focus changes and protects secure text fields.
    prepareCompatibilityProfile(@"com.apple.TextEdit", true, true);
    remember();
    assert(paste_text(single) == Sent);
    expectCompatibilityDelivery(single);
    remember();
    frontPid++;
    assert(paste_text(single) == Changed);
    assert(events == 2 && board.value == nil && board.items.count == 1);
    frontPid--;
    remember();
    focusedField = CFSTR("other-field");
    assert(paste_text(single) == Changed);
    assert(events == 2);
    focusedField = CFSTR("compat-field");
    secure = true;
    remember();
    assert(paste_text(single) == Protected);
    assert(events == 2 && board.items.count == 1 && board.value == nil);
    [prefs() registerDefaults:@{@"livePreview": @YES}];
    assert(!preview_allowed());
    secure = false;
    assert(preview_allowed());

    // Browser editors: Safari, Chrome and Brave use the focused web field and
    // window, keep a website-mode host identity and block navigation changes.
    for (NSString *identifier in @[@"com.apple.Safari", @"com.google.Chrome",
        @"com.brave.Browser"]) {
        prepareCompatibilityProfile(identifier, true, true);
        browserDocument = @"https://docs.example.com/editor";
        [prefs() registerDefaults:@{@"siteModes": @{@"docs.example.com": @(NotesMode)}}];
        remember();
        assert([sessionHost isEqual:@"docs.example.com"] && sessionMode == NotesMode);
        assert(paste_text(single) == Sent);
        expectCompatibilityDelivery(single);
        remember();
        browserDocument = @"https://other.example.com/editor";
        assert(paste_text(single) == Changed);
        assert(events == 2 && board.items.count == 1 && board.value == nil);
        browserDocument = @"https://docs.example.com/editor";
        remember();
        secure = true;
        assert(paste_text(single) == Protected);
        assert(events == 2);
        secure = false;
    }

    // Electron editors: field-exposing profiles deliver Unicode and multiline
    // text exactly, detect field changes and protect secure fields; editors
    // that expose only a window still deliver and detect window/process changes.
    for (NSString *identifier in @[@"com.microsoft.VSCode", @"com.todesktop.230313mzl4w4u92",
        @"com.openai.codex", @"com.anthropic.claudefordesktop"]) {
        prepareCompatibilityProfile(identifier, true, true);
        remember();
        assert(paste_text(multiline) == Sent);
        expectCompatibilityDelivery(multiline);
        remember();
        focusedField = CFSTR("other-field");
        assert(paste_text(multiline) == Changed);
        assert(events == 2);
    }
    prepareCompatibilityProfile(@"com.microsoft.VSCode", false, true);
    remember();
    assert(paste_text(multiline) == Sent);
    expectCompatibilityDelivery(multiline);
    remember();
    focusedWindow = CFSTR("other-window");
    assert(paste_text(multiline) == Changed);
    assert(events == 2);
    // A window-only target cannot inspect a field subrole; applications that
    // enable secure keyboard entry still block before clipboard staging.
    secureInput = true;
    remember();
    assert(paste_text(multiline) == Protected);
    assert(events == 2);
    secureInput = false;

    // Terminals: paste text once without appending Return, detect window or
    // process changes, and fail closed while Secure Keyboard Entry is enabled.
    for (NSString *identifier in @[@"com.apple.Terminal", @"com.mitchellh.ghostty",
        @"dev.warp.Warp-Stable"]) {
        prepareCompatibilityProfile(identifier, true, true);
        remember();
        assert(paste_text(multiline) == Sent);
        expectCompatibilityDelivery(multiline);
        remember();
        frontPid++;
        assert(paste_text(multiline) == Changed);
        frontPid--;
        assert(events == 2);
        remember();
        secureInput = true;
        [prefs() registerDefaults:@{@"livePreview": @YES}];
        assert(!preview_allowed());
        assert(paste_text(multiline) == Protected);
        assert(events == 2 && board.value == nil && board.items.count == 1);
        secureInput = false;
    }

    // Unavailable destination identity blocks automatic delivery and preserves
    // the clipboard; explicit manual copy remains available as the fallback.
    prepareCompatibilityProfile(@"unknown.editor", false, false);
    remember();
    assert(paste_text(single) == Changed);
    assert(events == 0 && board.value == nil && board.items.count == 1);
    assert(copy_text(single) && board.value &&
        [board.value isEqual:[NSString stringWithUTF8String:single]] && !board.options);
    puts("Destination compatibility checks passed");
}

int main(void) {
    @autoreleasepool {
        shortcutTests();
        recordingTests();
        preferencesTests();
        // Even when AX reports a writable field, native and web editors must
        // receive exactly one ordinary paste. An AX write aborts this test.
        for (NSString *identifier in @[@"com.apple.TextEdit", @"com.google.Chrome",
            @"com.apple.Safari", @"com.openai.codex", @"com.openai.chat", @"unknown.editor"]) {
            bundle=identifier;
            remember();
            held=true;
            assert(paste_text("Sample")==Busy);
            held=false;
            board=[FakeBoard new];
            NSPasteboardItem *original=[NSPasteboardItem new];
            [original setString:@"Old copy" forType:NSPasteboardTypeString];
            [original setString:@"<b>Old copy</b>" forType:NSPasteboardTypeHTML];
            board.items=@[original];
            int prior=events;
            board.failWrite=YES;
            assert(paste_text("Sample")==Clipboard && events==prior && !restoring);
            assert([[board.items[0] stringForType:NSPasteboardTypeHTML] isEqual:@"<b>Old copy</b>"]);
            simulatedTime=0;
            assert(paste_text("Sample")==Sent && events==prior+2);
            assert(restoreAt==4*NSEC_PER_SEC);
            void (^deadline)(void)=pendingRestore;
            assert(paste_text("Sample")==WaitingForPaste && events==prior+2);
            if (![bundle isEqual:@"unknown.editor"]) {
                // Simulate a fast or slow reader before the fallback expires.
                simulatedTime=[bundle isEqual:@"com.google.Chrome"] ? 2*NSEC_PER_SEC : 10*NSEC_PER_MSEC;
                assert(simulatedTime<restoreAt && restoring);
                assert([[board.items[0] stringForType:NSPasteboardTypeString] isEqual:@"Sample"]);
                assert(restoreAt==simulatedTime+150*NSEC_PER_MSEC && restoring);
            }
            if ([bundle isEqualToString:@"com.openai.chat"]) {
                assert(copy_text("New copy") && !board.options);
                pendingRestore();
                assert([board.value isEqualToString:@"New copy"]);
            } else {
                pendingRestore();
                assert(!board.value && board.items.count==1);
                assert(board.options==NSPasteboardContentsCurrentHostOnly);
                assert([[board.items[0] stringForType:NSPasteboardTypeString] isEqual:@"Old copy"]);
                assert([[board.items[0] stringForType:NSPasteboardTypeHTML] isEqual:@"<b>Old copy</b>"]);
            }
            assert(!restoring);
            deadline();
            assert(!restoring);
            pendingRestore=nil;
            board=nil;
        }
        assert(events==12);
        board=[FakeBoard new];
        simulatedTime=0;
        board.unsupported=YES;
        assert(paste_text("Fallback")==Sent && [board.value isEqual:@"Fallback"]);
        assert(board.options==NSPasteboardContentsCurrentHostOnly && restoreAt==4*NSEC_PER_SEC);
        void (^stale)(void)=pendingRestore;
        assert(copy_text("New copy") && !board.options);
        assert(paste_text("Replay")==Sent);
        assert(board.options==NSPasteboardContentsCurrentHostOnly);
        stale();
        assert(restoring && [[board.items[0] stringForType:NSPasteboardTypeString] isEqual:@"Replay"]);
        pendingRestore();
        assert(!restoring && board.options==NSPasteboardContentsCurrentHostOnly);
        assert(events==16);
        // A new copy between clearing the lease and writing saved formats
        // must win, including the quit path. Never post another key event.
        NSPasteboardItem *priorItem = [NSPasteboardItem new];
        [priorItem setString:@"original" forType:NSPasteboardTypeString];
        board.items = @[priorItem];
        VoxaPaste *lease = [VoxaPaste snapshot:(NSPasteboard *)board];
        assert([lease stageLocal:@"temporary"]);
        [lease arm];
        board.copyDuringRestore = YES;
        [lease finish];
        assert(!restoring && !board.items && [board.value isEqual:@"intervening copy"]);
        pendingRestore();
        pendingRestore = nil;
        assert(!restoring && !board.items && events==16);
        // Unicode and multiline payloads stay intact through stage and paste,
        // and a repeated delivery attempt while the lease is armed cannot post
        // a second keyboard shortcut.
        board=[FakeBoard new];
        NSPasteboardItem *savedItem=[NSPasteboardItem new];
        [savedItem setString:@"prior" forType:NSPasteboardTypeString];
        board.items=@[savedItem];
        remember();
        int beforeUnicode=events;
        simulatedTime=0;
        const char *unicode="héllo\n世界\n— Voilà";
        copyBeforePost=true;
        assert(paste_text(unicode)==Clipboard && events==beforeUnicode);
        assert([board.value isEqual:@"new copy"] && !VoxaPaste.busy);
        copyBeforePost=false;
        board.items=@[savedItem];
        board.value=nil;
        assert(paste_text(unicode)==Sent && events==beforeUnicode+2);
        assert([[board.items.firstObject stringForType:NSPasteboardTypeString]
            isEqual:[NSString stringWithUTF8String:unicode]]);
        assert(paste_text(unicode)==WaitingForPaste && events==beforeUnicode+2);
        pendingRestore();
        assert(!restoring && events==beforeUnicode+2);
        pendingRestore=nil;
        secure=true;
        assert(paste_text("Sample")==Protected);
        secure=false;
        board=nil;
        frontPid++;
        assert(paste_text("Sample")==Changed);
        frontPid--;
        focusedField=CFSTR("subject");
        assert(paste_text("Sample")==Changed);
        focusedField=NULL;
        assert(paste_text("Sample")==Changed);
        board=[FakeBoard new];
        remember();
        held=true;
        assert(paste_text("Sample")==Busy);
        focusedWindow=CFSTR("other");
        assert(paste_text("Sample")==Changed);
        focusedWindow=NULL;
        remember();
        assert(paste_text("Sample")==Changed);
        trusted=false;
        assert(paste_text("Sample")==Permission && events==18);
        [prefs() registerDefaults:@{@"copyOnly":@YES}];
        board=[FakeBoard new];
        [board prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
        assert(paste_text("Copy only")==Copied && !board.options && [board.value isEqual:@"Copy only"] && events==18);
        trusted=true;
        focusedField=CFSTR("password");
        remember();
        secure=true;
        assert(paste_text("Blocked")==Protected && [board.value isEqual:@"Copy only"]);
        assert(!preview_allowed());
        compatibilityTests();
        puts("Delivery checks passed");
    }
}
