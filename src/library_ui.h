static NSTextField *latencyNote,*modelGuide;
static NSPopUpButton *agePicker,*limitPicker;
static void refreshLanguages(void) {
    [languagePicker removeAllItems];
    NSLocale *locale=[NSLocale localeWithLocaleIdentifier:@"en"];
    for (NSString *code in languageCodes()) {
        if (!speech_index() && ![code isEqual:@"en"]) continue;
        [languagePicker addItemWithTitle:code.length ? [locale localizedStringForLanguageCode:code] ?: code : @"Detect language"];
        languagePicker.lastItem.representedObject=code;
    }
    NSInteger i=[languagePicker indexOfItemWithRepresentedObject:[prefs() stringForKey:@"speechLanguage"] ?: @""];
    [languagePicker selectItemAtIndex:MAX(0,i)];
    if (speech_index()==CustomSpeech) {
        modelGuide.stringValue=@"External GGUF · Keep the file in place. Choose a compatible language.";
        return;
    }
    modelGuide.stringValue=speech_index() ? @"Transcribes after release. Non-English speech skips English cleanup." :
        @"English with live preview. Verify checks Voxa’s copy, then Hex’s.";
}
static void refreshSpeechPicker(void) {
    [speechPicker removeAllItems];
    [speechPicker addItemsWithTitles:@[@"Parakeet Unified EN  ·  731 MB",@"Whisper Base  ·  148 MB",@"Whisper Small  ·  488 MB"]];
    if (customPath().length) {
        [speechPicker addItemWithTitle:[@"Local · " stringByAppendingString:customPath().lastPathComponent]];
        speechPicker.lastItem.toolTip=customPath();
    }
    [speechPicker addItemWithTitle:@"Import GGUF…"];
    [speechPicker selectItemAtIndex:speech_index()==CustomSpeech ? 3 : speech_index()];
    refreshLanguages();
}
static void chooseGGUF(void) {
    NSOpenPanel *panel=NSOpenPanel.openPanel;
    panel.message=@"Choose a trusted Parakeet or Whisper GGUF. Voxa reads the file in place.";
    panel.canChooseDirectories=NO;
    panel.allowsMultipleSelection=NO;
    [panel beginSheetModalForWindow:dashboard completionHandler:^(NSModalResponse response) {
        if (response!=NSModalResponseOK || !panel.URL.isFileURL) return;
        if (sessionBusy || meetingBusy || importBusy || !modelStatus) return;
        pendingGGUF=panel.URL.path;
        model_state(0);
        voxa_event(14);
    }];
}

