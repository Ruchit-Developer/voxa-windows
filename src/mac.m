#import <Cocoa/Cocoa.h>
#import <Carbon/Carbon.h>
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>

extern void voxa_event(int code);
extern void voxa_audio(void *sink, const int16_t *pcm, size_t count);
static NSStatusItem *item;
static NSMenuItem *state, *copyLast;
static NSWindow *panel;
static EventHotKeyRef escape, chordEscape;
static AudioQueueRef queue;
static pid_t target;
// Belongs to the last completed dictation, even across a cancelled recording.
static BOOL lastWasSnippet;
static AXUIElementRef field, targetWindow;

static bool restoring;
static bool protectedInput(void);
bool mic_allowed(void);
bool paste_allowed(void);
bool microphone(void);
void ask_paste(void);
void show_accessibility_setup(void);
bool copy_text(const char *);
#include "preferences.h"
#include "audio_file.h"
#include "capture.h"
#include "media.h"
#include "shortcuts.h"
#include "dashboard.h"

static AXUIElementRef focused(pid_t pid, CFStringRef attribute) {
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    CFTypeRef result = NULL;
    AXUIElementSetMessagingTimeout(app, 0.15);
    AXUIElementCopyAttributeValue(app, attribute, &result);
    CFRelease(app);
    return (AXUIElementRef)result;
}

void remember(void) {
    stopLearning();
    NSRunningApplication *front = NSWorkspace.sharedWorkspace.frontmostApplication;
    target = front.processIdentifier;

    editSource = nil;
    editRange = nil;
    if (field) CFRelease(field);
    if (targetWindow) CFRelease(targetWindow);
    field = targetWindow = NULL;
    if (target > 0 && AXIsProcessTrusted()) {
        field = focused(target, kAXFocusedUIElementAttribute);
        targetWindow = focused(target, kAXFocusedWindowAttribute);
    }
    captureChoice(front.bundleIdentifier);
    if (field) {
        // Only read the range on activation. Read content after an edit command.
        if (sessionMode != LiteralMode && [prefs() boolForKey:@"voiceCommands"])
            editRange = selectedRange();
    }
}

// Fn is a modifier, not a Carbon hot key. Read only modifier state and
// aggregate press counts. Never consume the key or inspect typed characters.
static const CGEventFlags otherModifiers = kCGEventFlagMaskControl | kCGEventFlagMaskShift |
    kCGEventFlagMaskAlternate | kCGEventFlagMaskCommand;
typedef enum { FnUp, FnPending, FnTalking, FnBlocked } FnPhase;
typedef struct {
    FnPhase phase;
    uint32_t presses;
    CFTimeInterval since;
} FnHold;

static void sampleFn(FnHold *hold, CGEventFlags flags, uint32_t presses, CFTimeInterval now) {
    if (testingMic || [bindings[0] integerValue]) {
        hold->phase=FnBlocked;
        hold->presses=presses;
        return;
    }
    bool down = (flags & kCGEventFlagMaskSecondaryFn) != 0;
    bool chord = (flags & otherModifiers) || presses != hold->presses;
    hold->presses = presses;
    if (!down || chord) {
        if (chord) lastTap=0;
        if (gesture && hold->phase==FnPending && !chord && now-hold->since<0.55) tapGesture(now);
        if (hold->phase == FnTalking) voxa_event(chord ? 18 : 2);
        hold->phase = down ? FnBlocked : FnUp;
    } else if (hold->phase == FnUp) {
        hold->since = now;
        hold->phase = FnPending;
    } else if (!gesture && hold->phase == FnPending && now >= hold->since + 0.12) {
        hold->phase = FnTalking;
        voxa_event(1);
    }
}

static void watchFn(void) {
    // Require a fresh press after launch. Sampling also observes release
    // when focus moves between apps or the dashboard is closed.
    static FnHold hold = { .phase = FnBlocked };
    static dispatch_source_t timer;
    timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, 25*NSEC_PER_MSEC, 3*NSEC_PER_MSEC);
    dispatch_source_set_event_handler(timer, ^{
        CGEventSourceStateID source = kCGEventSourceStateCombinedSessionState;
        CGEventFlags flags = CGEventSourceFlagsState(source);
        sampleFn(&hold, flags, CGEventSourceCounterForEventType(source, kCGEventKeyDown),
                 NSProcessInfo.processInfo.systemUptime);
    });
    dispatch_resume(timer);
}

