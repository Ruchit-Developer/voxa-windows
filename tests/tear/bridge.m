// Reuse the delivery test's native dependencies without running its main.
#include "../delivery.m"

static NSArray *dictionary, *snippets;
static char *result;
void resetRules(void) {
    dictionary = snippets = nil;
}

bool saveRules(bool dict, const char *source) {
    @autoreleasepool {
        NSInteger line;
        NSArray *rules = parseRules(@(source), dict, &line);
        if (!rules) return false;
        if (dict) dictionary = rules;
        else snippets = rules;
        return true;
    }
}

const char *applyRules(const char *text) {
    @autoreleasepool {
        free(result);
        result = strdup(rewrite(@(text), dictionary, snippets).UTF8String);
        return result;
    }
}

const char *tearEditText(const char *command, const char *text) {
    @autoreleasepool {
        NSString *edited = editSelection(@(command), @(text));
        free(result);
        result = strdup(edited.UTF8String);
        return result;
    }
}

// Run sampled Fn gestures without registering hotkeys or touching a device.
static FnHold fnHold;
void resetTaps(void) {
    fnHold = (FnHold){ .phase = FnUp };
    gesture = 2;
    lastTap = 0;
    shortcutCount = 0;
}

int sampleTap(int releaseMs) {
    shortcutCount = 0;
    sampleFn(&fnHold, kCGEventFlagMaskSecondaryFn, 0, (releaseMs - 50) / 1000.);
    sampleFn(&fnHold, 0, 0, releaseMs / 1000.);
    return shortcutCount == 1 ? shortcuts[0] : shortcutCount ? -1 : 0;
}

bool wouldLearn(const char *before, const char *after) {
    @autoreleasepool {
        return spellingChange(@(before), @(after)) != nil;
    }
}

// No Audio Queue or ScreenCaptureKit session. Only feed synthetic buffers.
void tearStartAudio(void) {
    resetRemote();
    activeSink = &routed;
}

void tearEndAudio(void) {
    activeSink = NULL;
    resetRemote();
}

void tearAppend(bool stale, unsigned count) {
    float samples[4096];
    if (count > 4096) abort();
    for (unsigned i=0; i<count; i++) samples[i] = stale ? -1.f : .5f;
    appendRemote(audioGeneration - stale, samples, count);
}

unsigned tearBuffered(void) { return (unsigned)remoteCount; }

int tearMix(void) {
    int16_t mic[640] = {0}, out[640];
    os_unfair_lock_lock(&audioLock);
    mixRemote(mic, out, 640);
    os_unfair_lock_unlock(&audioLock);
    int total = 0;
    for (int i=0; i<640; i++) total += out[i];
    return total;
}

const char *tearClean(const char *input) {
    @autoreleasepool {
        free(result);
        result = strdup(finalPunctuation(@(input), CleanMode).UTF8String);
        return result;
    }
}

// Match begin_delivery(true): replay remembers focus again and reuses the
// completed text. The delivery harness intercepts both clipboard and events.
static NSString *lastExpansion;
void resetReplay(void) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"snippets": @"send file => The file.",
            @"nearbyText": @YES, @"smartSpacing": @YES, @"copyOnly": @NO,
            @"autoLearn": @NO, @"defaultMode": @(CleanMode)}];
        board = [FakeBoard new];
        lastExpansion = nil;
        editor = @"Please send ";
        selected = CFSTR("");
        offset = editor.length;
        events = 0;
    }
}

const char *deliverSnippet(bool replay) {
    @autoreleasepool {
        remember();
        if (!replay) {
            int stage;
            char *expanded = prepare_text("send file", "en", &stage);
            if (!expanded || stage != Expanded) abort();
            // Complete the real dictation without recording activity in preferences.
            secure = true;
            char *completed = finish_text(expanded, 1, stage == Expanded, "send file", 0, 0,false);
            secure = false;
            lastExpansion = @(completed);
            free(completed);
            free(expanded);
        }
        if (!lastExpansion || paste_text(lastExpansion.UTF8String) != Sent) return "delivery failed";
        free(result);
        result = strdup([[board.items.firstObject stringForType:NSPasteboardTypeString] UTF8String]);
        pendingRestore();
        pendingRestore = nil;
        return result;
    }
}