static void showTranscript(NSDictionary *entry) {
    NSAlert *alert=[NSAlert new];
    alert.messageText=[entry[@"file"] boolValue] ? @"Audio transcript" : @"Dictation details";
    if (entry[@"model"]) {
        double decode=[entry[@"decode"] doubleValue],cleanup=[entry[@"cleanup"] doubleValue];
        alert.informativeText=[NSString stringWithFormat:@"%@  ·  %@  ·  %.1f s audio\n%@",
            entry[@"model"],[entry[@"language"] length] ? entry[@"language"] : @"Auto",[entry[@"seconds"] doubleValue],
            decode<0 ? @"Live meeting" : [entry[@"file"] boolValue] ? [NSString stringWithFormat:@"Processed in %.2f s",decode] :
            [NSString stringWithFormat:@"Final transcription %.0f ms   ·   Cleanup %.0f ms",decode*1000,cleanup*1000]];
    } else alert.informativeText=@"Saved before processing times were recorded.";
    NSView *v=[[VoxaPage alloc] initWithFrame:NSMakeRect(0,0,540,340)];
    label(v,0,0,540,14,@"Raw transcript",Primary,YES);
    NSTextView *raw=outputEditor(v,26,127);
    raw.editable=NO;
    raw.string=entry[@"raw"] ?: @"Raw text wasn’t saved for this entry.";
    label(v,0,177,540,14,@"Final text",Primary,YES);
    NSTextView *clean=outputEditor(v,204,133);
    clean.string=entry[@"text"];
    clean.editable=NO;
    alert.accessoryView=v;
    [alert addButtonWithTitle:@"Done"];
    [alert addButtonWithTitle:@"Copy final"];
    if (entry[@"raw"]) [alert addButtonWithTitle:@"Copy raw"];
    [alert beginSheetModalForWindow:dashboard completionHandler:^(NSModalResponse result) {
        if (result==NSAlertSecondButtonReturn) copy_text(clean.string.UTF8String);
        if (result==NSAlertThirdButtonReturn) copy_text(raw.string.UTF8String);
    }];
}
void import_result(const char *raw,const char *cleaned,const char *language,double seconds,double elapsed) {
    importBusy=NO;
    importPath=nil;
    lastSpeechUse=NSProcessInfo.processInfo.systemUptime;
    refreshModel();
    updateStatus();
    if (import_cancelled()) {modelLabel.stringValue=@"Import cancelled";return;}
    if (!raw) {modelLabel.stringValue=[NSString stringWithUTF8String:cleaned];return;}
    NSString *original=[NSString stringWithUTF8String:raw],*lang=[NSString stringWithUTF8String:language];
    NSString *text=[NSString stringWithUTF8String:cleaned];
    if ([lang isEqual:@"en"]) {
        NSMutableArray *lines=[NSMutableArray array];
        for (NSString *line in [text componentsSeparatedByString:@"\n"])
            [lines addObject:completeOutput(line,CleanMode,nil)];
        text=[lines componentsJoinedByString:@"\n"];
    }
    saveTranscript(prefs(),text,original,lang,seconds,elapsed,0,YES);
    refreshActivity();
    [dashboard makeKeyAndOrderFront:nil];
    showTranscript(@{@"text":text,@"raw":original,@"language":lang,@"model":speechName(),
        @"file":@YES,@"seconds":@(seconds),@"decode":@(elapsed)});
}
static void historyPolicy(NSPopUpButton *p,NSArray *titles,NSArray *values,NSString *key,NSInteger fallback) {
    [p addItemsWithTitles:titles];
    for (NSInteger i=0;i<p.numberOfItems;i++) [p itemAtIndex:i].representedObject=values[i];
    NSInteger index=[p indexOfItemWithRepresentedObject:[prefs() objectForKey:key] ?: @(fallback)];
    [p selectItemAtIndex:MAX(0,index)];
    p.identifier=key;
}
@implementation VoxaController (Library)
- (void)chooseSpeech:(NSPopUpButton *)p {
    NSInteger index=p.indexOfSelectedItem;
    if (index==p.numberOfItems-1) {
        [p selectItemAtIndex:speech_index()==CustomSpeech ? 3 : speech_index()];
        chooseGGUF();
        return;
    }
    if (index==3) index=CustomSpeech;
    if (index==speech_index()) return;
    NSAlert *alert=[NSAlert new];
    alert.messageText=[@"Switch to " stringByAppendingString:p.title];
    alert.informativeText=@"Voxa verifies the model and downloads it if missing. Other installed models stay on disk.";
    if (index==CustomSpeech) alert.informativeText=@"Voxa will open the original local file.";
    [alert addButtonWithTitle:@"Switch"];
    [alert addButtonWithTitle:@"Cancel"];
    if ([alert runModal]!=NSAlertFirstButtonReturn || sessionBusy || importBusy || meetingBusy) {
        [p selectItemAtIndex:speech_index()==CustomSpeech ? 3 : speech_index()];return;
    }
    [prefs() setInteger:index forKey:@"speechModel"];
    refreshLanguages();
    model_state(0);
    voxa_event(14);
}
- (void)chooseLanguage:(NSPopUpButton *)p {
    [prefs() setObject:p.selectedItem.representedObject forKey:@"speechLanguage"];
}
- (void)unloadSpeech:(id)sender {voxa_event(20);}
- (void)transcribeFile:(id)sender {
    if (importBusy) {
        atomic_store(&cancelImport,true);
        refreshModel();
        updateStatus();
        return;
    }
    NSOpenPanel *panel=NSOpenPanel.openPanel;
    panel.message=@"Choose audio such as WAV, AIFF, M4A, MP3, FLAC or CAF.";
    panel.canChooseDirectories=NO;
    panel.allowsMultipleSelection=NO;
    [panel beginSheetModalForWindow:dashboard completionHandler:^(NSModalResponse result){
        if (result!=NSModalResponseOK || !panel.URL.isFileURL) return;
        if (sessionBusy || importBusy || (modelStatus!=1 && modelStatus!=2)) {
            modelLabel.stringValue=@"Busy. Choose the file again when ready.";return;
        }
        importPath=panel.URL.path;
        atomic_store(&cancelImport,false);
        importBusy=YES;
        refreshModel();
        updateStatus();
        voxa_event(21);
    }];
}
- (void)policy:(NSPopUpButton *)p {
    NSNumber *value=p.selectedItem.representedObject;
    if (p!=agePicker && p!=limitPicker) {
        [prefs() setObject:value forKey:p.identifier];
        lastSpeechUse=NSProcessInfo.processInfo.systemUptime;
        return;
    }
    NSInteger previous=[prefs() integerForKey:p.identifier] ?: (p==agePicker ? 0 : 50);
    if ((p==limitPicker ? value.integerValue<previous : value.integerValue && (!previous || value.integerValue<previous))
        && [prefs() arrayForKey:@"history"].count) {
        NSAlert *alert=[NSAlert new];
        alert.messageText=@"Shorten history retention?";
        alert.informativeText=@"Entries outside this limit will be deleted immediately.";
        [alert addButtonWithTitle:@"Cancel"];
        [alert addButtonWithTitle:@"Apply"];
        if ([alert runModal]!=NSAlertSecondButtonReturn) {
            [p selectItemAtIndex:[p indexOfItemWithRepresentedObject:@(previous)]];return;
        }
    }
    [prefs() setObject:value forKey:p.identifier];
    pruneHistory();
    renderFeed();
}
- (void)compareEntry:(NSButton *)button {
    NSArray *entries=[prefs() arrayForKey:@"history"];
    if ((NSUInteger)button.tag<entries.count) showTranscript(entries[button.tag]);
}
@end

