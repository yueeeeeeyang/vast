"""在独立的临时应用副本上通过 Launch Services 验证已打包的编辑器和 Dock 身份。"""

import argparse
import json
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import uuid
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PACKAGE = ROOT / "target/installer/Vast.pkg"
LSREGISTER = Path("/System/Library/Frameworks/CoreServices.framework/Frameworks/"
                  "LaunchServices.framework/Support/lsregister")

# 窗口归属和层级是公开元数据，无需读取窗口标题、截屏或申请辅助功能权限。
PROBE = r"""
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import "launcher.m"
int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc < 4 || argc > 6) return 1;
        NSString *identifier = @(argv[1]), *path = @(argv[2]), *action = @(argv[3]);
        NSArray *windows = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
        if (!windows) return 2;
        NSMutableArray *records = [NSMutableArray array];
        for (NSRunningApplication *app in
             [NSRunningApplication runningApplicationsWithBundleIdentifier:identifier]) {
            if (![app.bundleURL.path isEqualToString:path]) continue;
            if ([action isEqualToString:@"stop"]) {
                if (![app forceTerminate] && !app.terminated) return 3;
                continue;
            }
            NSUInteger count = 0;
            NSDictionary *bounds = nil;
            for (NSDictionary *window in windows) {
                if ([window[(NSString *)kCGWindowOwnerPID] intValue] == app.processIdentifier &&
                    [window[(NSString *)kCGWindowLayer] intValue] == 0) {
                    count++;
                    bounds = window[(NSString *)kCGWindowBounds];
                }
            }
            if ([action isEqualToString:@"new-window"]) {
                CGRect rect;
                if (count != 1 || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bounds, &rect)) return 4;
                // Quartz 从主屏左上角计量，AppKit 用主屏左下角作原点。
                rect.origin.y = NSMaxY(NSScreen.screens.firstObject.frame) - NSMaxY(rect);
                for (NSScreen *screen in NSScreen.screens) {
                    if (NSPointInRect(NSMakePoint(NSMidX(rect), NSMidY(rect)), screen.frame)) {
                        NSArray *arguments = [NSProcessInfo.processInfo.arguments subarrayWithRange:NSMakeRange(4, argc - 4)];
                        launchCascadedWindow([NSBundle bundleWithURL:app.bundleURL], arguments, rect, screen);
                        // 保持异步启动请求的事件循环，直至测试端确认新窗口已出现。
                        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:25]];
                        return 5;
                    }
                }
                return 4;
            }
            [records addObject:@{@"pid": @(app.processIdentifier),
                @"regular": @(app.activationPolicy == NSApplicationActivationPolicyRegular),
                @"executable": app.executableURL.path ?: @"", @"windows": @(count), @"bounds": bounds ?: @{},
                @"hidden": @(app.hidden), @"ready": @(app.finishedLaunching)}];
        }
        NSData *result = [NSJSONSerialization dataWithJSONObject:records options:0 error:nil];
        return !result || fwrite(result.bytes, 1, result.length, stdout) != result.length;
    }
}
"""


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS AppKit")
class OpenPanelTests(unittest.TestCase):
    def test_single_file_folder_cancel_and_panel_failure(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            probe = root / "open-panel"
            subprocess.run(["/usr/bin/clang", "-fobjc-arc", "-Wall", "-Wextra", "-Werror",
                            "-framework", "AppKit", Path(__file__).with_name("test_open_panel.m"),
                            "-o", probe], check=True, timeout=60)
            directory = root / "文件夹 #1"
            directory.mkdir()
            document = directory / "阅读 说明.md"
            document.touch()
            for path in (directory, document):
                result = subprocess.run([probe, "open", path], capture_output=True,
                                        check=True, text=True, timeout=5)
                self.assertEqual(result.stdout.rstrip("\n"), str(path))
            for action, expected in (("cancel", 1), ("abort", 2), ("open", 2)):
                result = subprocess.run([probe, action], capture_output=True, timeout=5)
                self.assertEqual(result.returncode, expected)
                self.assertEqual(result.stdout, b"")


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS Launch Services")
class LauncherTests(unittest.TestCase):
    package = DEFAULT_PACKAGE

    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        subprocess.run(["/usr/sbin/pkgutil", "--expand-full", cls.package.resolve(strict=True),
                        root / "expanded"], check=True, timeout=60)
        cls.packaged = root / "expanded/Payload/Applications/Vast.app"
        cls.probe = root / "inspect"
        subprocess.run(["/usr/bin/clang", "-x", "objective-c", "-fobjc-arc",
                        "-Wall", "-Wextra", "-Werror", "-framework", "AppKit",
                        "-framework", "CoreGraphics", "-I", Path(__file__).parent,
                        "-", "-o", cls.probe],
                       input=PROBE, text=True, check=True, timeout=60)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.bundle = self.root / "移动后的 Vast.app"
        shutil.copytree(self.packaged, self.bundle, symlinks=True)
        info = self.bundle / "Contents/Info.plist"
        properties = plistlib.loads(info.read_bytes())
        self.assertFalse(properties.get("LSUIElement", False),
                         "安装包的入口被声明为后台代理，会把文档窗口交给独立的辅助进程")
        self.identifier = f"test.vast.launcher.x{uuid.uuid4().hex}"
        properties["CFBundleIdentifier"] = self.identifier
        info.write_bytes(plistlib.dumps(properties))
        self.executable = self.bundle / "Contents/MacOS" / properties["CFBundleExecutable"]
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--identifier",
                        self.identifier, self.bundle], check=True, timeout=30)
        subprocess.run([LSREGISTER, "-f", self.bundle], check=True, timeout=15)
        self.addCleanup(subprocess.run, [LSREGISTER, "-u", self.bundle], check=True, timeout=15)
        self.addCleanup(self.stop)

    def inspect(self, action="list"):
        """只查询或操作同时匹配此用例路径与唯一标识的应用实例。"""
        output = subprocess.check_output([self.probe, self.identifier, self.bundle, action], timeout=5)
        return json.loads(output)

    def stop(self):
        self.inspect("stop")
        self.wait_for(lambda: not self.inspect(), "测试应用没有退出")

    def open(self, *arguments, background=True):
        flags = ["-g"] if background else []
        subprocess.run(["/usr/bin/open", *flags, "-a", self.bundle, *arguments],
                       check=True, timeout=15)

    def wait_for(self, observe, description):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            result = observe()
            if result:
                return result
            time.sleep(0.1)
        self.fail(description)

    def windows(self, count):
        """核对每个文档窗口都属于可固定在 Dock 的应用包主程序，并返回进程标识。"""
        def ready():
            apps = self.inspect()
            if len(apps) == count and all(app["windows"] == 1 for app in apps):
                for app in apps:
                    self.assertTrue(app["regular"], app)
                    self.assertEqual(app["executable"], str(self.executable), app)
                return {app["pid"] for app in apps}
        return self.wait_for(ready, f"未出现 {count} 个独立的 Vast 应用窗口")

    def assert_documents(self, paths, pids):
        """按系统文件描述符匹配测试文档与窗口进程，特殊文件名无需解析或转义。"""
        def owners():
            opened = []
            for path in paths:
                result = subprocess.run(["/usr/sbin/lsof", "-t", "-a", "-p",
                                         ",".join(map(str, pids)), "--", path],
                                        capture_output=True, text=True, timeout=10)
                if result.returncode == 1 and not result.stderr and not result.stdout:
                    return False
                result.check_returncode()
                processes = set(map(int, result.stdout.split()))
                self.assertEqual(len(processes), 1, (path, processes))
                opened.extend(processes)
            self.assertEqual(len(set(opened)), len(paths))
            return True
        self.wait_for(owners, f"窗口未打开全部指定文件：{paths}")

    def files(self, *names):
        paths = [self.root / name for name in names]
        for path in paths:
            path.write_text("Vast 集成测试\n", encoding="utf-8")
        return paths

    def test_finder_opens_multiple_files_in_cold_and_running_app(self):
        paths = self.files("日志 '参考'.log", "README", "含空格\n的文件.md", ".env")
        self.open(*paths[:2])
        self.assert_documents(paths[:2], self.windows(2))
        self.open(*paths[2:])
        self.assert_documents(paths, self.windows(4))

    def test_packaged_class_opens_from_finder_and_produces_java(self):
        document = self.root / "成绩 样本.CLASS"
        shutil.copyfile(ROOT / "tests/fixtures/java_class/Score.class", document)
        self.open(document)
        pids = self.windows(1)
        self.assert_documents([document], pids)
        source = subprocess.check_output([self.executable, "--vast-decompile-class", document],
                                         encoding="utf-8", timeout=10)
        self.assertIn("record Score(int points)", source)
        self.assertIn("int clamp()", source)
        self.assertEqual(self.windows(1), pids)

    def test_normal_launch_opens_one_draft_without_a_terminal(self):
        self.open(background=False)
        process, = self.windows(1)
        tty = subprocess.check_output(["/bin/ps", "-o", "tty=", "-p", str(process)],
                                      text=True, timeout=5)
        self.assertEqual(tty.strip(), "??")

    def test_new_window_keeps_the_original_document_in_its_own_process(self):
        self.check_new_window()

    def test_selected_file_opens_in_its_own_cascaded_window(self):
        selected, = self.files("新文档 '中文'\n记录.txt")
        self.check_new_window(selected)

    def assert_shell_directory(self, process, directory):
        """向系统查询独立窗口的子进程，确认 Shell 已取得指定的工作目录。"""
        def shell_has_working_directory():
            children = subprocess.run(["/usr/bin/pgrep", "-P", str(process)],
                                      capture_output=True, text=True, timeout=5)
            if children.returncode == 1:
                return False
            children.check_returncode()
            result = subprocess.run(["/usr/sbin/lsof", "-t", "-a", "-p",
                                     ",".join(children.stdout.split()), "-d", "cwd", "--",
                                     directory], capture_output=True, text=True, timeout=10)
            if result.returncode == 1 and not result.stderr:
                return False
            result.check_returncode()
            return bool(result.stdout.strip())

        self.wait_for(shell_has_working_directory, "独立终端的 Shell 未在指定目录启动")

    def test_finder_document_after_terminal_launch_opens_in_another_window(self):
        directory = self.root / "初始终端目录"
        directory.mkdir()
        self.open("--args", "--vast-terminal", directory)
        terminal, = self.windows(1)
        self.assert_shell_directory(terminal, directory)
        selected, = self.files("Finder 文档.txt")
        self.open(selected)
        windows = self.windows(2)
        self.assertIn(terminal, windows)
        self.assert_documents([selected], windows - {terminal})

    def test_terminal_opens_in_its_own_cascaded_window_and_directory(self):
        directory = self.root / "工作 '目录'\n含换行"
        directory.mkdir()
        self.check_new_window(terminal_directory=directory)

    def check_new_window(self, selected=None, terminal_directory=None):
        document, = self.files("已有的文档.txt")
        self.open(document)
        original = self.windows(1)
        self.assert_documents([document], original)
        command = [self.probe, self.identifier, self.bundle, "new-window"]
        if selected:
            command.append(selected)
        if terminal_directory:
            command.extend(["--vast-terminal", terminal_directory])
        with subprocess.Popen(command) as request:
            try:
                both = self.windows(2)
            finally:
                request.terminate()
                request.wait(timeout=5)
        self.assertTrue(original < both)
        self.assert_documents([document], both)
        self.assert_documents([document], original)
        if selected:
            self.assert_documents([selected], both - original)
        if terminal_directory:
            child_window, = both - original
            self.assert_shell_directory(child_window, terminal_directory)

        def staggered():
            bounds = [app["bounds"] for app in self.inspect() if app["windows"] == 1]
            if len(bounds) != 2:
                return False
            parent, child = bounds
            # 等新窗口达到最终尺寸，避免把启动期间短暂的居中位置当成错开。
            return ((parent["Width"], parent["Height"]) == (child["Width"], child["Height"])
                    and max(abs(parent["X"] - child["X"]), abs(parent["Y"] - child["Y"])) >= 16)

        self.wait_for(staggered, "新窗口完成布局后仍与原窗口重合")

    def test_reopen_restores_the_existing_hidden_window(self):
        self.open("-j")
        def hidden_window():
            apps = self.inspect()
            if len(apps) == 1 and apps[0]["ready"] and apps[0]["hidden"]:
                return {apps[0]["pid"]}
        initial = self.wait_for(hidden_window, "测试应用未进入隐藏状态")
        self.open(background=False)
        self.assertEqual(self.windows(1), initial)

    def test_open_arguments_are_forwarded_as_separate_documents(self):
        paths = self.files("多词 路径.sql", "no-extension")
        self.open("--args", *paths)
        self.assert_documents(paths, self.windows(2))

    def test_missing_document_does_not_prevent_opening_the_next_argument(self):
        valid, = self.files("可正常打开.log")
        self.open("--args", self.root / "不存在", valid)
        self.assert_documents([valid], self.windows(2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    options, arguments = parser.parse_known_args()
    LauncherTests.package = options.package
    unittest.main(argv=[sys.argv[0], *arguments])
