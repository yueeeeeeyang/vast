#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>

// 每个进程只拥有一个编辑窗口，首份文档在 eframe 创建窗口时交付。
@interface VastDocumentEvents : NSObject
@property(nonatomic, copy) NSString *initialPath;
@property(nonatomic) BOOL windowCreated;
@property(nonatomic) BOOL isTerminal;
@end

// 在应用包与开发模式下使用同一参数序列，目录和文件名都保留为单个参数。
static void launchEditorWindow(NSBundle *bundle, NSArray<NSString *> *arguments, NSString *placement) {
    NSString *path = arguments.lastObject;
    void (^reportFailure)(NSError *) = ^(NSError *error) {
        dispatch_async(dispatch_get_main_queue(), ^{
            NSAlert *alert = [[NSAlert alloc] init];
            alert.messageText = @"无法打开新的 Vast 窗口";
            alert.informativeText = path ? [NSString stringWithFormat:@"%@\n%@", path, error.localizedDescription]
                                         : error.localizedDescription;
            [alert runModal];
        });
    };
    if ([bundle.bundleURL.pathExtension.lowercaseString isEqualToString:@"app"]) {
        NSWorkspaceOpenConfiguration *configuration = NSWorkspaceOpenConfiguration.configuration;
        configuration.createsNewApplicationInstance = YES;
        configuration.arguments = arguments;
        if (placement) configuration.environment = @{@"VAST_NEW_WINDOW": placement};
        [NSWorkspace.sharedWorkspace openApplicationAtURL:bundle.bundleURL configuration:configuration
                                       completionHandler:^(__unused NSRunningApplication *application, NSError *error) {
            if (error) {
                reportFailure(error);
            }
        }];
    } else {
        // cargo run 没有应用包可交给 Launch Services，直接复用当前可执行文件。
        NSTask *editor = [[NSTask alloc] init];
        editor.executableURL = bundle.executableURL;
        editor.arguments = arguments;
        NSMutableDictionary *environment = NSProcessInfo.processInfo.environment.mutableCopy;
        environment[@"VAST_NEW_WINDOW"] = placement;
        editor.environment = environment;
        NSError *error = nil;
        if (![editor launchAndReturnError:&error]) {
            reportFailure(error);
        }
    }
}

// 以主屏左上为全局原点传递原窗口和可用桌面，保留副屏的负坐标并避开菜单栏与 Dock。
static void launchCascadedWindow(NSBundle *bundle, NSArray<NSString *> *arguments, NSRect sourceFrame, NSScreen *screen) {
    NSString *placement = nil;
    if (screen) {
        CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
        NSRect work = screen.visibleFrame;
        placement = [NSString stringWithFormat:@"%.0f,%.0f,%.0f,%.0f,1,%.0f,%.0f,%.0f,%.0f",
                     NSMinX(sourceFrame), top - NSMaxY(sourceFrame),
                     NSWidth(screen.frame), NSHeight(screen.frame),
                     NSMinX(work), top - NSMaxY(work), NSMaxX(work), top - NSMinY(work)];
    }
    launchEditorWindow(bundle, arguments, placement);
}

// 菜单和 Finder 共用同一启动方式，确保新增窗口也使用当前应用包的身份。
bool vast_open_new_window(size_t count, const char *const *rawArguments) {
    NSMutableArray<NSString *> *arguments = [NSMutableArray arrayWithCapacity:count];
    for (size_t i = 0; i < count; i++) {
        const char *raw = rawArguments[i];
        NSString *argument = [NSFileManager.defaultManager stringWithFileSystemRepresentation:raw length:strlen(raw)];
        if (!argument) return false;
        [arguments addObject:argument];
    }
    NSWindow *source = NSApp.keyWindow ?: NSApp.mainWindow;
    launchCascadedWindow(NSBundle.mainBundle, arguments, source.frame, source.screen);
    return true;
}

