#import <Foundation/Foundation.h>
#import <string.h>
#import <unistd.h>

// 已固定的 .app 保留书签和位置，只更新 Dock 用来发现插件的标记；旧可执行文件的书签不能复用。
static NSDictionary *applicationTile(NSURL *application, NSDictionary *existingTile) {
    NSDictionary *tile = existingTile ?: @{
        @"tile-type": @"file-tile",
        @"tile-data": @{
            @"file-data": @{@"_CFURLString": application.absoluteString, @"_CFURLStringType": @15},
            @"file-label": @"Vast",
        },
    };
    NSMutableDictionary *attributes = [tile[@"tile-data"] mutableCopy];
    attributes[@"dock-extra"] = @YES;
    NSMutableDictionary *updated = [tile mutableCopy];
    updated[@"tile-data"] = attributes;
    return updated;
}

// 只匹配本机的精确文件路径，保留同名应用、其他安装和无法识别的项目。
static NSString *tilePath(id tile) {
    if (![tile isKindOfClass:NSDictionary.class]) return nil;
    id attributes = tile[@"tile-data"];
    if (![attributes isKindOfClass:NSDictionary.class]) return nil;
    id file = attributes[@"file-data"];
    if (![file isKindOfClass:NSDictionary.class]) return nil;
    id location = file[@"_CFURLString"];
    if (![location isKindOfClass:NSString.class]) return nil;
    NSURL *url = [location hasPrefix:@"/"] ? [NSURL fileURLWithPath:location] : [NSURL URLWithString:location];
    if (!url.isFileURL || (url.host.length && ![url.host isEqualToString:@"localhost"])) return nil;
    return url.path.stringByStandardizingPath;
}

// 已正确固定的应用优先保留原位；只有旧入口时才原位替换，全新安装追加至末尾。
static NSArray *pinnedApplications(NSArray *tiles, NSURL *application) {
    NSString *bundlePath = application.path.stringByStandardizingPath;
    NSString *helperPath = [bundlePath stringByAppendingPathComponent:@"Contents/Helpers/vast-editor"];
    NSMutableArray *updated = [NSMutableArray arrayWithCapacity:tiles.count + 1];
    NSUInteger helperIndex = NSNotFound;
    BOOL hasApplication = NO;
    for (id tile in tiles) {
        NSString *path = tilePath(tile);
        if ([path isEqualToString:helperPath]) {
            if (helperIndex == NSNotFound) helperIndex = updated.count;
        } else if ([path isEqualToString:bundlePath]) {
            if (!hasApplication) [updated addObject:applicationTile(application, tile)];
            hasApplication = YES;
        } else {
            [updated addObject:tile];
        }
    }
    if (!hasApplication) {
        NSUInteger index = helperIndex == NSNotFound ? updated.count : helperIndex;
        [updated insertObject:applicationTile(application, nil) atIndex:index];
    }
    return updated;
}

static CFStringRef const dockIconDigestKey = CFSTR("DockIconSHA256");

// shasum 输出固定长度的小写十六进制。命令参数和旧偏好使用同一规则校验。
static BOOL isValidIconDigest(id digest) {
    if (![digest isKindOfClass:NSString.class] || [digest length] != 64) return NO;
    NSCharacterSet *hex = [NSCharacterSet characterSetWithCharactersInString:@"0123456789abcdef"];
    return [digest rangeOfCharacterFromSet:hex.invertedSet].location == NSNotFound;
}

// 按当前用户同步写入指定域，调用方根据返回值报告具体失败的操作。
static BOOL savePreference(CFStringRef domain, CFStringRef key, CFPropertyListRef value) {
    CFPreferencesSetValue(key, value, domain, kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
    return CFPreferencesSynchronize(domain, kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
}

// 准备固定项并报告是否要刷新。只有收到 confirm 才能认定 Dock 已经切换到新图标。
static int prepareDockRefresh(CFStringRef dockDomain, CFStringRef installerDomain, NSString *digest) {
    CFStringRef pinsKey = CFSTR("persistent-apps");
    if (CFPreferencesAppValueIsForced(pinsKey, dockDomain)) {
        fputs("Vast 安装：固定项目由设备管理策略控制，保留当前 Dock 设置。\n", stderr);
        puts("unchanged");
        return EXIT_SUCCESS;
    }
    id current = CFBridgingRelease(CFPreferencesCopyValue(pinsKey, dockDomain, kCFPreferencesCurrentUser,
                                                          kCFPreferencesAnyHost));
    if (current && ![current isKindOfClass:NSArray.class]) {
        fputs("Vast 安装失败：Dock 固定项目格式异常，无法更新。\n", stderr);
        return EXIT_FAILURE;
    }
    NSURL *application = [NSURL fileURLWithPath:@"/Applications/Vast.app" isDirectory:YES];
    NSArray *updated = pinnedApplications(current, application);
    id confirmedDigest = CFBridgingRelease(CFPreferencesCopyValue(dockIconDigestKey, installerDomain,
                                               kCFPreferencesCurrentUser, kCFPreferencesAnyHost));
    if (confirmedDigest && !isValidIconDigest(confirmedDigest)) {
        fputs("Vast 安装：上次 Dock 图标刷新记录格式异常，将重新刷新。\n", stderr);
    }
    BOOL isDigestConfirmed = [digest isEqual:confirmedDigest];
    BOOL pinsChanged = ![updated isEqual:current];
    if (pinsChanged) {
        // 先作废已有确认，避免写入固定项后刷新失败时，重装因摘要相同而跳过。
        if (isDigestConfirmed && !savePreference(installerDomain, dockIconDigestKey, NULL)) {
            fputs("Vast 安装失败：无法清除当前用户的 Dock 图标刷新记录。\n", stderr);
            return EXIT_FAILURE;
        }
        if (!savePreference(dockDomain, pinsKey, (__bridge CFArrayRef)updated)) {
            fputs("Vast 安装失败：无法保存当前用户的 Dock 固定项目。\n", stderr);
            return EXIT_FAILURE;
        }
    }
    puts(pinsChanged || !isDigestConfirmed ? "updated" : "unchanged");
    return EXIT_SUCCESS;
}

// Dock 已收到刷新信号或尚未运行时，记录本次摘要供下次安装判断。
static int confirmDockRefresh(CFStringRef installerDomain, NSString *digest) {
    if (!savePreference(installerDomain, dockIconDigestKey, (__bridge CFStringRef)digest)) {
        fputs("Vast 安装失败：无法保存当前用户的 Dock 图标刷新记录。\n", stderr);
        return EXIT_FAILURE;
    }
    return EXIT_SUCCESS;
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (geteuid() == 0) {
            fputs("Vast 安装失败：不能为 root 写入 Dock 偏好。\n", stderr);
            return EXIT_FAILURE;
        }
        NSString *digest = argc == 3 ? [NSString stringWithUTF8String:argv[2]] : nil;
        if (!isValidIconDigest(digest)) {
            fputs("Vast 安装失败：Dock 更新工具需要有效的图标 SHA-256 摘要。\n", stderr);
            return EXIT_FAILURE;
        }
        CFStringRef installerDomain = CFSTR("io.github.yueeeeeeyang.vast.installer");
        if (strcmp(argv[1], "prepare") == 0)
            return prepareDockRefresh(CFSTR("com.apple.dock"), installerDomain, digest);
        if (strcmp(argv[1], "confirm") == 0)
            return confirmDockRefresh(installerDomain, digest);
        fputs("Vast 安装失败：无法识别 Dock 更新工具操作。\n", stderr);
        return EXIT_FAILURE;
    }
}