static void buildLibrary(NSView *v) {
    label(v,0,55,300,15,@"Speech model",Primary,YES);
    label(v,324,55,216,15,@"Language",Primary,YES);
    speechPicker=outputPicker(v,0,82,310,@selector(chooseSpeech:));
    languagePicker=outputPicker(v,324,82,216,@selector(chooseLanguage:));
    modelGuide=label(v,0,122,540,13,@"",Secondary,NO);
    refreshSpeechPicker();
    modelLabel=label(v,0,151,540,14,@"",Accent,YES);
    verifyButton=action(v,NSMakeRect(0,185,153,34),@"Verify & Reload",@selector(model:),14,Accent,White);
    installButton=action(v,NSMakeRect(163,185,140,34),@"Install in Voxa",@selector(model:),15,Surface,Primary);
    removeButton=action(v,NSMakeRect(313,185,191,34),@"Remove Voxa Copy…",@selector(model:),16,Surface,Destructive);
    label(v,0,244,540,15,@"Speech model memory",Primary,YES);
    NSPopUpButton *idle=outputPicker(v,0,271,310,@selector(policy:));
    historyPolicy(idle,@[@"Keep loaded",@"Unload after 1 minute idle",@"Unload after 5 minutes idle",@"Unload after 15 minutes idle"],
        @[@0,@60,@300,@900],@"unloadAfter",0);
    unloadButton=action(v,NSMakeRect(324,270,148,32),@"Unload now",@selector(unloadSpeech:),0,Surface,Primary);
    box(v,NSMakeRect(0,323,540,1),Line,0);
    label(v,0,344,330,16,@"Audio transcription",Primary,YES);
    fileButton=action(v,NSMakeRect(367,341,173,34),@"Transcribe file…",@selector(transcribeFile:),0,Accent,White);
    paragraph(v,0,381,540,@"Uses the selected model locally. History settings apply. No automatic paste.");
    NSView *tagger=box(v,NSMakeRect(0,428,540,94),Surface,14);
    symbol(tagger,@"textformat",18,18,28,Accent);
    label(tagger,63,13,455,17,@"Hex CleanupTagger v3.1",Primary,YES);
    taggerLabel=label(tagger,63,48,455,14,@"",Accent,YES);
}

static void updateLatency(void) {
    double n=[prefs() integerForKey:@"timedCount"];
    double decode=[prefs() doubleForKey:@"decodeTotal"]*1000/MAX(1,n);
    double clean=[prefs() doubleForKey:@"cleanupTotal"]*1000/MAX(1,n);
    latencyNote.stringValue=n ? [NSString stringWithFormat:@"Finalization %.0f ms    ·    Cleanup %.0f ms    ·    Total %.0f ms",decode,clean,decode+clean] :
        @"Timing starts with your next completed dictation.";
}
