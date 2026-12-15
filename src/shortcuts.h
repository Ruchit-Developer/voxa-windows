// Each menu stores a stable Carbon virtual key and modifier combination.
static EventHotKeyRef registeredKeys[3];
static NSMenuItem *shortcutItems[3];
static BOOL shortcutsReady, handlerReady, primaryDown, toggleDown, replayDown;
static NSInteger gesture;
static double lastTap;
static NSArray<NSNumber *> *bindings;
static const UInt32 bindingIDs[]={19,13,4};
static const UInt32 modifiers[]={controlKey|shiftKey,controlKey|optionKey,cmdKey|shiftKey,cmdKey|optionKey};
static const UInt32 codes[]={kVK_Return,kVK_Space,kVK_ANSI_V,kVK_ANSI_D,kVK_ANSI_R,kVK_ANSI_S,
    kVK_ANSI_A,kVK_ANSI_B,kVK_ANSI_C,kVK_ANSI_E,kVK_ANSI_F,kVK_ANSI_G,kVK_ANSI_H,kVK_ANSI_I,
    kVK_ANSI_J,kVK_ANSI_K,kVK_ANSI_L,kVK_ANSI_M,kVK_ANSI_N,kVK_ANSI_O,kVK_ANSI_P,kVK_ANSI_Q,
    kVK_ANSI_T,kVK_ANSI_U,kVK_ANSI_W,kVK_ANSI_X,kVK_ANSI_Y,kVK_ANSI_Z};
static NSArray *keyNames(void) {
    return @[@"Return",@"Space",@"V",@"D",@"R",@"S",@"A",@"B",@"C",@"E",@"F",@"G",@"H",@"I",
        @"J",@"K",@"L",@"M",@"N",@"O",@"P",@"Q",@"T",@"U",@"W",@"X",@"Y",@"Z"];
}
static NSArray *modifierNames(void) { return @[@"⌃ ⇧",@"⌃ ⌥",@"⇧ ⌘",@"⌥ ⌘"]; }
static NSArray *gestureNames(void) { return @[@"Hold",@"Tap",@"Double-tap"]; }
static NSArray *defaultsForKeys(void) { return @[@0,@1,@3]; }
static NSString *bindingName(NSInteger value) {
    if (!value) return @"Fn";
    return [NSString stringWithFormat:@"%@ %@",modifierNames()[(value-1)/100],keyNames()[(value-1)%100]];
}
static BOOL validBindings(NSArray *values) {
    if (![values isKindOfClass:NSArray.class] || values.count!=3 || [NSSet setWithArray:values].count!=3) return NO;
    for (int i=0;i<3;i++) {
        NSNumber *tag=values[i];
        if (![tag isKindOfClass:NSNumber.class] ||
            CFGetTypeID((__bridge CFTypeRef)tag)==CFBooleanGetTypeID()) return NO;
        NSInteger n=tag.integerValue;
        // Distinct stored values must still be distinct after conversion to menu tags.
        if (![tag isEqualToNumber:@(n)]) return NO;
        if (!i && !n) continue;
        if (n<1 || (n-1)/100>=4 || (n-1)%100>=(NSInteger)keyNames().count) return NO;
    }
    return YES;
}

static BOOL installKeys(NSArray *values) {
    if (!handlerReady || !validBindings(values)) return NO;
    for (int i=0;i<3;i++) {
        if (registeredKeys[i]) UnregisterEventHotKey(registeredKeys[i]);
        registeredKeys[i]=NULL;
    }
    primaryDown=toggleDown=replayDown=NO;
    lastTap=0;
    BOOL ready=YES;
    for (int i=0;i<3;i++) {
        NSInteger n=[values[i] integerValue]-1;
        if (n<0) continue;
        if (RegisterEventHotKey(codes[n%100],modifiers[n/100],(EventHotKeyID){'Voxa',bindingIDs[i]},
            GetApplicationEventTarget(),0,&registeredKeys[i])!=noErr) ready=NO;
    }
    return ready;
}

static void updateShortcutMenu(void) {
    shortcutItems[0].title=[NSString stringWithFormat:@"%@ %@ to dictate",gestureNames()[gesture],bindingName([bindings[0] integerValue])];
    shortcutItems[1].title=[@"Hands-free   " stringByAppendingString:bindingName([bindings[1] integerValue])];
    shortcutItems[2].title=[@"Replay   " stringByAppendingString:bindingName([bindings[2] integerValue])];
}

static void tapGesture(double now) {
    // Independently rounded timestamps can land one double past the deadline.
    if (gesture==1 || (lastTap>0 && now<=nextafter(lastTap+0.38, INFINITY))) {
        lastTap=0;
        voxa_event(13);
    } else lastTap=now;
}
