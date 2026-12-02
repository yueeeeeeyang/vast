"""用独立的偏好样本和安装脚本替身验证 Dock 迁移，避免改动测试用户的 Dock。"""

import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest


MACOS = Path(__file__).resolve().parent
APP = "file:///Applications/Vast.app/"
HELPER = APP + "Contents/Helpers/vast-editor"
APP_ATTRIBUTES = {"file-label": "Vast", "dock-extra": True}


def tile(location, **attributes):
    return {"tile-type": "file-tile", "tile-data": {
        "file-data": {"_CFURLString": location, "_CFURLStringType": 15}, **attributes}}


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS Foundation")
class PinnedApplicationsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name)
        source = root / "样本.m"
        source.write_text(r'''
#define main vastDockMain
#include "dock.m"
#undef main
int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc == 2) return updatePinnedApplications((__bridge CFStringRef)@(argv[1]));
        NSData *input = [NSFileHandle.fileHandleWithStandardInput readDataToEndOfFile];
        NSArray *tiles = [NSPropertyListSerialization propertyListWithData:input options:0 format:nil error:nil];
        NSURL *application = [NSURL fileURLWithPath:@"/Applications/Vast.app" isDirectory:YES];
        NSData *result = [NSPropertyListSerialization dataWithPropertyList:pinnedApplications(tiles, application)
            format:NSPropertyListBinaryFormat_v1_0 options:0 error:nil];
        [NSFileHandle.fileHandleWithStandardOutput writeData:result];
    }
}
''', encoding="utf-8")
        cls.executable = root / "dock-test"
        subprocess.run(["xcrun", "clang", "-fobjc-arc", "-Wall", "-Wextra", "-Werror",
                        "-framework", "Foundation", "-I", str(MACOS), source, "-o", cls.executable],
                       check=True, timeout=60)

    def apply(self, tiles):
        result = subprocess.run([self.executable], input=plistlib.dumps(tiles),
                                capture_output=True, check=True, timeout=15)
        return plistlib.loads(result.stdout)

    def test_new_pin_precedes_first_launch_and_remains_unique(self):
        others = [tile("file:///Users/Shared/Vast.app/"), {"tile-type": "spacer-tile"}]
        for existing in ([], others):
            with self.subTest(existing=existing):
                pinned = self.apply(existing)
                self.assertEqual(pinned, [*existing, tile(APP, **APP_ATTRIBUTES)])
                self.assertEqual(self.apply(pinned), pinned)

    def test_upgrade_replaces_helper_in_place_including_its_stale_bookmark(self):
        first = tile("file:///Applications/First.app/", book=b"original")
        last = tile("file:///Applications/Last.app/")
        old = tile(HELPER, book=b"obsolete", **{"file-label": "vast-editor"})
        expected = [first, tile(APP, **APP_ATTRIBUTES), last]
        self.assertEqual(self.apply([first, old, last, old]), expected)
        self.assertEqual(self.apply(expected), expected)

    def test_existing_app_keeps_its_location_and_metadata(self):
        pinned = dict(tile(APP.rstrip("/"), book=b"valid", **{"dock-extra": True}), GUID=12)
        other = tile("file://server/Applications/Vast.app/")
        malformed = {"tile-data": {"file-data": "unrecognized"}}
        self.assertEqual(self.apply([tile(HELPER), other, pinned, malformed, tile(APP)]),
                         [other, pinned, malformed])

    def test_preferences_persist_only_pins_and_reinstall_skips_refresh(self):
        with tempfile.TemporaryDirectory() as temporary:
            domain = Path(temporary).resolve() / "vast-dock-test"
            plist = domain.with_suffix(".plist")
            original = {"persistent-apps": [tile(HELPER, book=b"obsolete")], "unrelated": b"preserved"}
            plist.write_bytes(plistlib.dumps(original))
            for expected_status in ("updated", "unchanged"):
                result = subprocess.run([self.executable, domain], capture_output=True, text=True, timeout=15)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), expected_status)
                self.assertEqual(plistlib.loads(plist.read_bytes()), {
                    **original, "persistent-apps": [tile(APP, **APP_ATTRIBUTES)]})

    def test_existing_pin_refreshes_only_when_plugin_flag_needs_updating(self):
        for attributes in ({}, {"dock-extra": False}, {"dock-extra": True}):
            with self.subTest(attributes=attributes), tempfile.TemporaryDirectory() as temporary:
                domain = Path(temporary).resolve() / "vast-dock-test"
                plist = domain.with_suffix(".plist")
                first = tile("file:///Applications/First.app/", **{"dock-extra": False})
                last = tile("file:///Applications/Last.app/")
                pinned = dict(tile(APP, book=b"valid", **attributes), GUID=12)
                original = {"persistent-apps": [first, pinned, last], "unrelated": b"preserved"}
                plist.write_bytes(plistlib.dumps(original))
                expected_pin = {**pinned, "tile-data": {**pinned["tile-data"], "dock-extra": True}}
                expected = {**original, "persistent-apps": [first, expected_pin, last]}
                first_status = "unchanged" if attributes.get("dock-extra") else "updated"
                for status in (first_status, "unchanged"):
                    result = subprocess.run([self.executable, domain], capture_output=True,
                                            text=True, check=True, timeout=15)
                    self.assertEqual(result.stdout.strip(), status)
                    self.assertEqual(plistlib.loads(plist.read_bytes()), expected)

    def test_invalid_preference_is_rejected_without_overwriting_domain(self):
        with tempfile.TemporaryDirectory() as temporary:
            domain = Path(temporary).resolve() / "vast-dock-test"
            plist = domain.with_suffix(".plist")
            original = plistlib.dumps({"persistent-apps": "invalid"})
            plist.write_bytes(original)
            result = subprocess.run([self.executable, domain], capture_output=True, text=True, timeout=15)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("格式异常", result.stderr)
            self.assertEqual(plist.read_bytes(), original)


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS 安装脚本环境")
class PostInstallTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.calls = self.root / "calls"
        script = (MACOS / "postinstall").read_text(encoding="utf-8")
        # 保留工具复制和权限设置的真实路径，只替换操作用户会话和进程的系统调用。
        commands = {
            "/usr/bin/stat": 'echo "${TEST_CONSOLE_USER:-dockuser}"',
            "/usr/bin/id": 'echo 501',
            "/bin/launchctl": 'printf "%s\\n" "$@" >> "$TEST_CALLS"\n'
                              'echo "${TEST_DOCK_RESULT:-updated}"\nexit "${TEST_DOCK_STATUS:-0}"',
            "/usr/bin/pkill": 'printf "%s\\n" "$@" >> "$TEST_CALLS"\nexit "${TEST_PKILL_STATUS:-0}"',
        }
        for name, body in commands.items():
            mock = self.root / Path(name).name
            mock.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
            mock.chmod(0o755)
            script = script.replace(name, str(mock))
        script = script.replace("/private/tmp/vast-dock.XXXXXXXX", str(self.root / "vast-dock.XXXXXXXX"))
        self.script = self.root / "postinstall"
        self.script.write_text(script, encoding="utf-8")
        (self.root / "vast-dock").write_text("测试工具", encoding="utf-8")

    def install(self, volume="/", **settings):
        return subprocess.run(["/bin/sh", self.script, "Vast.pkg", "/", volume],
                              env={**os.environ, "TEST_CALLS": str(self.calls), **settings},
                              capture_output=True, timeout=15)

    def test_current_user_context_and_scoped_refresh(self):
        self.assertEqual(self.install().returncode, 0)
        arguments = self.calls.read_text().splitlines()
        self.assertEqual(arguments[:6], ["asuser", "501", "/usr/bin/sudo", "-H", "-u", "#501"])
        self.assertFalse(Path(arguments[6]).exists())
        self.assertEqual(arguments[7:], ["-TERM", "-U", "501", "-x", "Dock"])

    def test_offline_volume_and_login_window_skip_user_changes(self):
        self.assertEqual(self.install("/Volumes/Other").returncode, 0)
        for account in ("root", "loginwindow", "_mbsetupuser"):
            self.assertEqual(self.install(TEST_CONSOLE_USER=account).returncode, 0)
        self.assertFalse(self.calls.exists())

    def test_unchanged_pin_skips_refresh_and_errors_propagate(self):
        self.assertEqual(self.install(TEST_DOCK_RESULT="unchanged").returncode, 0)
        self.assertEqual(self.install(TEST_DOCK_STATUS="6").returncode, 6)
        self.assertNotEqual(self.install(TEST_DOCK_RESULT="invalid").returncode, 0)
        self.assertNotIn("Dock", self.calls.read_text().splitlines())
        self.assertEqual(self.install(TEST_PKILL_STATUS="1").returncode, 0)
        self.assertEqual(self.install(TEST_PKILL_STATUS="3").returncode, 3)


if __name__ == "__main__":
    unittest.main()