static OSStatus keyEvent(EventHandlerCallRef handler, EventRef event, void *context) {
    (void)handler; (void)context;
    EventHotKeyID key;
    if (GetEventParameter(event, kEventParamDirectObject, typeEventHotKeyID,
                         NULL, sizeof(key), NULL, &key) || key.signature != 'Voxa')
        return eventNotHandledErr;
    bool pressed=GetEventKind(event)==kEventHotKeyPressed;
    if (testingMic && pressed && (key.id==19 || key.id==13)) return noErr;
    if (key.id==19) {
        if (pressed!=primaryDown) {
            if (!gesture) voxa_event(pressed ? 1 : 2);
            else if (!pressed) tapGesture(GetEventTime(event));
            primaryDown=pressed;
        }
    } else if (key.id == 13) {
        if (pressed && !toggleDown) voxa_event(13);
        toggleDown = pressed;
    } else if (key.id == 4) {
        if (pressed && !replayDown) voxa_event(4);
        replayDown = pressed;
    } else if (key.id == 3 && pressed) {
        voxa_event(3);
    }
    return noErr;
}

void watch_escape(bool active) {
    sessionBusy = active;
    lastSpeechUse=NSProcessInfo.processInfo.systemUptime;
    refreshModel();
    if (active) {
        RegisterEventHotKey(kVK_Escape, 0, (EventHotKeyID){'Voxa',3}, GetApplicationEventTarget(), 0, &escape);
        NSInteger chord=[bindings[0] integerValue];
        RegisterEventHotKey(kVK_Escape, chord ? modifiers[(chord-1)/100] : controlKey|shiftKey, (EventHotKeyID){'Voxa',3}, GetApplicationEventTarget(), 0, &chordEscape);
    } else {
        if (escape) UnregisterEventHotKey(escape);
        if (chordEscape) UnregisterEventHotKey(chordEscape);
        escape = chordEscape = NULL;
    }
}

bool mic_allowed(void) {
    return [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio] == AVAuthorizationStatusAuthorized;
}
bool paste_allowed(void) { return AXIsProcessTrusted(); }
void show_accessibility_setup(void) {
    NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
    [workspace activateFileViewerSelectingURLs:@[NSBundle.mainBundle.bundleURL]];
    [workspace openURL:[NSURL URLWithString:@"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"]];
}
void ask_paste(void) {
    NSDictionary *opts = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt:@YES};
    AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts);
}

@interface VoxaMenu : NSObject
@end
@implementation VoxaMenu
- (void)showSection:(NSMenuItem *)sender { present((Section)sender.tag); }
- (void)performItem:(NSMenuItem *)sender {
    switch (sender.tag) {
        case 22: present(MeetingsPage); break;
        case 23: finishMeeting(); break;
        case 17: open_settings(); break;
        case 5: voxa_event(5); break;
        case 6: ask_paste(); break;
        case 12: open_home(); break;
        case 7: voxa_event(7); break;
        case 8: [NSApp terminate:nil]; break;
        case 9: voxa_event(3); break;
    }
}
@end
static VoxaMenu *actions;
static NSMenuItem *row(NSString *title, NSInteger tag) {
    NSMenuItem *entry = [item.menu addItemWithTitle:title
         action:tag ? @selector(performItem:) : NULL keyEquivalent:@""];
    entry.target = actions;
    entry.tag = tag;
    return entry;
}

// The main menu belongs to the foreground app. The separate NSStatusItem
// remains available while the user dictates in another app.
static NSMenu *addMenu(NSMenu *bar, NSString *title) {
    NSMenu *menu = [[NSMenu alloc] initWithTitle:title];
    [bar addItemWithTitle:title action:NULL keyEquivalent:@""].submenu = menu;
    return menu;
}

static void sectionItem(NSMenu *menu, NSString *title, Section section, NSString *key) {
    NSMenuItem *entry = [menu addItemWithTitle:title action:@selector(showSection:) keyEquivalent:key];
    entry.target = actions;
    entry.tag = section;
}

