#import <Foundation/Foundation.h>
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

// 仅持久化指定域的固定应用列表；格式异常或写盘失败时向安装器报告失败。
static int updatePinnedApplications(CFStringRef domain) {
    CFStringRef key = CFSTR("persistent-apps");
    id current = CFBridgingRelease(CFPreferencesCopyValue(key, domain, kCFPreferencesCurrentUser,
                                                          kCFPreferencesAnyHost));
    if (current && ![current isKindOfClass:NSArray.class]) {
        fputs("Vast 安装失败：Dock 固定项目格式异常，无法更新。\n", stderr);
        return EXIT_FAILURE;
    }
    NSURL *application = [NSURL fileURLWithPath:@"/Applications/Vast.app" isDirectory:YES];
    NSArray *updated = pinnedApplications(current, application);
    if ([updated isEqual:current]) {
        puts("unchanged");
        return EXIT_SUCCESS;
    }
    CFPreferencesSetValue(key, (__bridge CFArrayRef)updated, domain, kCFPreferencesCurrentUser,
                          kCFPreferencesAnyHost);
    if (!CFPreferencesSynchronize(domain, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)) {
        fputs("Vast 安装失败：无法保存当前用户的 Dock 固定项目。\n", stderr);
        return EXIT_FAILURE;
    }
    puts("updated");
    return EXIT_SUCCESS;
}

int main(void) {
    @autoreleasepool {
        if (geteuid() == 0) {
            fputs("Vast 安装失败：不能为 root 写入 Dock 偏好。\n", stderr);
            return EXIT_FAILURE;
        }
        CFStringRef domain = CFSTR("com.apple.dock");
        if (CFPreferencesAppValueIsForced(CFSTR("persistent-apps"), domain)) {
            fputs("Vast 安装：固定项目由设备管理策略控制，保留当前 Dock 设置。\n", stderr);
            puts("unchanged");
            return EXIT_SUCCESS;
        }
        return updatePinnedApplications(domain);
    }
}
