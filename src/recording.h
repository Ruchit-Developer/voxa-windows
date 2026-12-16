static NSPopUpButton *keyPicker[3], *gesturePicker;
static NSTextField *shortcutNote,*homeKey,*homeGesture,*micGuide,*permissionGuide,*meterCaption;
static NSButton *testButton;
static NSProgressIndicator *meter;
static NSTimer *meterTimer;

static void showBindings(NSArray *values, NSInteger style) {
    for (NSInteger i=0;i<3;i++) [keyPicker[i] selectItemWithTag:[values[i] integerValue]];
    [gesturePicker selectItemAtIndex:style];
}

static void updateHomeKey(void) {
    homeKey.stringValue=bindingName([bindings[0] integerValue]);
    homeGesture.stringValue=gestureNames()[gesture];
}

static void applyBindings(void) {
    if (sessionBusy || primaryDown || toggleDown || replayDown) {
        shortcutNote.stringValue=@"Finish recording and release the keys first.";
        return;
    }
    NSArray *values=@[@(keyPicker[0].selectedTag),@(keyPicker[1].selectedTag),@(keyPicker[2].selectedTag)];
    if (!validBindings(values)) {
        shortcutNote.stringValue=@"Choose three different shortcuts.";
        return;
    }
    if (!installKeys(values)) {
        shortcutsReady=installKeys(bindings);
        shortcutNote.stringValue=@"Shortcut unavailable. Try another combination.";
        return;
    }
    shortcutsReady=YES;
    bindings=values;
    gesture=gesturePicker.indexOfSelectedItem;
    [prefs() setObject:bindings forKey:@"bindings"];
    [prefs() setInteger:gesture forKey:@"gesture"];
    updateShortcutMenu();
    updateHomeKey();
    updateStatus();
    shortcutNote.stringValue=@"Shortcuts saved";
}

static void buildShortcuts(NSView *v) {
    label(v,0,58,246,16,@"Recording gesture",Primary,YES);
    gesturePicker=[[NSPopUpButton alloc] initWithFrame:NSMakeRect(293,53,247,30) pullsDown:NO];
    [gesturePicker addItemsWithTitles:gestureNames()];
    [v addSubview:gesturePicker];
    paragraph(v,0,96,530,@"Hold and release to dictate, or use the same tap or double-tap to start and finish. Two taps must be within 380 ms.");
    NSArray *titles=@[@"Primary shortcut",@"Hands-free toggle",@"Replay last dictation"];
    for (int i=0;i<3;i++) {
        CGFloat y=163+55*i;
        label(v,0,y,280,15,titles[i],Primary,NO);
        NSPopUpButton *menu=[[NSPopUpButton alloc] initWithFrame:NSMakeRect(293,y-5,247,30) pullsDown:NO];
        if (!i) { [menu addItemWithTitle:@"Fn  /  Globe"]; menu.lastItem.tag=0; }
        for (int m=0;m<4;m++) {
            if (menu.numberOfItems) [menu.menu addItem:NSMenuItem.separatorItem];
            for (NSInteger k=0;k<(NSInteger)keyNames().count;k++) {
                NSInteger key=m*100+k+1;
                [menu addItemWithTitle:bindingName(key)];
                menu.lastItem.tag=key;
            }
        }
        keyPicker[i]=menu;
        [v addSubview:menu];
    }
    showBindings(bindings ?: defaultsForKeys(),gesture);
    label(v,0,329,280,15,@"Cancel recording",Primary,NO);
    label(v,306,329,220,15,@"Esc",Secondary,YES);
    box(v,NSMakeRect(0,369,540,1),Line,0);
    paragraph(v,0,386,535,@"For Fn  /  Globe, set “Press 🌐 key to” to “Do Nothing” in System Settings → Keyboard. Letter shortcuts use physical US key positions.");
    action(v,NSMakeRect(0,447,142,34),@"Use defaults",@selector(resetKeys:),0,Surface,Primary);
    action(v,NSMakeRect(383,447,157,34),@"Save shortcuts",@selector(saveKeys:),0,Accent,White);
    shortcutNote=label(v,0,494,540,13,shortcutsReady ? @"" : @"Shortcut conflict. Choose another combination.",Secondary,NO);
}