static void installMainMenu(void) {
    NSMenu *bar = [NSMenu new];
    NSMenu *app = addMenu(bar, @"Voxa");
    [app addItemWithTitle:@"About Voxa" action:@selector(orderFrontStandardAboutPanel:) keyEquivalent:@""];
    [app addItem:NSMenuItem.separatorItem];
    sectionItem(app, @"Settings…", Settings, @",");
    [app addItem:NSMenuItem.separatorItem];
    [app addItemWithTitle:@"Hide Voxa" action:@selector(hide:) keyEquivalent:@"h"];
    NSMenuItem *hideOthers = [app addItemWithTitle:@"Hide Others" action:@selector(hideOtherApplications:) keyEquivalent:@"h"];
    hideOthers.keyEquivalentModifierMask = NSEventModifierFlagCommand | NSEventModifierFlagOption;
    [app addItemWithTitle:@"Show All" action:@selector(unhideAllApplications:) keyEquivalent:@""];
    [app addItem:NSMenuItem.separatorItem];
    [app addItemWithTitle:@"Quit Voxa" action:@selector(terminate:) keyEquivalent:@"q"];

    // Leave standard actions untargeted so AppKit routes them to the focused editor.
    NSMenu *edit = addMenu(bar, @"Edit");
    [edit addItemWithTitle:@"Undo" action:@selector(undo:) keyEquivalent:@"z"];
    [edit addItemWithTitle:@"Redo" action:@selector(redo:) keyEquivalent:@"Z"];
    [edit addItem:NSMenuItem.separatorItem];
    [edit addItemWithTitle:@"Cut" action:@selector(cut:) keyEquivalent:@"x"];
    [edit addItemWithTitle:@"Copy" action:@selector(copy:) keyEquivalent:@"c"];
    [edit addItemWithTitle:@"Paste" action:@selector(paste:) keyEquivalent:@"v"];
    [edit addItemWithTitle:@"Select All" action:@selector(selectAll:) keyEquivalent:@"a"];

    NSMenu *view = addMenu(bar, @"View");
    sectionItem(view, @"Home", Home, @"1");
    sectionItem(view, @"Insights", Insights, @"2");
    sectionItem(view, @"Dictionary", Dictionary, @"3");
    sectionItem(view, @"Snippets", Snippets, @"4");
    sectionItem(view, @"Shortcuts", Shortcuts, @"5");
    sectionItem(view, @"Models", Models, @"6");
    sectionItem(view, @"Dictation", Dictation, @"7");
    sectionItem(view, @"Recording", RecordingPage, @"8");
    sectionItem(view, @"Intelligence", IntelligencePage, @"9");
    sectionItem(view, @"Output", OutputPage, @"0");
    sectionItem(view, @"Meetings", MeetingsPage, @"j");

    NSMenu *window = addMenu(bar, @"Window");
    sectionItem(window, @"Open Voxa", Home, @"");
    [window addItemWithTitle:@"Minimize" action:@selector(performMiniaturize:) keyEquivalent:@"m"];
    [window addItemWithTitle:@"Zoom" action:@selector(performZoom:) keyEquivalent:@""];
    [window addItemWithTitle:@"Close Window" action:@selector(performClose:) keyEquivalent:@"w"];
    NSMenu *help = addMenu(bar, @"Help");
    sectionItem(help, @"Dictation Shortcuts", Shortcuts, @"");
    NSApp.mainMenu = bar;
    NSApp.windowsMenu = window;
    NSApp.helpMenu = help;
}

bool setup(void *view) {
    [prefs() registerDefaults:@{@"spokenFormatting":@YES,@"soundAlike":@YES,@"livePreview":@NO,@"smartSpacing":@YES,@"meetingLabels":@YES}];
    panel = ((__bridge NSView *)view).window;
    // GPUI hides the title but leaves a titled frame above the waveform.
    panel.styleMask = NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel;
    panel.level = NSStatusWindowLevel;
    panel.ignoresMouseEvents = YES;
    panel.hidesOnDeactivate = NO;
    panel.hasShadow = NO;
    panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
                               NSWindowCollectionBehaviorFullScreenAuxiliary |
                               NSWindowCollectionBehaviorIgnoresCycle;
    actions = [VoxaMenu new];
    installMainMenu();
    item = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
    item.button.title = @"Voxa";
    item.menu = [NSMenu new];
    state = row(@"Starting…", 0);
    row(@"Open Voxa…", 12);
    row(@"Meetings…",22);
    stopMeetingItem=row(@"Stop meeting",23);
    stopMeetingItem.hidden=YES;
    row(@"Settings…", 17);
    for (int i=0;i<3;i++) shortcutItems[i]=row(@"Recording",0);
    bindings=[prefs() arrayForKey:@"bindings"];
    if (!validBindings(bindings)) bindings=defaultsForKeys();
    gesture=[prefs() integerForKey:@"gesture"];
    if (gesture<0 || gesture>2) gesture=0;
    updateShortcutMenu();
    row(@"Cancel recording   Esc", 9);
    copyLast = row(@"Copy last dictation", 5);
    copyLast.action = NULL;
    [item.menu addItem:NSMenuItem.separatorItem];
    row(@"Enable microphone…", 7);
    row(@"Enable Accessibility for paste…", 6);
    [item.menu addItem:NSMenuItem.separatorItem];
    row(@"Quit Voxa", 8);
    EventTypeSpec keys[] = {{kEventClassKeyboard,kEventHotKeyPressed},
                            {kEventClassKeyboard,kEventHotKeyReleased}};
    watchFn();
    handlerReady=!InstallApplicationEventHandler(keyEvent,2,keys,NULL,NULL);
    shortcutsReady=installKeys(bindings);
    return shortcutsReady;
}

