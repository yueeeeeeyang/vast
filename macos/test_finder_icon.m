#import <AppKit/AppKit.h>

// 用同一颜色空间和目标尺寸分别绘制 IconServices 返回的图标和 Dock 原图。
static NSBitmapImageRep *render(NSImage *image, NSInteger side) {
    NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
        pixelsWide:side pixelsHigh:side bitsPerSample:8 samplesPerPixel:4 hasAlpha:YES
        isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace bitmapFormat:0
        bytesPerRow:side * 4 bitsPerPixel:32];
    NSGraphicsContext *context = [NSGraphicsContext graphicsContextWithBitmapImageRep:bitmap];
    if (!context) return nil;
    [NSGraphicsContext saveGraphicsState];
    NSGraphicsContext.currentContext = context;
    [image drawInRect:NSMakeRect(0, 0, side, side) fromRect:NSZeroRect
            operation:NSCompositingOperationCopy fraction:1];
    [NSGraphicsContext restoreGraphicsState];
    return bitmap;
}

// 比较预乘颜色和透明度，透明像素中不可见的颜色不计差异。半透明边缘允许系统缩放时舍入。
static BOOL matchesDock(NSImage *icon, NSImage *source, NSInteger side) {
    NSBitmapImageRep *actual = render(icon, side), *expected = render(source, side);
    if (!actual.bitmapData || !expected.bitmapData) return NO;
    NSUInteger pixels = (NSUInteger)(side * side);
    const unsigned char *reference = expected.bitmapData, *result = actual.bitmapData;
    if (reference[3] != 0 || reference[4 * ((side / 2) * side + side / 2) + 3] < 240) return NO;
    NSUInteger colorError = 0, alphaError = 0;
    for (NSUInteger i = 0; i < pixels * 4; i += 4) {
        alphaError += abs(reference[i + 3] - result[i + 3]);
        for (NSUInteger c = 0; c < 3; ++c) {
            colorError += abs(reference[i + c] - result[i + c]);
        }
    }
    return alphaError <= pixels * 3 && colorError <= pixels * 3 * 5;
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc != 3) return EXIT_FAILURE;
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSString *path = @(argv[1]);
        if ([@(argv[2]) isEqualToString:@"--set-old-icon"]) {
            // 用明显不同的实心图案模拟旧安装；单独进程读取系统图标以发现更新后未失效的缓存。
            NSImage *old = [NSImage imageWithSize:NSMakeSize(128, 128) flipped:NO
                drawingHandler:^BOOL(NSRect bounds) {
                    [NSColor.systemPinkColor setFill];
                    NSRectFill(bounds);
                    return YES;
                }];
            return [workspace setIcon:old forFile:path options:0] ? EXIT_SUCCESS : EXIT_FAILURE;
        }
        NSImage *source = [[NSImage alloc] initWithContentsOfFile:@(argv[2])];
        NSImage *icon = [workspace iconForFile:path];
        if (!source.isValid || !icon.isValid) return EXIT_FAILURE;
        for (NSNumber *size in @[@64, @128, @512]) {
            if (!matchesDock(icon, source, size.integerValue)) {
                NSLog(@"Finder 在 %@ 像素的图案或透明轮廓与 Dock 不一致：%@", size, path);
                return EXIT_FAILURE;
            }
        }
        return EXIT_SUCCESS;
    }
}