const char *tearWebsite(const char *input, bool bare) {
    @autoreleasepool {
        free(result);
        result = strdup(webHost(@(input), bare).UTF8String ?: "");
        return result;
    }
}

const char *tearMergedRule(const char *learned) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"dictionary": @"straße => manual", @"learned": @(learned)}];
        free(result);
        result = strdup(rewrite(@"straße", combinedRules(prefs(),CleanMode), nil).UTF8String);
        return result;
    }
}

// Run the actual voice command parser against a simulated selection.
const char *tearReplace(const char *command, const char *source) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"voiceCommands": @YES, @"defaultMode": @(CleanMode)}];
        NSString *selectionText = @(source);
        selected = (__bridge CFStringRef)selectionText;
        offset = 0;
        remember();
        int stage;
        free(result);
        result = prepare_text(command, "en", &stage);
        selected = NULL;
        end_edit();
        return stage == SelectionEdit && result ? result : "no edit";
    }
}

// Use unattached controls. No dashboard window, microphone or file picker.
void tearOpenImport(void) {
    @autoreleasepool {
        modelLabel = [NSTextField new];
        fileButton = [NSButton new];
        modelStatus = 1;
        importBusy = YES;
        resident = NO;
        atomic_store(&cancelImport, false);
        refreshModel();
    }
}

void tearCancelImport(void) {
    @autoreleasepool { [[VoxaController new] transcribeFile:nil]; }
}

bool tearCanCancel(void) { return fileButton.enabled; }
bool tearLoaded(void) { return resident; }

void tearOpenMeeting(void) {
    @autoreleasepool {
        meetingNote = [NSTextField new];
        resetMeeting();
        meetingBusy = YES;
        meetingLive = stoppingMeeting = NO;
        shortcutCount = 0;
    }
}

const char *tearMeetingStatus(void) {
    @autoreleasepool {
        free(result);
        result = strdup(meetingNote.stringValue.UTF8String);
        return result;
    }
}

bool tearMeetingBusy(void) { return meetingBusy; }

void tearMacAudioStopped(void) {
    @autoreleasepool { remoteStatus(@"Mac audio stopped. Recording the microphone only."); }
}

void tearStopMeeting(void) {
    @autoreleasepool { finishMeeting(); }
}

// Use the same sampled key path as the timer, with deterministic timestamps.
int tearHold(int startMs, int durationMs, bool chord) {
    gesture = 0;
    shortcutCount = 0;
    FnHold hold = { .phase = FnUp };
    CGEventFlags fn = kCGEventFlagMaskSecondaryFn;
    sampleFn(&hold, fn, 0, startMs / 1000.);
    sampleFn(&hold, fn, 0, (startMs + durationMs) / 1000.);
    sampleFn(&hold, 0, chord, (startMs + durationMs + 25) / 1000.);
    if (shortcutCount == 0) return 0;
    return shortcutCount == 2 && shortcuts[0] == 1 ? shortcuts[1] : -1;
}

// The extremes keep age membership deterministic without exposing dates to Tear.
unsigned tearRetained(int limit, int days) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"historyLimit": @(limit), @"historyDays": @(days)}];
        NSMutableArray *entries = [NSMutableArray array];
        for (int i=0; i<60; i++)
            [entries addObject:@{@"date": i < 12 ? NSDate.distantFuture : NSDate.distantPast,
                                 @"text": @(i).stringValue}];
        NSArray *kept = retained(prefs(),entries);
        if (![kept isEqual:[entries subarrayWithRange:NSMakeRange(0,kept.count)]]) return UINT_MAX;
        return (unsigned)kept.count;
    }
}
bool tearStoppingMeeting(void) { return stoppingMeeting; }