// Open File 同时接受文件与文件夹，用户取消时保留当前窗口，面板异常另行报告。
bool vast_choose_open_path(void (*accept)(void *, const char *), void *destination) {
    @autoreleasepool {
        NSOpenPanel *panel = NSOpenPanel.openPanel;
        panel.message = @"选择文件或文件夹";
        panel.canChooseFiles = YES;
        panel.canChooseDirectories = YES;
        panel.allowsMultipleSelection = NO;
        NSModalResponse response = [panel runModal];
        if (response == NSModalResponseCancel) return true;
        if (response != NSModalResponseOK) return false;
        NSURL *url = panel.URLs.firstObject;
        if (!url.isFileURL) return false;
        const char *path = url.fileSystemRepresentation;
        if (!path || !path[0]) return false;
        accept(destination, path);
        return true;
    }
}

@implementation VastDocumentEvents

// Finder 首个文档在主窗口创建时交付，后续文档使用独立窗口。
- (void)openPath:(NSString *)path {
    if (!self.isTerminal && !self.windowCreated && !self.initialPath) {
        self.initialPath = path;
    } else {
        launchEditorWindow(NSBundle.mainBundle, @[[NSURL fileURLWithPath:path].absoluteURL.path], nil);
    }
}

// Finder 冷启动和运行中均使用同一种打开文档事件，先校验整个列表，再分发各窗口。
- (void)openDocuments:(NSAppleEventDescriptor *)event reply:(NSAppleEventDescriptor *)reply {
    NSAppleEventDescriptor *files = [event paramDescriptorForKeyword:keyDirectObject];
    NSMutableArray<NSString *> *paths = [NSMutableArray array];
    for (NSInteger index = 1; index <= files.numberOfItems; index++) {
        NSURL *url = [files descriptorAtIndex:index].fileURLValue;
        if (!url.isFileURL || !url.path.length) {
            [reply setParamDescriptor:[NSAppleEventDescriptor descriptorWithInt32:errAEWrongDataType]
                           forKeyword:keyErrorNumber];
            return;
        }
        [paths addObject:url.path];
    }
    if (paths.count == 0) {
        [reply setParamDescriptor:[NSAppleEventDescriptor descriptorWithInt32:errAEParamMissed]
                       forKeyword:keyErrorNumber];
        return;
    }
    for (NSString *path in paths) {
        [self openPath:path];
    }
}

// winit 自己持有 NSApplicationDelegate；只接管系统的打开文档事件，保留其窗口与退出回调。
- (void)willFinishLaunching:(NSNotification *)notification {
    [NSAppleEventManager.sharedAppleEventManager setEventHandler:self andSelector:@selector(openDocuments:reply:)
                                                    forEventClass:kCoreEventClass andEventID:kAEOpenDocuments];
    // Rust 已消费终端启动参数；此窗口收到 Finder 文件时仍按文档事件另开窗口。
    if (self.isTerminal) return;
    NSArray<NSString *> *arguments = NSProcessInfo.processInfo.arguments;
    for (NSUInteger index = 1; index < arguments.count; index++) {
        [self openPath:arguments[index]];
    }
}

@end

// Rust 主线程在事件循环启动前持有处理器，确保启动期间的 Finder 文件不会丢失。
void *vast_watch_documents(bool isTerminal) {
    @autoreleasepool {
        VastDocumentEvents *events = [[VastDocumentEvents alloc] init];
        events.isTerminal = isTerminal;
        [NSNotificationCenter.defaultCenter addObserver:events selector:@selector(willFinishLaunching:)
                                                   name:NSApplicationWillFinishLaunchingNotification object:nil];
        return (__bridge_retained void *)events;
    }
}

// 路径仅在同步回调内有效，窗口创建后，新的打开请求一律交给独立进程。
void vast_initial_document(void *handle, void (*accept)(void *, const char *), void *destination) {
    @autoreleasepool {
        VastDocumentEvents *events = (__bridge VastDocumentEvents *)handle;
        events.windowCreated = YES;
        if (events.initialPath) {
            accept(destination, events.initialPath.fileSystemRepresentation);
            events.initialPath = nil;
        }
    }
}

// 事件循环退出后同时取消启动通知和文档事件注册，由 ARC 释放处理器。
void vast_stop_documents(void *handle) {
    @autoreleasepool {
        VastDocumentEvents *events = (__bridge_transfer VastDocumentEvents *)handle;
        [NSNotificationCenter.defaultCenter removeObserver:events];
        [NSAppleEventManager.sharedAppleEventManager removeEventHandlerForEventClass:kCoreEventClass
                                                                        andEventID:kAEOpenDocuments];
    }
}
