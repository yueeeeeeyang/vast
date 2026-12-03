#import <AppKit/AppKit.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

// 图标助手由安装器以 root 运行，只允许写入安装器拥有的应用和既有图标。
static BOOL trustedOwner(const struct stat *status) {
    return geteuid() != 0 || (status->st_uid == 0 && !(status->st_mode & (S_IWGRP | S_IWOTH)));
}

static int fail(NSString *path, NSString *reason) {
    fprintf(stderr, "Vast 安装失败：%s（%s）。\n", reason.UTF8String, path.UTF8String);
    return EXIT_FAILURE;
}

// 从已打开的应用目录读取包内普通文件，逐级禁止符号链接，避免安装器跨出指定应用。
static NSData *readResource(int directory, const char *relativePath) {
    int descriptor = openat(directory, relativePath, O_RDONLY | O_NONBLOCK | O_NOFOLLOW_ANY | O_CLOEXEC);
    if (descriptor < 0) return nil;
    NSFileHandle *file = [[NSFileHandle alloc] initWithFileDescriptor:descriptor closeOnDealloc:YES];
    struct stat status;
    if (fstat(descriptor, &status) != 0 || !S_ISREG(status.st_mode) || !trustedOwner(&status)) return nil;
    return [file readDataToEndOfFileAndReturnError:nil];
}

// 目录句柄固定实际目标；调用只接收路径的 AppKit 前复核它仍是同一应用。
static int applyFinderIcon(NSString *path, int directory) {
    struct stat bundle;
    if (fstat(directory, &bundle) != 0 || !trustedOwner(&bundle)) {
        return fail(path, @"应用目录的属主或写权限异常");
    }
    NSData *plist = readResource(directory, "Contents/Info.plist");
    id info = plist ? [NSPropertyListSerialization propertyListWithData:plist options:NSPropertyListImmutable
                                                                 format:NULL error:nil] : nil;
    if (![info isKindOfClass:NSDictionary.class] ||
        ![info[@"CFBundleIdentifier"] isEqual:@"io.github.yueeeeeeyang.vast"] ||
        ![info[@"NSDockTilePlugIn"] isEqual:@"VastDockTile.docktileplugin"]) {
        return fail(path, @"无法确认 Vast 应用和 Dock 插件的标识");
    }
    NSData *png = readResource(directory, "Contents/PlugIns/VastDockTile.docktileplugin/Contents/Resources/vast.png");
    const unsigned char signature[] = {137, 80, 78, 71, 13, 10, 26, 10};
    // AppKit 会接受尚未下载完整的 PNG；安装载荷必须含有完整的 IEND 结束块。
    const unsigned char endChunk[] = {0, 0, 0, 0, 'I', 'E', 'N', 'D', 174, 66, 96, 130};
    const unsigned char *bytes = png.bytes;
    if (png.length < sizeof(signature) + sizeof(endChunk) || memcmp(bytes, signature, sizeof(signature)) ||
        memcmp(bytes + png.length - sizeof(endChunk), endChunk, sizeof(endChunk))) {
        return fail(path, @"Dock 图标缺失或不是有效的 PNG");
    }
    NSImage *image = [[NSImage alloc] initWithData:png];
    if (!image.isValid) return fail(path, @"无法解码 Dock 图标");

    // Finder 将自定图标写入此文件的资源分支。升级时保留正常文件，拒绝硬链接和符号链接。
    struct stat existing;
    if (fstatat(directory, "Icon\r", &existing, AT_SYMLINK_NOFOLLOW) == 0) {
        if (!S_ISREG(existing.st_mode) || existing.st_nlink != 1 || !trustedOwner(&existing)) {
            return fail(path, @"现有 Finder 图标文件类型、属主或权限异常");
        }
    } else if (errno != ENOENT) {
        return fail(path, @"无法检查现有 Finder 图标");
    }
    struct stat current;
    if (lstat(path.fileSystemRepresentation, &current) != 0 ||
        current.st_dev != bundle.st_dev || current.st_ino != bundle.st_ino) {
        return fail(path, @"应用目录已被替换");
    }
    if (![NSWorkspace.sharedWorkspace setIcon:image forFile:path options:0]) {
        return fail(path, @"系统未能写入 Finder 自定图标");
    }
    return EXIT_SUCCESS;
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        NSString *path = argc == 2 ? [NSFileManager.defaultManager
            stringWithFileSystemRepresentation:argv[1] length:strlen(argv[1])] : nil;
        if (!path.isAbsolutePath || ![path hasSuffix:@"/Applications/Vast.app"] ||
            [path.pathComponents containsObject:@".."] || [path.pathComponents containsObject:@"."]) {
            fputs("Vast 安装失败：图标工具需要安装卷上 Applications/Vast.app 的绝对路径。\n", stderr);
            return EXIT_FAILURE;
        }
        // macOS 可通过 /var 等别名给出卷根；Applications 和应用本身必须是实际目录。
        NSString *volume = path.stringByDeletingLastPathComponent.stringByDeletingLastPathComponent;
        char resolved[PATH_MAX];
        if (!realpath(volume.fileSystemRepresentation, resolved)) return fail(path, @"无法定位安装卷");
        NSString *root = [NSFileManager.defaultManager stringWithFileSystemRepresentation:resolved
                                                                                   length:strlen(resolved)];
        path = [root stringByAppendingPathComponent:@"Applications/Vast.app"];
        int directory = open(path.fileSystemRepresentation, O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC);
        if (directory < 0) return fail(path, @"无法打开实际安装的应用目录");
        int result = applyFinderIcon(path, directory);
        if (close(directory) != 0) return fail(path, @"无法关闭应用目录");
        return result;
    }
}