void display_status(const char *message, bool visible, bool hasLast) {
    state.title = [NSString stringWithUTF8String:message];
    copyLast.action = hasLast ? @selector(performItem:) : NULL;
    updateStatus();
    if (!visible) { [panel orderOut:nil]; return; }
    NSScreen *screen = NSScreen.mainScreen;
    NSRect rect = screen.visibleFrame;
    [panel setFrameOrigin:NSMakePoint(round(NSMidX(rect)-NSWidth(panel.frame)/2),NSMinY(rect)+20)];
    [panel orderFrontRegardless];
}

bool microphone(void) {
    AVAuthorizationStatus s = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    if (s == AVAuthorizationStatusNotDetermined) {
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL ok){
            voxa_event(ok ? 10 : 11);
        }];
    } else if (s != AVAuthorizationStatusAuthorized) {
        [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:@"x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"]];
    }
    return s == AVAuthorizationStatusAuthorized;
}

bool preview_allowed(void) {
    return [prefs() boolForKey:@"livePreview"] && !protectedInput();
}

bool copy_text(const char *text) {
    NSPasteboard *pb = NSPasteboard.generalPasteboard;
    [pb clearContents];
    return [pb setString:[NSString stringWithUTF8String:text] forType:NSPasteboardTypeString];
}

enum Delivery {
    Sent = 1, Permission, Changed, Protected, Clipboard, Uncertain, Busy, Copied, WaitingForPaste
};

static bool sameElement(AXUIElementRef a, AXUIElementRef b) {
    return a == b || (a && b && CFEqual(a,b));
}

// Some custom editors expose a window but no field. Never downgrade a known
// field to a window-only match, or paste across a switch of window or process.
static bool stillFocused(void) {
    if (target <= 0 || target == getpid() ||
        target != NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier)
        return false;
    AXUIElementRef window = focused(target, kAXFocusedWindowAttribute);
    AXUIElementRef now = focused(target, kAXFocusedUIElementAttribute);
    bool same = (field || targetWindow) && sameElement(targetWindow,window) && sameElement(field,now);
    if (now) CFRelease(now);
    if (window) CFRelease(window);
    return same;
}

static bool protectedInput(void) {
    if (IsSecureEventInputEnabled()) return true;
    if (!field) return false;
    CFTypeRef role = NULL;
    AXUIElementCopyAttributeValue(field,kAXSubroleAttribute,&role);
    bool secure = role && CFEqual(role,kAXSecureTextFieldSubrole);
    if (role) CFRelease(role);
    return secure;
}

bool modifiers_down(void) {
    CGEventFlags flags = CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState);
    return (flags & (otherModifiers | kCGEventFlagMaskSecondaryFn)) != 0;
}

#include "spacing.h"

// AppKit requests promised text on first use. A pasteboard manager can also
// trigger this callback, so arm it only after sending the paste event.
@interface VoxaPaste : NSObject <NSPasteboardItemDataProvider>
@property(copy) NSString *text;
@property(atomic) BOOL armed;
@property NSInteger token;
@property(copy) NSArray *saved;
@property(strong) NSPasteboard *board;
@end

static VoxaPaste *pendingPaste;

@implementation VoxaPaste
- (void)finish {
    // Both callbacks run on the main queue. A stale deadline must not release
    // the next paste or restore over a copy made by the user.
    if (pendingPaste!=self) return;
    pendingPaste=nil;
    if (self.board.changeCount==self.token) {
        [self.board prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
        if (self.saved.count) [self.board writeObjects:self.saved];
    }
    self.saved=nil;
    self.text=nil;
    restoring=false;
}
- (void)pasteboard:(NSPasteboard *)pb item:(NSPasteboardItem *)item provideDataForType:(NSString *)type {
    NSString *text=self.text;
    if (text && [item setString:text forType:type] && self.armed) {
        // Return the data before replacing it. Allow follow-up reads in the same paste.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,150*NSEC_PER_MSEC),
                       dispatch_get_main_queue(),^{ [self finish]; });
    }
}
@end

