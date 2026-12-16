// The GUI, CLI and MCP entry points all use the same Rust meeting engine.
static NSMenuItem *stopMeetingItem;
static NSView *meetingPane,*integrationPane;
static NSButton *systemAudio;
static BOOL sharingAudio;
static NSButton *meetingButton,*meetingImport,*meetingLabels,*nameButton,*saveNotes,*copyNotes,*clearNotes;
static NSTextField *meetingNote,*updateNote;
static NSTextView *meetingBody;
static NSSegmentedControl *meetingView;
static NSString *meetingPath,*meetingSummary,*meetingWarning,*runningBuild;
static NSMutableArray *meetingTurns;
static NSMutableDictionary *speakerNames;
static NSTimeInterval meetingStart,processingStart;
static BOOL stoppingMeeting,checkingUpdate;
char *meeting_file(void) {return meetingPath ? strdup(meetingPath.fileSystemRepresentation) : NULL;}
bool label_speakers(void) {return meetingLabels.state==NSControlStateValueOn;}

static void remoteStatus(NSString *message) {
    sharingAudio=!message;
    if (message) meetingWarning=message;
    meetingNote.stringValue=message ?: @"Recording microphone and Mac audio";
}
static void endSources(void) {
    stopRemote();
    sharingAudio=NO;
    systemAudio.state=NSControlStateValueOff;
}
static NSString *turnLine(NSDictionary *turn) {
    NSInteger seconds=[turn[@"start_ms"] integerValue]/1000;
    NSNumber *speaker=turn[@"speaker"];
    NSString *name=@"";
    if ([speaker isKindOfClass:NSNumber.class])
        name=speakerNames[speaker] ?: [NSString stringWithFormat:@"Speaker %@",speaker];
    return [NSString stringWithFormat:@"%02ld:%02ld  %@%@%@",seconds/60,seconds%60,name,name.length ? @"  ·  " : @"",turn[@"text"]];
}
static NSString *meetingText(void) {
    NSMutableArray *lines=[NSMutableArray array];
    for (NSDictionary *turn in meetingTurns) [lines addObject:turnLine(turn)];
    return [lines componentsJoinedByString:@"\n\n"];
}
static NSString *fullNotes(void) {
    return [NSString stringWithFormat:@"%@%@Transcript\n%@",meetingSummary ?: @"",meetingSummary.length ? @"\n\n" : @"",meetingText()];
}
static void renderMeeting(void) {
    BOOL has=meetingTurns.count>0;
    meetingButton.title=meetingLive ? @"Stop meeting" : meetingBusy ? @"Cancel" : @"Start meeting";
    ((VoxaButton *)meetingButton).fill=meetingLive ? Destructive : Accent;
    meetingButton.enabled=!stoppingMeeting;
    systemAudio.enabled=meetingImport.enabled=meetingLabels.enabled=!meetingBusy;
    nameButton.enabled=has && !meetingBusy && [[meetingTurns valueForKey:@"speaker"] filteredArrayUsingPredicate:[NSPredicate predicateWithFormat:@"SELF != %@",NSNull.null]].count>0;
    saveNotes.enabled=copyNotes.enabled=clearNotes.enabled=has && !meetingBusy;
    [meetingView setEnabled:meetingSummary.length>0 forSegment:1];
    meetingBody.string=meetingView.selectedSegment==1 ? meetingSummary ?: @"" : meetingText();
    meetingBody.textColor=ink(Primary);
    if (meetingBusy && has) [meetingBody scrollRangeToVisible:NSMakeRange(meetingBody.string.length,0)];
    stopMeetingItem.hidden=!meetingLive;
    item.button.title=meetingLive ? @"● Voxa REC" : @"Voxa";
    refreshModel();
    updateStatus();
}
static void resetMeeting(void) {
    meetingTurns=[NSMutableArray array];
    speakerNames=[NSMutableDictionary dictionary];
    meetingSummary=meetingWarning=nil;
    meetingView.selectedSegment=0;
}
static BOOL canReplaceMeeting(void) {
    if (!meetingTurns.count) return YES;
    NSAlert *alert=[NSAlert new];
    alert.messageText=@"Clear these meeting notes?";
    alert.informativeText=@"Save a copy first if you want to keep them. Saved history is unaffected.";
    [alert addButtonWithTitle:@"Cancel"];
    [alert addButtonWithTitle:@"Clear"];
    return [alert runModal]==NSAlertSecondButtonReturn;
}
static void beginMeeting(NSString *path) {
    if (meetingBusy || importBusy || sessionBusy || testingMic || modelStatus>2 || !modelStatus) {
        meetingNote.stringValue=@"Finish other work or verify your speech model in Models.";return;
    }
    if (!path && !mic_allowed()) {microphone();meetingNote.stringValue=@"Allow microphone access, then start again.";return;}
    if (!canReplaceMeeting()) return;
    resetMeeting();
    meetingPath=path;
    processingStart=NSProcessInfo.processInfo.systemUptime;
    meetingBusy=YES;
    meetingNote.stringValue=label_speakers() ? @"Preparing local models… First use may download 139 MB." : @"Preparing speech model…";
    renderMeeting();
    voxa_event(22);
}
static void finishMeeting(void) {
    if (!meetingBusy || stoppingMeeting) return;
    stoppingMeeting=YES;
    BOOL finishing=meetingLive;
    meetingLive=NO;
    endSources();
    meetingNote.stringValue=finishing ? @"Finishing transcription…" : @"Cancelling…";
    renderMeeting();
    voxa_event(finishing ? 23 : 24);
}
void meeting_update(int code,const char *message) {
    NSString *text=[NSString stringWithUTF8String:message];
    if (code==4) {meetingWarning=text;return;}
    if (code==1) {
        if (stoppingMeeting) {voxa_event(24);return;}
        meetingLive=YES;
        meetingStart=NSProcessInfo.processInfo.systemUptime;
        meetingNote.stringValue=@"Recording  ·  00:00";
        if (systemAudio.state==NSControlStateValueOn) startRemote();
    } else if (code==2 || code==3) {
        NSDictionary *data=[NSJSONSerialization JSONObjectWithData:[text dataUsingEncoding:NSUTF8StringEncoding] options:0 error:NULL];
        if (code==2) {
            [meetingTurns addObject:data];
            NSString *line=[NSString stringWithFormat:@"%@%@",meetingTurns.count>1 ? @"\n\n" : @"",turnLine(data)];
            [meetingBody.textStorage appendAttributedString:[[NSAttributedString alloc] initWithString:line attributes:@{
                NSFontAttributeName:[NSFont systemFontOfSize:14],NSForegroundColorAttributeName:ink(Primary)}]];
            [meetingBody scrollRangeToVisible:NSMakeRange(meetingBody.string.length,0)];
            if (meetingPath) meetingNote.stringValue=[NSString stringWithFormat:@"Processing file  ·  %lu turns",meetingTurns.count];
            return;
        } else {
            meetingTurns=[data[@"turns"] mutableCopy];
            meetingSummary=data[@"summary"];
            double seconds=[data[@"seconds"] doubleValue];
            // Keep capture warnings visible without implying the mic is still live.
            NSString *warning=[meetingWarning stringByReplacingOccurrencesOfString:@"Recording the microphone only."
                                                                       withString:@"Mic only."];
            meetingNote.stringValue=warning.length ? [@"Finished  ·  " stringByAppendingString:warning] :
                [NSString stringWithFormat:@"Finished  ·  %.1f min  ·  %lu turns",seconds/60.,meetingTurns.count];
            meetingView.selectedSegment=1;
            if ([prefs() boolForKey:@"saveHistory"]) {
                saveTranscript(prefs(),fullNotes(),nil,@"",seconds,meetingPath ? NSProcessInfo.processInfo.systemUptime-processingStart : -1,0,YES);
                refreshActivity();
            }
        }
    } else {
        if ([text isEqual:@"Cancelled"]) {
            // Failed microphone startup also cancels the worker.
            text=meetingWarning ?: text;
            resetMeeting();
        }
        meetingNote.stringValue=text;
    }
    if (code==3 || code<0) {
        endSources();
        meetingLive=meetingBusy=stoppingMeeting=NO;
        lastSpeechUse=NSProcessInfo.processInfo.systemUptime;
        meetingPath=nil;
    }
    renderMeeting();
}