// Match the Clean-mode paste path against the delivery harness's fake AX field.
const char *tearInsert(const char *before, const char *spoken, const char *after, bool nearby) {
    @autoreleasepool {
        [prefs() registerDefaults:@{@"smartSpacing":@YES, @"nearbyText":@(nearby), @"copyOnly":@NO}];
        editor=[@(before) stringByAppendingString:@(after)];
        offset=@(before).length;
        selected=CFSTR("");
        remember();
        sessionMode=CleanMode;
        NSString *payload=insertionText(contextualText(@(spoken)));
        free(result);
        result=strdup(payload.UTF8String);
        return result;
    }
}

// Exercise the stored binding format without changing defaults or registering keys.
bool tearValidKeys(const char *json) {
    @autoreleasepool {
        NSData *data=[@(json) dataUsingEncoding:NSUTF8StringEncoding];
        return validBindings([NSJSONSerialization JSONObjectWithData:data options:0 error:NULL]);
    }
}

// Feed timestamped Carbon events directly to the handler, without a global hotkey.
int tearKeyEvents(int idNumber, int style, int repeats, int gapMs) {
    @autoreleasepool {
        primaryDown=toggleDown=replayDown=NO;
        gesture=style;
        lastTap=0;
        shortcutCount=0;
        EventHotKeyID key={'Voxa',idNumber};
        for (int tap=0; tap<(gapMs ? 2 : 1); tap++) {
            double start=100+tap*gapMs/1000.;
            for (int i=0; i<repeats+2; i++) {
                EventRef event;
                bool release=i==repeats+1;
                if (CreateEvent(NULL,kEventClassKeyboard,release ? kEventHotKeyReleased : kEventHotKeyPressed,
                                start+(release ? 0.05 : i*0.01),0,&event)) return -1;
                OSStatus status=SetEventParameter(event,kEventParamDirectObject,typeEventHotKeyID,sizeof(key),&key);
                if (!status) status=keyEvent(NULL,event,NULL);
                ReleaseEvent(event);
                if (status) return -1;
            }
        }
        gesture=0;
        lastTap=0;
        return shortcutCount;
    }
}

// Compare each modifier bank to all earlier entries, including Fn.
bool tearDistinctMenu(int bank) {
    @autoreleasepool {
        NSMutableSet *labels=[NSMutableSet setWithObject:bindingName(0)];
        NSMutableSet *chords=[NSMutableSet set];
        if (keyNames().count!=sizeof(codes)/sizeof(codes[0]) ||
            modifierNames().count!=sizeof(modifiers)/sizeof(modifiers[0]) ||
            bank<0 || bank>=(int)modifierNames().count) return false;
        for (int m=0;m<=bank;m++) {
            for (int k=0;k<(int)keyNames().count;k++) {
                NSInteger tag=100*m+k+1;
                NSString *label=bindingName(tag);
                NSArray *chord=@[@(codes[k]),@(modifiers[m])];
                if ([labels containsObject:label] || [chords containsObject:chord] ||
                    !validBindings(@[@0,@(tag),@(tag==1 ? 2 : 1)])) return false;
                [labels addObject:label];
                [chords addObject:chord];
            }
        }
        return true;
    }
}

// Exercise the final local style pass with no workflow or model inference.
const char *tearStyle(const char *name, const char *input) {
    @autoreleasepool {
        NSUInteger mode=[modeNames() indexOfObject:@(name)];
        assert(mode!=NSNotFound);
        free(result);
        result=strdup(styledText(@(input),mode).UTF8String);
        return result;
    }
}

// Observe the cleaned English transcript before tagging or final punctuation.
const char *tearSpeech(const char *input) {
    @autoreleasepool {
        int stage;
        NSString *text=prepareOutput(@(input),CleanMode,NO,&stage);
        free(result);
        result=strdup(text.UTF8String ?: "");
        return result;
    }
}