// Every editor receives a paste event. Web editors can acknowledge an
// AXSelectedText write without updating their document or firing input events.
int paste_text(const char *text) {
    if ([prefs() boolForKey:@"copyOnly"]) {
        if (protectedInput()) return Protected;
        if (editSource && !sameSelection()) return Changed;
        return copy_text(text) ? Copied : Clipboard;
    }
    if (!AXIsProcessTrusted()) return Permission;
    if (!stillFocused()) return Changed;
    if (protectedInput()) return Protected;
    if (modifiers_down()) return Busy;
    if (pendingPaste && pendingPaste.board.changeCount!=pendingPaste.token) [pendingPaste finish];
    if (restoring) return WaitingForPaste;
    if (sessionHost && ![sessionHost isEqual:browserHost()]) return Changed;
    NSPasteboard *pb = NSPasteboard.generalPasteboard;
    NSInteger before = pb.changeCount;
    NSMutableArray *saved = [NSMutableArray array];
    NSArray<NSPasteboardItem *> *items=pb.pasteboardItems;
    if (!items) return Clipboard;
    for (NSPasteboardItem *original in items) {
        NSPasteboardItem *clone = [NSPasteboardItem new];
        for (NSString *type in original.types) {
            NSData *data = [original dataForType:type];
            if (!data || ![clone setData:data forType:type]) return Clipboard;
        }
        [saved addObject:clone];
    }
    if (!stillFocused()) return Changed;
    if (protectedInput()) return Protected;
    NSString *payload=[NSString stringWithUTF8String:text];
    if (!lastWasSnippet && !editSource) payload=insertionText(contextualText(payload));
    NSValue *learnAt=nil;
    NSInteger oldLength=-1;
    if (!lastWasSnippet && !editSource && payload.length<=512 && contextAllowed(@"autoLearn")) {
        learnAt=axRange(kAXSelectedTextRangeAttribute);
        oldLength=fieldLength();
    }
    if (!sameSelection() || !stillFocused()) return Changed;
    if (protectedInput()) return Protected;
    if (pb.changeCount != before) return Clipboard;
    if (modifiers_down()) return Busy;

    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    CGEventRef down = CGEventCreateKeyboardEvent(source,kVK_ANSI_V,true);
    CGEventRef up = CGEventCreateKeyboardEvent(source,kVK_ANSI_V,false);
    if (source) CFRelease(source);
    if (!down || !up) {
        if (down) CFRelease(down);
        if (up) CFRelease(up);
        return Uncertain;
    }
    static dispatch_once_t observeQuit;
    dispatch_once(&observeQuit, ^{
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillTerminateNotification
            object:nil queue:nil usingBlock:^(NSNotification *note) { [pendingPaste finish]; }];
    });
    VoxaPaste *paste=[VoxaPaste new];
    paste.text=payload;
    paste.saved=saved;
    paste.board=pb;
    NSPasteboardItem *promise=[NSPasteboardItem new];
    BOOL tracked=[promise setDataProvider:paste forTypes:@[NSPasteboardTypeString]];
    restoring=true;
    NSInteger ours=[pb prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
    paste.token=ours;
    pendingPaste=paste;
    BOOL wrote=tracked && [pb writeObjects:@[promise]];
    if (!wrote && pb.changeCount==ours)
        wrote=[pb setString:payload forType:NSPasteboardTypeString];
    // Pasteboard calls can block. Revalidate before posting the key pair.
    enum Delivery result=Sent;
    if (!wrote || pb.changeCount!=ours) result=Clipboard;
    else if (!AXIsProcessTrusted()) result=Permission;
    else if (protectedInput()) result=Protected;
    else if (sessionHost && ![sessionHost isEqual:browserHost()]) result=Changed;
    else if (!sameSelection() || !stillFocused()) result=Changed;
    else if (modifiers_down()) result=Busy;
    else if (pb.changeCount!=ours) result=Clipboard;
    if (result==Sent) {
        CGEventSetFlags(down,kCGEventFlagMaskCommand);
        CGEventSetFlags(up,kCGEventFlagMaskCommand);
        CGEventPost(kCGHIDEventTap,down);
        CGEventPost(kCGHIDEventTap,up);
        paste.armed=YES;
        if (learnAt && !learnAt.rangeValue.length && oldLength>=0 && learnAt.rangeValue.location<=(NSUInteger)oldLength)
            followPaste(payload,learnAt.rangeValue.location,oldLength+payload.length);
        // Unread, eagerly materialized or unsupported promises still expire.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW,4*NSEC_PER_SEC),
                       dispatch_get_main_queue(),^{ [paste finish]; });
    } else [paste finish];
    CFRelease(down);
    CFRelease(up);
    return result;
}


void end_edit(void) {
    editSource = nil;
    editRange = nil;
}
