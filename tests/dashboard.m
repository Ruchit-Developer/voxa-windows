#define VOXA_TEST_PREVIEW
#include "../src/mac.m"
#include <assert.h>
bool voxa_post_paste(void *context, bool (*check)(void *)) { abort(); }
void voxa_event(int code) { (void)code; }
void voxa_audio(void *sink,const int16_t *pcm,size_t count) { (void)sink;(void)pcm;(void)count; }

bool preview_output(const char *input,const char *json,int stage) {
    assert(!strcmp(input,"blue sky"));
    assert(strstr(json,"Be concise"));
    NSDictionary *options=[NSJSONSerialization JSONObjectWithData:[@(json) dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil];
    int report=0;
    char *out=run_workflow("Blue sky.",[options[@"workflow"] UTF8String],stage==WorkflowOnly,&report);
    assert(out && (report & WorkflowDone));
    output_preview_ready(out,true,report);
    free(out);
    return true;
}

static BOOL hasLabel(NSView *view, NSString *title) {
    if ([view isKindOfClass:NSTextField.class] && [[(NSTextField *)view stringValue] isEqual:title]) return YES;
    for (NSView *child in view.subviews) if (hasLabel(child,title)) return YES;
    return NO;
}

static void snapshot(NSString *name) {
    [dashboard display];
    NSView *v=dashboard.contentView;
    NSBitmapImageRep *rep=[v bitmapImageRepForCachingDisplayInRect:v.bounds];
    [v cacheDisplayInRect:v.bounds toBitmapImageRep:rep];
    assert([[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}]
        writeToFile:[@"target/dashboard-" stringByAppendingString:name] atomically:YES]);
}
int main(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        shortcutsReady=YES;
        modelStatus=2;
        actions=[VoxaMenu new];
        installMainMenu();
        assert([NSApp.mainMenu.itemArray.firstObject.submenu.title isEqual:@"Voxa"]);
        assert([[[NSApp.mainMenu itemWithTitle:@"View"].submenu itemWithTitle:@"Dictionary"].keyEquivalent isEqual:@"3"]);
        assert([[[NSApp.mainMenu itemWithTitle:@"Edit"].submenu itemWithTitle:@"Paste"].keyEquivalent isEqual:@"v"]);
        cleanup_state(true);
        buildDashboard();
        showPage(Models);
        assert(hasLabel(pages[Models],@"Hex CleanupTagger v3.1"));
        assert(speechPicker.numberOfItems==4 && languagePicker.numberOfItems==1);
        assert([speechPicker.lastItem.title isEqual:@"Import GGUF…"]);
        pendingGGUF=@"/tmp/Local.gguf";
        model_state(1);
        assert(speech_index()==CustomSpeech && [speechName() isEqual:@"Local.gguf"]);
        assert(!pendingGGUF && [customPath() isEqual:@"/tmp/Local.gguf"]);
        assert(speechPicker.indexOfSelectedItem==3 && [removeButton.title isEqual:@"Forget GGUF…"]);
        pendingGGUF=@"/tmp/broken.gguf";
        custom_error("Unsupported GGUF");
        assert([customPath() isEqual:@"/tmp/Local.gguf"] && [modelLabel.stringValue isEqual:@"Unsupported GGUF"]);
        model_state(3);
        assert(!customPath() && speech_index()==0 && speechPicker.numberOfItems==4);
        model_state(2);
        speech_memory(true);
        assert(unloadButton.enabled && fileButton.enabled);
        speech_memory(false);
        assert(!unloadButton.enabled && fileButton.enabled);
        speech_memory(true);
        assert(limitPicker.selectedItem.representedObject && agePicker.numberOfItems==5);
        assert(languageCodes().count>30);
        puts("Memory and model controls passed");
        assert([taggerLabel.stringValue hasPrefix:@"Ready"]);
        cleanup_state(false);
        updateStatus();
        assert([taggerLabel.stringValue hasPrefix:@"Using cleanup rules"]);
        cleanup_state(true);
        updateStatus();
        assert(hasLabel(pages[Home],@"Fn"));
        assert([keyPicker[0].title isEqual:@"Fn  /  Globe"]);
        for (int size=0;size<2;size++) {
            if (size) [dashboard setContentSize:dashboard.minSize];
            for (int i=0;i<SectionCount;i++) {
                [navigation[i] performClick:nil];
                assert(!pages[i].hidden);
                for (NSView *view in pages[i].subviews) {
                    assert(NSMaxY(view.frame)<=pages[i].bounds.size.height+1);
                }
                snapshot([NSString stringWithFormat:@"%d-%d.png",size,i]);
            }
        }
        showPage(MeetingsPage);
        meetingLabels.state=NSControlStateValueOn;
        meetingBusy=YES;
        meeting_update(1,"Recording");
        assert(meetingLive && [meetingButton.title isEqual:@"Stop meeting"]);
        NSDictionary *turn=@{@"speaker":@1,@"start_ms":@61000,@"text":@"We agreed to launch."};
        NSDictionary *notes=@{@"turns":@[turn],@"summary":@"Decisions", @"seconds":@63};
        NSString *json=[[NSString alloc] initWithData:[NSJSONSerialization dataWithJSONObject:turn options:0 error:nil] encoding:NSUTF8StringEncoding];
        meeting_update(2,json.UTF8String);
        assert([meetingBody.string containsString:@"01:01  Speaker 1"]);
        json=[[NSString alloc] initWithData:[NSJSONSerialization dataWithJSONObject:notes options:0 error:nil] encoding:NSUTF8StringEncoding];
        meeting_update(3,json.UTF8String);
        assert(!meetingLive && !meetingBusy && !updateIdle() && [meetingBody.string isEqual:@"Decisions"]);
        speakerNames[@1]=@"Sam";
        assert([fullNotes() containsString:@"Sam"]);
        snapshot(@"notes.png");
        resetMeeting();renderMeeting();
        assert(updateIdle() && !saveNotes.enabled);
        checkLocalBuild(YES);
        assert([updateNote.stringValue containsString:@"No newer"]);
        NSSegmentedControl *tabs=[NSSegmentedControl new];
        tabs.segmentCount=2;
        tabs.selectedSegment=1;
        [controller meetingTab:tabs];
        snapshot(@"integrations.png");
        puts("Meeting controls and idle update checks passed");
        showPage(OutputPage);
        assert([[[NSApp.mainMenu itemWithTitle:@"View"].submenu itemWithTitle:@"Output"].keyEquivalent isEqual:@"0"]);
        assert(modeNames().count==7);
        outputNav.selectedSegment=1;
        [controller outputTab:outputNav];
        snapshot(@"workflows.png");
        assert(!scriptAllowed && [disabledSteps containsObject:@"typescript"]);
        flowName.stringValue=@"Test workflow";
        instructions.string=@"Be concise";
        localRules.string=@"blue => green";
        layout.string=@"Update";
        [controller saveFlow:nil];
        assert([flowNote.stringValue containsString:@"{text}"]);
        layout.string=@"Update\n{text}";
        [controller saveFlow:nil];
        NSString *key=workflow.selectedItem.representedObject;
        assert(key && [testMode.selectedItem.representedObject isEqual:key]);
        outputNav.selectedSegment=2;
        [controller outputTab:outputNav];
        snapshot(@"websites.png");
        siteName.stringValue=@"https://docs.example.com/path?query";
        [siteChoice selectItemAtIndex:[siteChoice indexOfItemWithRepresentedObject:key]];
        NSButton *button=[NSButton new];
        button.tag=0;
        [controller changeSite:button];
        assert([outputChoice(prefs(),nil,@"docs.example.com") isEqual:key]);
        button.tag=1;
        [controller changeSite:button];
        assert(![prefs() dictionaryForKey:@"siteModes"].count);
        outputNav.selectedSegment=0;
        [controller outputTab:outputNav];
        sampleInput.string=@"um blue sky";
        NSInteger count=[prefs() integerForKey:@"count"];
        [controller tryOutput:nil];
        assert(!runButton.enabled);
        NSDate *timeout=[NSDate dateWithTimeIntervalSinceNow:3];
        while (!runButton.enabled && timeout.timeIntervalSinceNow>0)
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.03]];
        assert(runButton.enabled && [sampleResult.string isEqual:@"Update\nGreen sky."]);
        assert([prefs() integerForKey:@"count"]==count && ![prefs() arrayForKey:@"history"]);
        // Editing the steps must survive saving and selecting the workflow again.
        stepPanel=[[VoxaPage alloc] initWithFrame:NSMakeRect(0,0,360,editingSteps.count*40)];
        drawSteps();
        NSButton *style=stepPanel.subviews[3*3];
        style.state=NSControlStateValueOff;
        [controller toggleStep:style];
        [controller moveStep:stepPanel.subviews[4*3+1]];
        [controller moveStep:stepPanel.subviews[3*3+1]];
        stepPanel=nil;
        layout.string=@"blue {text}";
        [controller saveFlow:nil];
        reloadOutput();
        [workflow selectItemAtIndex:[workflow indexOfItemWithRepresentedObject:key]];
        showFlow();
        assert([editingSteps[2] isEqual:@"template"] && [disabledSteps containsObject:@"style"]);
        [testMode selectItemAtIndex:[testMode indexOfItemWithRepresentedObject:key]];
        [controller tryOutput:nil];
        timeout=[NSDate dateWithTimeIntervalSinceNow:3];
        while (!runButton.enabled && timeout.timeIntervalSinceNow>0)
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.03]];
        assert(runButton.enabled && [sampleResult.string isEqual:@"green green sky."]);
        scriptDraft=@"function transform(text: string) { return text.trim() }";
        scriptAllowed=YES;
        [disabledSteps removeObject:@"typescript"];
        [controller saveFlow:nil];
        assert(stepEnabled(flowFor(prefs(),key),@"typescript") && [scriptDraft containsString:@"trim"]);
        // This native-only test binary intentionally has no Node bridge.
        [controller tryOutput:nil];
        timeout=[NSDate dateWithTimeIntervalSinceNow:3];
        while (!runButton.enabled && timeout.timeIntervalSinceNow>0)
            [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.03]];
        assert([sampleResult.string isEqual:@"green green sky."] && [testNote.stringValue containsString:@"unavailable"]);
        [testMode selectItemAtIndex:LiteralMode];
        [controller tryOutput:nil];
        assert([sampleResult.string isEqual:@"um blue sky"]);
        [prefs() removeObjectForKey:@"workflows"];
        [prefs() removeObjectForKey:@"siteModes"];
        puts("Workflow editor and output preview checks passed");
        showPage(Home);
        assert(feed.documentView.subviews.count==1);
        NSString *longText=[@"A longer dictation with multiple sentences. " stringByPaddingToLength:550 withString:@"More words here. " startingAtIndex:0];
        [prefs() registerDefaults:@{@"history":@[@{@"date":NSDate.date,@"text":@"A short transcript."},
            @{@"date":[NSDate dateWithTimeIntervalSinceNow:-86400],@"text":longText}]}];
        renderFeed();
        assert(feed.documentView.subviews.count==12);
        snapshot(@"history.png");
        search.stringValue=@"SHORT";
        renderFeed();
        assert(feed.documentView.subviews.count==6);
        showPage(Dictionary);
        showPage(Home);
        assert([search.stringValue isEqual:@"SHORT"] && feed.documentView.subviews.count==6);
        search.stringValue=@"missing";
        renderFeed();
        assert(feed.documentView.subviews.count==1);
        puts("Dashboard checks passed");
    }
}
