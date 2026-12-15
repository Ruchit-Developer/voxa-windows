// Read at most one UTF-16 unit per side. Unsupported AX fields keep the
// original transcript. Never read a full document as a fallback.
static NSString *characterAtCaret(CFIndex index) {
    if (index<0) return @"";
    CFRange r=CFRangeMake(index,1);
    AXValueRef range=AXValueCreate(kAXValueCFRangeType,&r);
    CFTypeRef raw=NULL;
    if (range) {
        AXUIElementCopyParameterizedAttributeValue(field,kAXStringForRangeParameterizedAttribute,range,&raw);
        CFRelease(range);
    }
    NSString *s=CFBridgingRelease(raw);
    return [s isKindOfClass:NSString.class] && s.length==1 ? s : @"";
}

static NSString *spacedText(NSString *text, NSString *left, NSString *right) {
    NSCharacterSet *words=NSCharacterSet.alphanumericCharacterSet;
    if (!text.length) return text;
    BOOL before=left.length && ([words characterIsMember:[left characterAtIndex:0]] ||
        [@".,!?;:)]" containsString:left]) &&
        ([words characterIsMember:[text characterAtIndex:0]] || [text hasPrefix:@"“"] || [text hasPrefix:@"\""]);
    BOOL after=right.length && [words characterIsMember:[right characterAtIndex:0]] &&
        ([words characterIsMember:[text characterAtIndex:text.length-1]] ||
         [@".,!?;:)]”\"" containsString:[text substringFromIndex:text.length-1]]);
    return [NSString stringWithFormat:@"%@%@%@",before ? @" " : @"",text,after ? @" " : @""];
}

static NSString *insertionText(NSString *text) {
    if (!field || editSource || sessionMode!=CleanMode || ![prefs() boolForKey:@"smartSpacing"] ||
        isTechnicalInput(text,sessionMode)) return text;
    CFTypeRef raw=NULL;
    AXUIElementCopyAttributeValue(field,kAXSelectedTextRangeAttribute,&raw);
    if (!raw) return text;
    CFRange r;
    BOOL caret=CFGetTypeID(raw)==AXValueGetTypeID() && AXValueGetValue(raw,kAXValueCFRangeType,&r)
        && r.location>=0 && r.length==0;
    CFRelease(raw);
    if (!caret) return text;
    return spacedText(text,characterAtCaret(r.location-1),characterAtCaret(r.location));
}
