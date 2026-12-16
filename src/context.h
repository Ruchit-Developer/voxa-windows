// These AX reads stay on the main thread, scoped to the captured field. No
// document-wide AXValue read, clipboard polling, screenshots or key logging.
static NSTimer *correctionWatch;
static BOOL contextAllowed(NSString *key) {
    return sessionMode!=LiteralMode && [prefs() boolForKey:key] &&
        ![prefs() boolForKey:@"copyOnly"] && field && AXIsProcessTrusted() &&
        stillFocused() && !protectedInput();
}

static NSValue *axRange(CFStringRef attr) {
    CFTypeRef raw=NULL;
    AXUIElementCopyAttributeValue(field,attr,&raw);
    CFRange r;
    BOOL ok=raw && CFGetTypeID(raw)==AXValueGetTypeID() && AXValueGetValue(raw,kAXValueCFRangeType,&r)
        && r.location>=0 && r.length>=0 && r.location<=LONG_MAX-r.length;
    if (raw) CFRelease(raw);
    return ok ? [NSValue valueWithRange:NSMakeRange(r.location,r.length)] : nil;
}

static NSInteger fieldLength(void) {
    CFTypeRef raw=NULL;
    AXUIElementCopyAttributeValue(field,kAXNumberOfCharactersAttribute,&raw);
    NSNumber *n=CFBridgingRelease(raw);
    return [n isKindOfClass:NSNumber.class] ? n.integerValue : -1;
}

static NSString *readSlice(NSUInteger start, NSUInteger count) {
    if (!count || count>4096 || start>LONG_MAX-count) return nil;
    CFRange r=CFRangeMake(start,count);
    AXValueRef range=AXValueCreate(kAXValueCFRangeType,&r);
    if (!range) return nil;
    CFTypeRef raw=NULL;
    AXUIElementCopyParameterizedAttributeValue(field,kAXStringForRangeParameterizedAttribute,range,&raw);
    CFRelease(range);
    NSString *s=CFBridgingRelease(raw);
    return [s isKindOfClass:NSString.class] && s.length==count ? s : nil;
}

static NSArray *technicalTerms(NSString *text) {
    if (!text.length) return @[];
    NSMutableOrderedSet *terms=[NSMutableOrderedSet orderedSet];
    NSRegularExpression *pattern=[NSRegularExpression regularExpressionWithPattern:
        @"(?<!\\S)\\S*@\\S*|(?<![\\w@./-])([A-Za-z][A-Za-z0-9_-]{2,47})(?![\\w@/-])" options:0 error:NULL];
    for (NSTextCheckingResult *m in [pattern matchesInString:text options:0 range:NSMakeRange(0,text.length)]) {
        if ([m rangeAtIndex:1].location==NSNotFound) continue;
        NSString *w=[text substringWithRange:m.range];
        if ([w rangeOfString:@"[a-z][A-Z]|[A-Z]{2}[a-z]|^[A-Z]{3,8}$|[a-z]_[a-z]|[a-z]-[a-z]"
            options:NSRegularExpressionSearch].length) [terms addObject:w];
        if (terms.count>=64) break;
    }
    return terms.array;
}

// Use visible editor text and the window title, never other applications.
// Editors without range support can still supply their document title.
static NSArray *visibleVocabulary(void) {
    if (sessionMode!=DeveloperMode || !contextAllowed(@"screenTerms")) return @[];
    NSMutableString *visible=[NSMutableString string];
    if (targetWindow) {
        CFTypeRef raw=NULL;
        AXUIElementCopyAttributeValue(targetWindow,kAXTitleAttribute,&raw);
        NSString *title=CFBridgingRelease(raw);
        if ([title isKindOfClass:NSString.class] && title.length<512) [visible appendFormat:@"%@ ",title];
    }
    NSRange r=[axRange(kAXVisibleCharacterRangeAttribute) rangeValue];
    if (r.length) {
        NSUInteger start=r.location;
        NSValue *caret=axRange(kAXSelectedTextRangeAttribute);
        // A caret can sit just after the last visible character.
        NSUInteger pos=caret.rangeValue.location;
        if (r.length>4096 && caret && pos>=r.location && pos<=NSMaxRange(r))
            start=MIN(NSMaxRange(r)-4096,MAX(r.location+2048,pos)-2048);
        // Drop partial tokens at clipped edges without reading beyond the budget.
        NSString *slice=readSlice(start,MIN(r.length,4096)) ?: @"";
        if (start>r.location) slice=substitute(slice,@"^\\S+",@"");
        if (start+4096<NSMaxRange(r)) slice=substitute(slice,@"\\S+\\z",@"");
        [visible appendString:slice];
    }
    return technicalTerms(visible);
}

