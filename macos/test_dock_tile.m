#import <AppKit/AppKit.h>

// 只替代系统传入的 Dock 项目，让安装包中的真实插件在离屏环境绘制。
@interface TestDockTile : NSObject
@property NSSize size;
@property(strong) NSView *contentView;
@property BOOL didDisplay;
- (void)display;
@end

@implementation TestDockTile
- (void)display {
    self.didDisplay = YES;
}
@end

// 在相同的像素密度下比较整幅绘制结果，同时覆盖透明区域、图案大小和居中位置。
static NSData *renderView(NSView *view) {
    NSBitmapImageRep *bitmap = [view bitmapImageRepForCachingDisplayInRect:view.bounds];
    if (!bitmap) return nil;
    [view cacheDisplayInRect:view.bounds toBitmapImageRep:bitmap];
    // 没有图形上下文时可能只得到空白位图，不能让两个空白结果通过比较。
    if ([bitmap colorAtX:bitmap.pixelsWide / 2 y:bitmap.pixelsHigh / 2].alphaComponent < 0.9 ||
        [bitmap colorAtX:0 y:0].alphaComponent > 0.01) return nil;
    return [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc != 3) return EXIT_FAILURE;
        NSBundle *bundle = [NSBundle bundleWithPath:@(argv[1])];
        NSError *error = nil;
        if (![bundle loadAndReturnError:&error]) {
            NSLog(@"无法载入 Dock 插件：%@", error);
            return EXIT_FAILURE;
        }
        id<NSDockTilePlugIn> plugin = [[bundle principalClass] new];
        if (![plugin conformsToProtocol:@protocol(NSDockTilePlugIn)]) return EXIT_FAILURE;
        if ([@(argv[2]) isEqualToString:@"--expect-default"]) {
            TestDockTile *tile = [TestDockTile new];
            tile.size = NSMakeSize(48, 48);
            [plugin setDockTile:(NSDockTile *)tile];
            // 资源不可用时保留系统已有内容，避免一次空白重绘覆盖应用图标。
            return tile.contentView || tile.didDisplay ? EXIT_FAILURE : EXIT_SUCCESS;
        }
        NSImage *source = [[NSImage alloc] initWithContentsOfFile:@(argv[2])];
        if (!source) return EXIT_FAILURE;
        for (NSNumber *side in @[@48, @128]) {
            TestDockTile *tile = [TestDockTile new];
            tile.size = NSMakeSize(side.doubleValue, side.doubleValue);
            [plugin setDockTile:(NSDockTile *)tile];
            if (!tile.didDisplay || !NSEqualSizes(tile.contentView.bounds.size, tile.size)) {
                NSLog(@"Dock 插件未按 %@ 点的项目尺寸刷新", side);
                return EXIT_FAILURE;
            }
            NSImageView *reference = [[NSImageView alloc] initWithFrame:NSMakeRect(0, 0, tile.size.width, tile.size.height)];
            reference.image = source;
            reference.imageScaling = NSImageScaleProportionallyUpOrDown;
            if (![renderView(reference) isEqualToData:renderView(tile.contentView)]) {
                NSLog(@"Dock 插件在 %@ 点时与透明原图的绘制结果不同", side);
                return EXIT_FAILURE;
            }
            [plugin setDockTile:nil];
        }
        return EXIT_SUCCESS;
    }
}
