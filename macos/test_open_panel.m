#import <AppKit/AppKit.h>

// 只替换需要用户操作的系统面板，仍通过生产选择器配置属性并交付文件系统路径。
@interface TestOpenPanel : NSObject
@property(copy) NSString *message;
@property BOOL canChooseFiles;
@property BOOL canChooseDirectories;
@property BOOL allowsMultipleSelection;
@property(readonly) NSArray<NSURL *> *URLs;
+ (instancetype)openPanel;
- (NSModalResponse)runModal;
@end

@implementation TestOpenPanel
+ (instancetype)openPanel {
    TestOpenPanel *panel = [[self alloc] init];
    panel.allowsMultipleSelection = YES;
    return panel;
}
- (NSModalResponse)runModal {
    if (!self.canChooseFiles || !self.canChooseDirectories || self.allowsMultipleSelection) {
        return NSModalResponseAbort;
    }
    NSString *action = NSProcessInfo.processInfo.arguments[1];
    if ([action isEqualToString:@"cancel"]) return NSModalResponseCancel;
    if ([action isEqualToString:@"abort"]) return NSModalResponseAbort;
    return NSModalResponseOK;
}
- (NSArray<NSURL *> *)URLs {
    NSArray<NSString *> *arguments = NSProcessInfo.processInfo.arguments;
    if (arguments.count < 3) return @[];
    return @[[NSURL fileURLWithPath:arguments[2]]];
}
@end

#define NSOpenPanel TestOpenPanel
#import "launcher.m"

static void receivePath(void *destination, const char *path) {
    *(bool *)destination = true;
    puts(path);
}

int main(void) {
    @autoreleasepool {
        bool selected = false;
        if (!vast_choose_open_path(receivePath, &selected)) return 2;
        return selected ? 0 : 1;
    }
}