static NSString *optionsJSON(NSInteger mode,NSDictionary *flow,BOOL preview) {
    NSMutableOrderedSet *vocab=[NSMutableOrderedSet orderedSet];
    for (NSArray *pair in (stepEnabled(flow,@"dictionary") ? combinedRules(prefs(),mode) : @[])) {
        if ([pair[1] length]<=96) [vocab addObject:pair[1]];
    }
    NSData *snapshot=flow ? [NSJSONSerialization dataWithJSONObject:flow options:0 error:nil] : nil;
    NSDictionary *opts=@{@"vocabulary":vocab.array,@"screen":preview ? @[] : visibleVocabulary(),
        @"workflow":snapshot ? [[NSString alloc] initWithData:snapshot encoding:NSUTF8StringEncoding] : @"",
        @"has_instructions":@([flow[@"instructions"] length]>0),
        @"developer":@(mode==DeveloperMode),@"sound":@([prefs() boolForKey:@"soundAlike"]),
        @"spoken":@([prefs() boolForKey:@"spokenFormatting"])};
    NSData *data=[NSJSONSerialization dataWithJSONObject:opts options:0 error:nil];
    NSString *json=[[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    return json ?: @"{}";
}
char *cleanup_options(void) {
    return strdup(optionsJSON(sessionMode,sessionFlow,NO).UTF8String);
}

// Adapt only the paste, leaving replay and history independent of the editor.
static NSString *fitSentence(NSString *text, NSString *before, NSString *after) {
    NSString *left=[before stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
    NSString *right=[after stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceCharacterSet];
    // Unlike $, \z cannot match before a trailing line break.
    if ([left rangeOfString:@"[\\p{L}\\p{N},;]\\z" options:NSRegularExpressionSearch].length &&
        [text rangeOfString:@"^(The|A|An|This|That|My|Your|We|It|Is|Are|And|But|With|In|On|To|For|From|You|They|He|She|Our|Their)\\b"
                    options:NSRegularExpressionSearch].length) {
        text=[[[text substringToIndex:1] lowercaseString] stringByAppendingString:[text substringFromIndex:1]];
    }
    if (text.length>1 && [text hasSuffix:@"."] && ![text hasSuffix:@".."] &&
        [right rangeOfString:@"^[\\p{Ll},.:;!?)]" options:NSRegularExpressionSearch].length &&
        // Keep the last dot in U.S. or e.g. unless the editor already supplies it.
        ([right hasPrefix:@"."] ||
         ![text rangeOfString:@"\\b(?:\\p{L}\\.){2,}\\z" options:NSRegularExpressionSearch].length))
        text=[text substringToIndex:text.length-1];
    return text;
}

static NSString *contextualText(NSString *text) {
    if (editSource || sessionMode!=CleanMode || isTechnicalInput(text,sessionMode) ||
        !contextAllowed(@"nearbyText")) return text;
    NSValue *caret=axRange(kAXSelectedTextRangeAttribute);
    if (!caret || caret.rangeValue.length) return text;
    NSUInteger pos=caret.rangeValue.location;
    NSInteger length=fieldLength();
    if (length<0 || pos>(NSUInteger)length) return text;
    NSUInteger n=MIN(pos,96);
    return fitSentence(text,readSlice(pos-n,n) ?: @"",readSlice(pos,MIN(96,length-pos)) ?: @"");
}

// Only accept a single, closely related word change, with the rest of the
// pasted string unchanged. No sentence, code, address or numeric data is saved.
static BOOL closeSpelling(NSString *a,NSString *b) {
    if (a.length<3 || b.length<3 || a.length>32 || b.length>32 || [a isEqual:b]) return NO;
    if ([a rangeOfCharacterFromSet:NSCharacterSet.letterCharacterSet.invertedSet].length ||
        [b rangeOfCharacterFromSet:NSCharacterSet.letterCharacterSet.invertedSet].length) return NO;
    a=a.lowercaseString; b=b.lowercaseString;
    if (a.length>32 || b.length>32) return NO;
    NSInteger distance[33][33];
    for (NSUInteger i=0;i<=a.length;i++) distance[i][0]=i;
    for (NSUInteger j=0;j<=b.length;j++) distance[0][j]=j;
    for (NSUInteger i=1;i<=a.length;i++) for (NSUInteger j=1;j<=b.length;j++) {
        NSInteger cost=[a characterAtIndex:i-1]!=[b characterAtIndex:j-1];
        distance[i][j]=MIN(distance[i-1][j-1]+cost,1+MIN(distance[i-1][j],distance[i][j-1]));
    }
    return distance[a.length][b.length]<=(MIN(a.length,b.length)>=6 ? 2 : 1);
}

static NSArray *spellingChange(NSString *old,NSString *updated) {
    if (!old.length || !updated.length || [old isEqual:updated]) return nil;
    // Consume entire address tokens before considering individual words.
    NSRegularExpression *words=[NSRegularExpression regularExpressionWithPattern:
        @"\\S*@\\S*|(?<![\\w@./-])(\\p{L}{3,32})(?![\\w@/-]|\\.\\w)" options:0 error:NULL];
    for (NSTextCheckingResult *m in [words matchesInString:old options:0 range:NSMakeRange(0,old.length)]) {
        if ([m rangeAtIndex:1].location==NSNotFound) continue;
        NSString *prefix=[old substringToIndex:m.range.location], *suffix=[old substringFromIndex:NSMaxRange(m.range)];
        if (updated.length<=prefix.length+suffix.length ||
            (prefix.length && ![updated hasPrefix:prefix]) ||
            (suffix.length && ![updated hasSuffix:suffix])) continue;
        NSString *a=[old substringWithRange:m.range];
        NSString *b=[updated substringWithRange:NSMakeRange(prefix.length,updated.length-prefix.length-suffix.length)];
        if (closeSpelling(a,b)) return @[a,b];
    }
    return nil;
}

static void stopLearning(void) {
    [correctionWatch invalidate];
    correctionWatch=nil;
}

static void followPaste(NSString *payload, NSUInteger start, NSInteger expectedLength) {
    stopLearning();
    __block BOOL verified=NO;
    __block NSString *candidate=nil;
    __block NSUInteger stable=0;
    NSDate *deadline=[NSDate dateWithTimeIntervalSinceNow:12];
    correctionWatch=[NSTimer scheduledTimerWithTimeInterval:0.45 repeats:YES block:^(NSTimer *timer) {
        if (timer!=correctionWatch) return;
        if (deadline.timeIntervalSinceNow<=0 || !contextAllowed(@"autoLearn")) {stopLearning(); return;}
        NSInteger length=fieldLength();
        if (length<0 || labs(length-expectedLength)>12) {stopLearning(); return;}
        NSInteger size=(NSInteger)payload.length+(length-expectedLength);
        if (size<=0 || start+size>(NSUInteger)length) {stopLearning(); return;}
        NSString *now=readSlice(start,size);
        if (!verified) {
            if (![now isEqual:payload]) {stopLearning(); return;}
            verified=YES;
            return;
        }
        NSArray *pair=spellingChange(payload,now);
        if (!pair) {candidate=nil; stable=0; return;}
        if (![now isEqual:candidate]) {candidate=now; stable=0; return;}
        if (++stable<3) return;
        if (contextAllowed(@"autoLearn"))
            learnSpelling(prefs(),[NSString stringWithFormat:@"%@ as %@",pair[0],pair[1]]);
        stopLearning();
    }];
}