// Local builds are installed atomically by build.sh. Only relaunch from the
// existing bundle path after verifying the newer build and releasing shortcuts.
static BOOL updateIdle(void) {
    return !meetingBusy && !importBusy && !sessionBusy && !testingMic && !dashboard.attachedSheet &&
        !meetingTurns.count && !restoring && (!runButton || runButton.enabled) && (modelStatus!=0);
}
static void checkLocalBuild(BOOL manual) {
    if (checkingUpdate) return;
    if (!updateIdle()) {updateNote.stringValue=@"Finish active work and clear meeting notes before restarting.";return;}
    NSString *bundle=NSBundle.mainBundle.bundlePath;
    NSDictionary *disk=[NSDictionary dictionaryWithContentsOfFile:[bundle stringByAppendingPathComponent:@"Contents/Info.plist"]];
    if (![disk[@"CFBundleIdentifier"] isEqual:@"sh.codework.voxa"] ||
        ![disk[@"CFBundleExecutable"] isEqual:@"voxa"] || [disk[@"CFBundleVersion"] longLongValue]<=runningBuild.longLongValue) {
        if (manual) updateNote.stringValue=@"No newer local build found.";
        return;
    }
    checkingUpdate=YES;
    NSTask *verify=[NSTask new];
    verify.executableURL=[NSURL fileURLWithPath:@"/usr/bin/codesign"];
    verify.arguments=@[@"--verify",@"--strict",bundle];
    verify.terminationHandler=^(NSTask *done) {
        dispatch_async(dispatch_get_main_queue(),^{
            checkingUpdate=NO;
            if (done.terminationStatus) {updateNote.stringValue=@"Build verification failed.";return;}
            if (!updateIdle() || (!manual && (dashboard.visible || ![prefs() boolForKey:@"autoBuild"]))) return;
            NSTask *relaunch=[NSTask new];
            relaunch.executableURL=[NSURL fileURLWithPath:@"/bin/sh"];
            relaunch.arguments=@[@"-c",@"while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$2\"",
                @"voxa-relaunch",@(getpid()).stringValue,bundle];
            if ([relaunch launchAndReturnError:NULL]) [NSApp terminate:nil];
            else updateNote.stringValue=@"Relaunch failed. Reopen the local build.";
        });
    };
    if (![verify launchAndReturnError:NULL]) {checkingUpdate=NO;updateNote.stringValue=@"Unable to verify this build.";}
}
static void meetingsTick(void) {
    if (meetingLive) {
        NSInteger elapsed=NSProcessInfo.processInfo.systemUptime-meetingStart;
        NSString *source=sharingAudio ? @"Mic + Mac audio" : systemAudio.state ? @"Mic · Mac audio pending" : @"Mic";
        meetingNote.stringValue=meetingWarning ?: [NSString stringWithFormat:@"Recording  ·  %@  ·  %02ld:%02ld  ·  %lu turns",source,elapsed/60,elapsed%60,meetingTurns.count];
    }
    static NSInteger ticks;
    if (++ticks%30==0 && !dashboard.visible && [prefs() boolForKey:@"autoBuild"]) checkLocalBuild(NO);
}
@implementation VoxaController (Meetings)
- (void)meetingTab:(NSSegmentedControl *)sender {
    meetingPane.hidden=sender.selectedSegment!=0;
    integrationPane.hidden=!meetingPane.hidden;
}
- (void)showNotes:(id)sender {renderMeeting();}
- (void)meetingRecord:(id)sender {
    if (meetingBusy) finishMeeting();
    else beginMeeting(nil);
}
- (void)meetingOpen:(id)sender {
    NSOpenPanel *panel=NSOpenPanel.openPanel;
    panel.message=@"Choose a meeting recording you have permission to transcribe.";
    panel.allowsMultipleSelection=NO;
    [panel beginSheetModalForWindow:dashboard completionHandler:^(NSModalResponse result){
        if (result==NSModalResponseOK && panel.URL.isFileURL) beginMeeting(panel.URL.path);
    }];
}
- (void)renameVoices:(id)sender {
    NSAlert *alert=[NSAlert new];
    alert.messageText=@"Name the speakers";
    alert.informativeText=@"Labels are estimates. Names apply to these notes and future exports only.";
    NSView *v=[[VoxaPage alloc] initWithFrame:NSMakeRect(0,0,320,155)];
    NSMutableArray *fields=[NSMutableArray array];
    for (int i=1;i<=4;i++) {
        NSTextField *f=outputField(v,(i-1)*38,318,[NSString stringWithFormat:@"Speaker %d",i]);
        f.stringValue=speakerNames[@(i)] ?: @"";
        [fields addObject:f];
    }
    alert.accessoryView=v;
    [alert addButtonWithTitle:@"Apply"];[alert addButtonWithTitle:@"Cancel"];
    if ([alert runModal]!=NSAlertFirstButtonReturn) return;
    [speakerNames removeAllObjects];
    NSInteger i=1;
    for (NSTextField *f in fields) {
        if (f.stringValue.length) speakerNames[@(i)]=f.stringValue;
        i++;
    }
    meetingView.selectedSegment=0;
    renderMeeting();
}
- (void)exportMeeting:(NSButton *)sender {
    if (!sender.tag) {copy_text(fullNotes().UTF8String);return;}
    NSSavePanel *save=NSSavePanel.savePanel;
    save.nameFieldStringValue=@"Meeting notes.txt";
    [save beginSheetModalForWindow:dashboard completionHandler:^(NSModalResponse result) {
        if (result==NSModalResponseOK) meetingNote.stringValue=[fullNotes() writeToURL:save.URL atomically:YES encoding:NSUTF8StringEncoding error:NULL] ? @"Notes saved." : @"Save failed.";
    }];
}
- (void)clearMeeting:(id)sender {
    if (!canReplaceMeeting()) return;
    resetMeeting();meetingNote.stringValue=@"Ready";renderMeeting();
}
- (void)checkBuild:(id)sender {checkLocalBuild(YES);}
- (void)copyIntegration:(NSButton *)sender {
    NSString *path=NSBundle.mainBundle.executablePath;
    NSString *quoted=[NSString stringWithFormat:@"'%@'",[path stringByReplacingOccurrencesOfString:@"'" withString:@"'\\''"]];
    NSString *payload=sender.tag==1 ? [quoted stringByAppendingString:@" serve"] : [quoted stringByAppendingString:@" --help"];
    if (sender.tag==2) {
        NSData *json=[NSJSONSerialization dataWithJSONObject:@{@"mcpServers":@{@"voxa":@{@"command":path,@"args":@[@"mcp"]}}}
            options:NSJSONWritingPrettyPrinted error:NULL];
        payload=[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding];
    }
    updateNote.stringValue=copy_text(payload.UTF8String) ? @"Copied to clipboard." : @"Copy failed. Try again.";
}
@end
static void buildMeetings(NSView *page) {
    NSSegmentedControl *tabs=[NSSegmentedControl segmentedControlWithLabels:@[@"Meeting notes",@"Integrations & updates"]
        trackingMode:NSSegmentSwitchTrackingSelectOne target:controller action:@selector(meetingTab:)];
    tabs.frame=NSMakeRect(-2,47,544,30);tabs.selectedSegment=0;
    [page addSubview:tabs];
    meetingPane=box(page,NSMakeRect(0,91,540,438),0,0);
    integrationPane=box(page,meetingPane.frame,0,0);
    integrationPane.hidden=YES;
    NSView *v=meetingPane;
    meetingButton=action(v,NSMakeRect(0,0,164,35),@"Start meeting",@selector(meetingRecord:),0,Accent,White);
    meetingImport=action(v,NSMakeRect(175,0,140,35),@"Open audio…",@selector(meetingOpen:),0,Surface,Primary);
    meetingLabels=check(v,49,@"Label up to 4 speakers  ·  139 MB",@"meetingLabels");
    systemAudio=[NSButton checkboxWithTitle:@"Include Mac audio this time" target:nil action:NULL];
    systemAudio.frame=NSMakeRect(285,47,255,24);
    [v addSubview:systemAudio];
    paragraph(v,0,80,540,@"Get consent first. Uses your microphone and, if selected, audio from other apps. History settings apply. Audio stays on this Mac.");
    meetingNote=label(v,0,130,540,13,@"Ready  ·  Select a speech model in Models",Accent,YES);
    meetingView=[NSSegmentedControl segmentedControlWithLabels:@[@"Transcript",@"Summary"] trackingMode:NSSegmentSwitchTrackingSelectOne target:controller action:@selector(showNotes:)];
    meetingView.frame=NSMakeRect(-2,159,305,30);
    [v addSubview:meetingView];
    nameButton=action(v,NSMakeRect(374,157,166,31),@"Name speakers…",@selector(renameVoices:),0,Surface,Accent);
    meetingBody=outputEditor(v,199,185);meetingBody.editable=NO;
    copyNotes=action(v,NSMakeRect(0,399,120,34),@"Copy notes",@selector(exportMeeting:),0,Accent,White);
    saveNotes=action(v,NSMakeRect(130,399,117,34),@"Save as…",@selector(exportMeeting:),1,Surface,Primary);
    clearNotes=action(v,NSMakeRect(442,399,98,34),@"Clear",@selector(clearMeeting:),0,Surface,Destructive);
    resetMeeting();
    renderMeeting();
    v=integrationPane;
    NSArray *titles=@[@"Command line",@"Local HTTP API",@"MCP server"];
    NSArray *hints=@[@"Run cleanup, transcription and summaries from Terminal.",
        @"Start manually on the private ~/.voxa/api.sock socket.",
        @"Add the configuration to a compatible local client."];
    for (NSInteger i=0;i<3;i++){
        CGFloat y=90*i;
        label(v,0,y+2,345,16,titles[i],Primary,YES);
        label(v,0,y+36,540,13,hints[i],Secondary,NO);
        action(v,NSMakeRect(371,y,169,30),i==2 ? @"Copy MCP config" : @"Copy command",@selector(copyIntegration:),i,Surface,Accent);
        box(v,NSMakeRect(0,y+71,540,1),Line,0);
    }
    check(v,272,@"Automatically restart for newer local builds",@"autoBuild");
    paragraph(v,0,303,540,@"Checks this app’s local build every 30 seconds while hidden and idle. Restart clears replay. Save and clear meeting notes first.");
    action(v,NSMakeRect(0,361,196,34),@"Check & restart if newer",@selector(checkBuild:),0,Accent,White);
    updateNote=label(v,0,405,540,13,@"Local builds only. No update service or account required.",Secondary,NO);
    runningBuild=NSBundle.mainBundle.infoDictionary[@"CFBundleVersion"];
}