static void finishMeter(NSString *message) {
    [meterTimer invalidate];
    meterTimer=nil;
    stopMeter();
    testButton.title=@"Test input";
    meter.doubleValue=0;
    meterCaption.stringValue=@"Microphone check";
    micGuide.stringValue=message;
}

static void testInput(void) {
    if (testingMic) {finishMeter(@"Test stopped. No audio was saved."); return;}
    if (sessionBusy || !startMeter()) {
        micGuide.stringValue=sessionBusy ? @"Finish dictating before testing." :
            mic_allowed() ? @"Input unavailable. Choose another microphone in Settings." : @"Allow microphone access in Settings, then test again.";
        return;
    }
    testButton.title=@"Stop test";
    __block unsigned ticks=0, peak=0, active=0;
    micGuide.stringValue=@"Say “The quick brown fox jumps over the lazy dog.”";
    meterTimer=[NSTimer timerWithTimeInterval:0.1 repeats:YES block:^(__unused NSTimer *timer) {
        os_unfair_lock_lock(&audioLock);
        unsigned p=testPeak, frames=testFrames;
        testPeak=0;
        os_unfair_lock_unlock(&audioLock);
        peak=MAX(peak,p);
        if (p>=100) active++;
        meter.doubleValue=MIN(100.,sqrt(p/6000.)*100);
        ticks++;
        if (ticks%10==1) meterCaption.stringValue=[NSString stringWithFormat:@"Listening  ·  %u s",5-ticks/10];
        if (ticks>=50) {
            finishMeter(!frames ? @"No audio received. Reconnect the mic or change input." :
                !peak ? @"Silent input. Check the microphone mute switch." :
                peak>=32760 ? @"Clipping detected. Lower input volume or move back." :
                active<4 ? @"Very quiet. Move closer or raise the Mac’s input volume." :
                @"Good input level. You’re ready to dictate.");
        }
    }];
    [NSRunLoop.mainRunLoop addTimer:meterTimer forMode:NSRunLoopCommonModes];
}

static void buildRecording(NSView *v) {
    NSView *card=box(v,NSMakeRect(0,52,540,138),Surface,12);
    meterCaption=label(card,16,13,345,16,@"Microphone check",Primary,YES);
    testButton=action(card,NSMakeRect(407,10,116,32),@"Test input",@selector(testMic:),0,Accent,White);
    micGuide=label(card,16,54,510,13,@"Speak for five seconds. This checks levels without saving audio.",Secondary,NO);
    meter=[[NSProgressIndicator alloc] initWithFrame:NSMakeRect(16,94,505,18)];
    meter.indeterminate=NO;
    meter.maxValue=100;
    [card addSubview:meter];
    label(v,0,203,275,15,@"Playback during dictation",Primary,YES);
    NSPopUpButton *level=[[NSPopUpButton alloc] initWithFrame:NSMakeRect(292,196,248,30) pullsDown:NO];
    [level addItemsWithTitles:@[@"Keep current volume",@"Lower to 50%",@"Lower to 25%",@"Mute"]];
    NSInteger choice=[prefs() integerForKey:@"playbackLevel"];
    [level selectItemAtIndex:choice>=PlaybackNormal && choice<=PlaybackMute ? choice : PlaybackNormal];
    level.target=controller;
    level.action=@selector(playbackLevel:);
    [v addSubview:level];
    check(v,229,@"Pause Music and TV during dictation",@"pauseMedia");
    check(v,255,@"Show live transcription while recording",@"livePreview");
    check(v,281,@"Keep microphone warm for 5 seconds between dictations",@"keepWarm");
    label(v,19,304,520,13,@"The mic stays active. Voxa discards audio between recordings.",Secondary,NO);
    check(v,328,@"Add spaces around pasted text in Clean mode",@"smartSpacing");
    check(v,354,@"Copy only instead of automatically pasting",@"copyOnly");
    box(v,NSMakeRect(0,384,540,1),Line,0);
    label(v,0,400,340,16,@"Permission check",Primary,YES);
    permissionGuide=label(v,0,431,540,13,@"",Secondary,NO);
    action(v,NSMakeRect(0,469,155,34),@"Open settings  →",@selector(navigate:),Settings,Surface,Accent);
    action(v,NSMakeRect(165,469,246,34),@"Find app & open Accessibility",@selector(permission:),0,Surface,Accent);
}
