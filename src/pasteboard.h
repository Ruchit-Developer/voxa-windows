// AppKit clipboard service. Snapshot, stage, arm and finish run on the main
// thread. The promised-data callback never touches the global lease directly.
// A lease owns the original formats, never the decision to send a paste.
static bool restoring;

// Explicit copies retain the normal sharing policy and supersede any lease.
bool copy_text(const char *text) {
    NSPasteboard *pb = NSPasteboard.generalPasteboard;
    [pb clearContents];
    return [pb setString:[NSString stringWithUTF8String:text] forType:NSPasteboardTypeString];
}

@interface VoxaPaste : NSObject <NSPasteboardItemDataProvider>
@property(copy) NSString *text;
@property(atomic) BOOL armed;
@property(atomic) BOOL read;
@property NSInteger token;
@property(copy) NSArray<NSPasteboardItem *> *saved;
@property(strong) NSPasteboard *board;
+ (BOOL)busy;
+ (instancetype)snapshot:(NSPasteboard *)board;
- (BOOL)current;
- (BOOL)stageLocal:(NSString *)text;
- (void)arm;
- (void)finish;
@end

static VoxaPaste *pendingPaste;

@implementation VoxaPaste
+ (BOOL)busy {
    if (pendingPaste && !pendingPaste.current) [pendingPaste finish];
    return restoring;
}

+ (instancetype)snapshot:(NSPasteboard *)board {
    if (!board || self.busy) return nil;
    NSInteger before = board.changeCount;
    NSArray<NSPasteboardItem *> *items = board.pasteboardItems;
    if (!items) return nil;
    NSMutableArray *saved = [NSMutableArray arrayWithCapacity:items.count];
    for (NSPasteboardItem *original in items) {
        NSPasteboardItem *clone = [NSPasteboardItem new];
        NSArray *types = original.types;
        if (!types.count) return nil;
        for (NSString *type in types) {
            NSData *data = [original dataForType:type];
            if (!data || ![clone setData:data forType:type]) return nil;
        }
        [saved addObject:clone];
    }
    // Materializing another application's promised data can re-enter AppKit.
    if (restoring || board.changeCount != before) return nil;
    VoxaPaste *lease = [self new];
    lease.board = board;
    lease.token = before;
    lease.saved = saved;
    return lease;
}

- (BOOL)current {
    return self.board.changeCount == self.token;
}

- (BOOL)stageLocal:(NSString *)text {
    if (!text || !self.saved || restoring || !self.current) return NO;
    static dispatch_once_t observeQuit;
    dispatch_once(&observeQuit, ^{
        [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationWillTerminateNotification
            object:nil queue:NSOperationQueue.mainQueue usingBlock:^(NSNotification *note) {
                (void)note;
                [pendingPaste finish];
            }];
    });
    self.text = text;
    NSPasteboardItem *promise = [NSPasteboardItem new];
    BOOL tracked = [promise setDataProvider:self forTypes:@[NSPasteboardTypeString]];
    if (restoring || !self.current) return NO;
    restoring = true;
    self.token = [self.board prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
    pendingPaste = self;
    BOOL wrote = tracked && self.current && [self.board writeObjects:@[promise]];
    if (!wrote && self.current)
        wrote = [self.board setString:text forType:NSPasteboardTypeString];
    if (!wrote || !self.current) {
        [self finish];
        return NO;
    }
    return YES;
}

- (void)arm {
    if (pendingPaste != self || self.armed) return;
    self.armed = YES;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,4*NSEC_PER_SEC),
                   dispatch_get_main_queue(),^{
        // A first read just before expiry still gets its full grace period.
        if (!self.read) [self finish];
    });
}

- (void)pasteboard:(NSPasteboard *)pb item:(NSPasteboardItem *)item provideDataForType:(NSString *)type {
    NSString *text = self.text;
    if (!text || ![item setString:text forType:type] || !self.armed) return;
    self.read = YES;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW,150*NSEC_PER_MSEC),
                   dispatch_get_main_queue(),^{ [self finish]; });
}

- (void)finish {
    if (pendingPaste != self) return;
    // Releasing the global can otherwise destroy the receiver during quit.
    __attribute__((objc_precise_lifetime)) VoxaPaste *lease = self;
    pendingPaste = nil;
    self.armed = NO;
    if (self.current) {
        NSInteger restoringToken = [self.board prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
        if (self.saved.count && self.board.changeCount == restoringToken)
            [self.board writeObjects:self.saved];
    }
    lease.saved = nil;
    self.text = nil;
    restoring = false;
}
@end
