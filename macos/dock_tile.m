#import <AppKit/AppKit.h>
#import <os/log.h>

@interface VastDockTile : NSObject <NSDockTilePlugIn>
@end

@implementation VastDockTile

// Dock 在应用退出时提供可绘制的固定项，移除固定项时传入 nil。
- (void)setDockTile:(NSDockTile *)tile {
    if (!tile) return;

    // 插件由系统进程加载，须从插件自身的资源目录读取运行时使用的透明原图。
    NSBundle *bundle = [NSBundle bundleForClass:VastDockTile.class];
    NSURL *url = [bundle URLForResource:@"vast" withExtension:@"png"];
    NSImage *image = url ? [[NSImage alloc] initWithContentsOfURL:url] : nil;
    if (!image.isValid) {
        os_log_error(OS_LOG_DEFAULT, "Vast Dock 图标加载失败：插件资源 vast.png 缺失或损坏。");
        return;
    }

    NSImageView *view = [[NSImageView alloc] initWithFrame:(NSRect){NSZeroPoint, tile.size}];
    view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    view.imageScaling = NSImageScaleProportionallyUpOrDown;
    view.image = image;
    tile.contentView = view;
    [tile display];
}

@end
