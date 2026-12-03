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
static NSBitmapImageRep *renderView(NSView *view) {
    NSBitmapImageRep *bitmap = [view bitmapImageRepForCachingDisplayInRect:view.bounds];
    if (!bitmap) return nil;
    [view cacheDisplayInRect:view.bounds toBitmapImageRep:bitmap];
    // 没有图形上下文时可能只得到空白位图，不能让两个空白结果通过比较。
    if ([bitmap colorAtX:bitmap.pixelsWide / 2 y:bitmap.pixelsHigh / 2].alphaComponent < 0.9 ||
        [bitmap colorAtX:0 y:0].alphaComponent > 0.01) return nil;
    return bitmap;
}

// 原生 Dock 视图和离屏视图的像素密度可能不同，按点比较图案占用的范围。
static NSRect visibleBounds(NSBitmapImageRep *bitmap, NSSize size) {
    NSInteger width = bitmap.pixelsWide, height = bitmap.pixelsHigh;
    NSInteger left = width, bottom = height, right = 0, top = 0;
    for (NSInteger y = 0; y < height; ++y) {
        for (NSInteger x = 0; x < width; ++x) {
            // 半透明抗锯齿的取样随显示器而变，半覆盖边界可以稳定标出图案外沿。
            if ([bitmap colorAtX:x y:y].alphaComponent < 0.5) continue;
            left = MIN(left, x);
            right = MAX(right, x + 1);
            bottom = MIN(bottom, y);
            top = MAX(top, y + 1);
        }
    }
    if (right <= left || top <= bottom) return NSZeroRect;
    return NSMakeRect(left * size.width / width, bottom * size.height / height,
                      (right - left) * size.width / width, (top - bottom) * size.height / height);
}

// 由 AppKit 的运行时图标接口提供参照，无窗口的测试进程不会出现在用户的 Dock 中。
static BOOL matchesRunningIcon(id<NSDockTilePlugIn> plugin, NSImage *image) {
    NSApplication *app = NSApplication.sharedApplication;
    if (app.activationPolicy == NSApplicationActivationPolicyRegular &&
        ![app setActivationPolicy:NSApplicationActivationPolicyProhibited]) return NO;
    app.applicationIconImage = image;
    NSDockTile *running = app.dockTile;
    TestDockTile *stopped = [TestDockTile new];
    stopped.size = running.size;
    [plugin setDockTile:(NSDockTile *)stopped];
    NSBitmapImageRep *active = renderView(running.contentView);
    NSBitmapImageRep *inactive = renderView(stopped.contentView);
    if (!active || !inactive || !stopped.didDisplay) return NO;
    NSRect expected = visibleBounds(active, running.size);
    NSRect actual = visibleBounds(inactive, stopped.size);
    // 不同采样密度可能把同一条轮廓取整到相邻的点。
    return !NSIsEmptyRect(actual) && !NSIsEmptyRect(expected) &&
           NSContainsRect(NSInsetRect(expected, -1, -1), actual) &&
           NSContainsRect(NSInsetRect(actual, -1, -1), expected);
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
            NSData *expected = [renderView(reference) representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
            NSData *actual = [renderView(tile.contentView) representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
            if (![expected isEqualToData:actual]) {
                NSLog(@"Dock 插件在 %@ 点时与透明原图的绘制结果不同", side);
                return EXIT_FAILURE;
            }
            [plugin setDockTile:nil];
        }
        if (!matchesRunningIcon(plugin, source)) {
            NSLog(@"退出后的图案位置或大小与 AppKit 的运行时图标不同");
            return EXIT_FAILURE;
        }
        return EXIT_SUCCESS;
    }
}