// Inject changes at the pasteboard boundary without touching the system clipboard.
@interface TearBoard : FakeBoard
@property(copy) NSString *scenario;
@end
@implementation TearBoard
- (NSArray *)pasteboardItems {
    if ([self.scenario isEqual:@"unreadable"]) return nil;
    return super.pasteboardItems;
}
- (BOOL)writeObjects:(NSArray *)items {
    if ([[items.firstObject types] containsObject:NSPasteboardTypeHTML]) return [super writeObjects:items];
    if ([self.scenario isEqual:@"failed"]) { self.failWrite=YES; return NO; }
    BOOL ok=[super writeObjects:items];
    if ([self.scenario isEqual:@"concurrent"]) {
        [self clearContents];
        self.value=@"new";
    }
    if ([self.scenario isEqual:@"focus"]) focusedField=CFSTR("subject");
    if ([self.scenario isEqual:@"secure"]) secure=true;
    if ([self.scenario isEqual:@"modifier"]) held=true;
    if ([self.scenario isEqual:@"selection"]) selected=CFSTR("beta");
    if ([self.scenario isEqual:@"host"]) browserDocument=@"https://other.example.org";
    return ok;
}
@end

const char *tearClipboard(const char *scenario) {
    @autoreleasepool {
        NSString *kind=@(scenario);
        BOOL site=[kind isEqual:@"host"];
        [prefs() registerDefaults:@{@"copyOnly":@([kind isEqual:@"copy"]),@"autoLearn":@NO,
            @"smartSpacing":@NO,@"nearbyText":@NO,@"voiceCommands":@YES,
            @"siteModes":site ? @{@"docs.example.org":@(CleanMode)} : @{}}];
        TearBoard *pb=[TearBoard new];
        board=pb;
        pb.scenario=kind;
        NSPasteboardItem *old=[NSPasteboardItem new];
        [old setString:@"old" forType:NSPasteboardTypeString];
        [old setString:@"<b>old</b>" forType:NSPasteboardTypeHTML];
        pb.items=@[old];
        bundle=site ? @"com.apple.Safari" : @"com.apple.TextEdit";
        browserDocument=site ? @"https://docs.example.org" : nil;
        focusedField=CFSTR("body");
        selected=[kind isEqual:@"selection"] ? CFSTR("word") : NULL;
        editor=nil;
        events=0;
        remember();
        if (site) assert([sessionHost isEqual:@"docs.example.org"]);
        if (selected) { editSource=@"word"; assert(sameSelection()); }
        int status=paste_text("paste");
        if ([kind isEqual:@"later"]) { [pb clearContents]; pb.value=@"new"; }
        if (pendingRestore) { pendingRestore(); pendingRestore=nil; }
        NSString *value=pb.value;
        if (!value && [[pb.items.firstObject stringForType:NSPasteboardTypeString] isEqual:@"old"] &&
            [[pb.items.firstObject stringForType:NSPasteboardTypeHTML] isEqual:@"<b>old</b>"]) value=@"old";
        NSString *name=@[@"", @"sent", @"permission", @"changed", @"protected", @"clipboard",
            @"uncertain", @"busy", @"copied"][status];
        NSString *summary=[NSString stringWithFormat:@"%@ %d %@",name,events,value ?: @"empty"];
        secure=held=false;
        focusedField=CFSTR("body");
        selected=NULL;
        browserDocument=nil;
        bundle=@"com.apple.TextEdit";
        end_edit();
        board=nil;
        free(result);
        result=strdup(summary.UTF8String);
        return result;
    }
}

// Probe the restart decision only. Never launch a task or relaunch Voxa.
bool tearRestartIdle(int work) {
    @autoreleasepool {
        modelStatus=1;
        runButton=[NSButton new];
        runButton.enabled=work!=1;
        restoring=work==2;
        meetingBusy=work==3;
        BOOL idle=updateIdle();
        runButton=nil;
        restoring=meetingBusy=NO;
        return idle;
    }
}

// Failed writes must not leave a success message from a previous copy.
bool tearCopyStatus(bool fail) {
    @autoreleasepool {
        TearBoard *pb=[TearBoard new];
        pb.scenario=fail ? @"failed" : @"success";
        board=pb;
        updateNote=[NSTextField new];
        updateNote.stringValue=@"Copied to clipboard.";
        NSButton *button=[NSButton new];
        button.tag=2;
        [[VoxaController new] copyIntegration:button];
        BOOL reported=[updateNote.stringValue isEqual:@"Copied to clipboard."];
        board=nil;
        return reported;
    }
}
