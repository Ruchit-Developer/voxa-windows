// Exercise actual AppKit data providers on a disposable board. Do not access
// the general pasteboard or post keyboard events.
#import <Cocoa/Cocoa.h>
#include <assert.h>

static int64_t now, deadline;
static void (^scheduled)(void);
#define dispatch_time(start, delay) (now + (delay))
#define dispatch_after(when, queue, block) (deadline = (when), scheduled = (block))
#include "../src/pasteboard.h"

int main(void) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard pasteboardWithUniqueName];
        assert(pb);
        @try {
            NSPasteboardItem *rich = [NSPasteboardItem new];
            NSPasteboardItem *other = [NSPasteboardItem new];
            NSData *binary = [NSData dataWithBytes:"\0\1\2" length:3];
            NSString *custom = @"org.example.voxa.fixture";
            assert([rich setString:@"old" forType:NSPasteboardTypeString]);
            assert([rich setString:@"<b>old</b>" forType:NSPasteboardTypeHTML]);
            assert([other setData:binary forType:custom]);
            [pb prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
            assert(([pb writeObjects:@[rich,other]]));
            VoxaPaste *first = [VoxaPaste snapshot:pb];
            assert([first stageLocal:@"synthetic"]);
            [first arm];
            assert(VoxaPaste.busy && ![VoxaPaste snapshot:pb]);
            void (^expire)(void) = scheduled;
            now = 3990*NSEC_PER_MSEC;
            assert([[pb stringForType:NSPasteboardTypeString] isEqual:@"synthetic"]);
            assert(deadline == now + 150*NSEC_PER_MSEC);
            expire();
            assert(VoxaPaste.busy);
            scheduled();
            assert(!VoxaPaste.busy);
            NSArray<NSPasteboardItem *> *items = pb.pasteboardItems;
            assert(items.count == 2);
            assert([[items[0] stringForType:NSPasteboardTypeString] isEqual:@"old"]);
            assert([[items[0] stringForType:NSPasteboardTypeHTML] isEqual:@"<b>old</b>"]);
            assert([[items[1] dataForType:custom] isEqual:binary]);

            VoxaPaste *next = [VoxaPaste snapshot:pb];
            assert([next stageLocal:@"synthetic"]);
            [next arm];
            [pb prepareForNewContentsWithOptions:NSPasteboardContentsCurrentHostOnly];
            assert([pb setString:@"synthetic" forType:NSPasteboardTypeString]);
            NSInteger userCopy = pb.changeCount;
            scheduled();
            assert(!VoxaPaste.busy && pb.changeCount == userCopy);
            assert([[pb stringForType:NSPasteboardTypeString] isEqual:@"synthetic"]);
        } @finally {
            [pendingPaste finish];
            scheduled = nil;
            [pb releaseGlobally];
        }
        puts("Private AppKit pasteboard checks passed");
    }
}
