"""用独立的偏好样本和安装脚本替身验证应用图标与 Dock 迁移。"""

import hashlib
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest


MACOS = Path(__file__).resolve().parent
APP = "file:///Applications/Vast.app/"
HELPER = APP + "Contents/Helpers/vast-editor"
APP_ATTRIBUTES = {"file-label": "Vast", "dock-extra": True}
DIGEST = hashlib.sha256(b"Vast Dock").hexdigest()


def tile(location, **attributes):
    return {"tile-type": "file-tile", "tile-data": {
        "file-data": {"_CFURLString": location, "_CFURLStringType": 15}, **attributes}}


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS Foundation")
class DockTestCase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        root = Path(temporary.name)
        source = root / "样本.m"
        source.write_text(r'''
#import <Foundation/Foundation.h>
#define CFPreferencesAppValueIsForced(key, domain) (getenv("TEST_MANAGED_DOCK") != NULL)
#define main vastDockMain
#include "dock.m"
#undef main
int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc == 3) {
            NSDictionary *environment = NSProcessInfo.processInfo.environment;
            CFStringRef dock = (__bridge CFStringRef)environment[@"TEST_DOCK_DOMAIN"];
            CFStringRef installer = (__bridge CFStringRef)environment[@"TEST_INSTALLER_DOMAIN"];
            if (!dock || !installer) return EXIT_FAILURE;
            if (strcmp(argv[1], "prepare") == 0) return prepareDockRefresh(dock, installer, @(argv[2]));
            if (strcmp(argv[1], "confirm") == 0) return confirmDockRefresh(installer, @(argv[2]));
            return EXIT_FAILURE;
        }
        if (argc != 1) return EXIT_FAILURE;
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

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.dock_plist = self.root / "dock.plist"
        self.installer_plist = self.root / "installer.plist"
        self.environment = {**os.environ, "TEST_DOCK_DOMAIN": str(self.dock_plist.with_suffix("")),
                            "TEST_INSTALLER_DOMAIN": str(self.installer_plist.with_suffix(""))}

    def preferences(self, action, digest=DIGEST, **settings):
        return subprocess.run([self.executable, action, digest], env={**self.environment, **settings},
                              capture_output=True, text=True, timeout=15)


class PinnedApplicationsTests(DockTestCase):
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
        original = {"persistent-apps": [tile(HELPER, book=b"obsolete")], "unrelated": b"preserved"}
        self.dock_plist.write_bytes(plistlib.dumps(original))
        self.installer_plist.write_bytes(plistlib.dumps({"unrelated": "保留"}))
        for expected_status in ("updated", "unchanged"):
            result = self.preferences("prepare")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), expected_status)
            self.assertEqual(plistlib.loads(self.dock_plist.read_bytes()), {
                **original, "persistent-apps": [tile(APP, **APP_ATTRIBUTES)]})
            self.assertEqual(self.preferences("confirm").returncode, 0)
            self.assertEqual(plistlib.loads(self.installer_plist.read_bytes()), {
                "unrelated": "保留", "DockIconSHA256": DIGEST})

    def test_existing_pin_refreshes_only_when_plugin_flag_needs_updating(self):
        for attributes in ({}, {"dock-extra": False}, {"dock-extra": True}):
            with self.subTest(attributes=attributes):
                first = tile("file:///Applications/First.app/", **{"dock-extra": False})
                last = tile("file:///Applications/Last.app/")
                pinned = dict(tile(APP, book=b"valid", **attributes), GUID=12)
                original = {"persistent-apps": [first, pinned, last], "unrelated": b"preserved"}
                self.dock_plist.write_bytes(plistlib.dumps(original))
                self.assertEqual(self.preferences("confirm").returncode, 0)
                expected_pin = {**pinned, "tile-data": {**pinned["tile-data"], "dock-extra": True}}
                expected = {**original, "persistent-apps": [first, expected_pin, last]}
                first_status = "unchanged" if attributes.get("dock-extra") else "updated"
                for status in (first_status, "unchanged"):
                    result = self.preferences("prepare")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.strip(), status)
                    self.assertEqual(plistlib.loads(self.dock_plist.read_bytes()), expected)
                    self.assertEqual(self.preferences("confirm").returncode, 0)

    def test_invalid_preference_is_rejected_without_overwriting_domain(self):
        original = plistlib.dumps({"persistent-apps": "invalid"})
        self.dock_plist.write_bytes(original)
        result = self.preferences("prepare")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("格式异常", result.stderr)
        self.assertEqual(self.dock_plist.read_bytes(), original)
        self.assertFalse(self.installer_plist.exists())

    def test_malformed_refresh_record_is_replaced_after_confirmation(self):
        self.dock_plist.write_bytes(plistlib.dumps({"persistent-apps": [tile(APP, **APP_ATTRIBUTES)]}))
        for former in ("invalid", 123):
            with self.subTest(former=former):
                self.installer_plist.write_bytes(plistlib.dumps({"DockIconSHA256": former}))
                result = self.preferences("prepare")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), "updated")
                self.assertIn("格式异常", result.stderr)
                self.assertEqual(self.preferences("confirm").returncode, 0)
                self.assertEqual(self.preferences("prepare").stdout.strip(), "unchanged")


class PostInstallTests(DockTestCase):
    def setUp(self):
        super().setUp()
        self.calls = self.root / "calls"
        self.icon = self.root / "vast.png"
        self.icon.write_bytes(b"Vast Dock")
        script = (MACOS / "postinstall").read_text(encoding="utf-8")
        # 保留摘要计算、辅助工具调用及偏好持久化，只替换提权、用户会话和进程操作。
        commands = {
            "/usr/bin/stat": 'echo "console-user" >> "$TEST_CALLS"\necho "${TEST_CONSOLE_USER:-dockuser}"',
            "/usr/bin/id": 'echo 501',
            "/bin/launchctl": 'printf "%s\\n" "$@" >> "$TEST_CALLS"\n'
                              'shift 6\n'
                              'if [ "${TEST_DOCK_STATUS:-0}" -ne 0 ]; then exit "$TEST_DOCK_STATUS"; fi\n'
                              'if [ "${TEST_DOCK_RESULT:-}" ]; then echo "$TEST_DOCK_RESULT"; exit 0; fi\n'
                              'exec "$@"',
            "/usr/bin/pkill": 'printf "%s\\n" "$@" >> "$TEST_CALLS"\nexit "${TEST_PKILL_STATUS:-0}"',
        }
        for name, body in commands.items():
            mock = self.root / Path(name).name
            mock.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
            mock.chmod(0o755)
            script = script.replace(name, str(mock))
        script = script.replace("/private/tmp/vast-dock.XXXXXXXX", str(self.root / "vast-dock.XXXXXXXX"))
        resource = "/Applications/Vast.app/Contents/PlugIns/VastDockTile.docktileplugin/Contents/Resources/vast.png"
        self.assertIn(resource, script)
        script = script.replace(resource, str(self.icon))
        self.script = self.root / "postinstall"
        self.script.write_text(script, encoding="utf-8")
        shutil.copyfile(self.executable, self.root / "vast-dock")
        # 使用安装脚本同目录的替身，核对带空格的卷路径始终作为一个参数交付。
        finder_icon = self.root / "vast-finder-icon"
        finder_icon.write_text(
            '#!/bin/sh\n[ "$#" -eq 1 ] || exit 64\n'
            'printf "finder-icon\\n%s\\n" "$1" >> "$TEST_CALLS"\nexit "${TEST_FINDER_ICON_STATUS:-0}"\n',
            encoding="utf-8")
        finder_icon.chmod(0o755)

    def install(self, volume="/", **settings):
        return subprocess.run(["/bin/sh", self.script, "Vast.pkg", "/", volume],
                              env={**self.environment, "TEST_CALLS": str(self.calls), **settings},
                              capture_output=True, timeout=15)

    def test_current_user_context_and_scoped_refresh(self):
        self.assertEqual(self.install().returncode, 0)
        arguments = self.calls.read_text().splitlines()
        context = ["asuser", "501", "/usr/bin/sudo", "-H", "-u", "#501"]
        self.assertEqual(arguments[:3], ["finder-icon", "/Applications/Vast.app", "console-user"])
        self.assertEqual(arguments[3:9], context)
        self.assertFalse(Path(arguments[9]).exists())
        self.assertEqual(arguments[10:], ["prepare", DIGEST, "-TERM", "-U", "501", "-x", "Dock",
                                          *context, arguments[9], "confirm", DIGEST])

    def test_offline_volume_and_login_window_skip_user_changes(self):
        self.icon.unlink()
        self.assertEqual(self.install("/Volumes/Other System/").returncode, 0)
        expected = ["finder-icon", "/Volumes/Other System/Applications/Vast.app"]
        for account in ("root", "loginwindow", "_mbsetupuser"):
            self.assertEqual(self.install(TEST_CONSOLE_USER=account).returncode, 0)
            expected.extend(["finder-icon", "/Applications/Vast.app", "console-user"])
        self.assertEqual(self.calls.read_text().splitlines(), expected)

    def test_finder_icon_error_stops_install_before_dock_or_user_lookup(self):
        result = self.install(TEST_FINDER_ICON_STATUS="7")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.calls.read_text().splitlines(), ["finder-icon", "/Applications/Vast.app"])
        self.assertFalse(self.dock_plist.exists())
        self.assertFalse(self.installer_plist.exists())

    def test_invalid_volume_is_rejected_before_any_icon_change(self):
        for volume in ("", "Other System"):
            with self.subTest(volume=volume):
                result = self.install(volume)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("绝对路径".encode(), result.stderr)
                self.assertFalse(self.calls.exists())

    def test_unchanged_pin_skips_refresh_and_errors_propagate(self):
        self.assertEqual(self.install(TEST_DOCK_RESULT="unchanged").returncode, 0)
        self.assertEqual(self.install(TEST_DOCK_STATUS="6").returncode, 6)
        self.assertNotEqual(self.install(TEST_DOCK_RESULT="invalid").returncode, 0)
        self.assertNotIn("Dock", self.calls.read_text().splitlines())
        self.assertEqual(self.install(TEST_PKILL_STATUS="1").returncode, 0)
        self.assertEqual(plistlib.loads(self.installer_plist.read_bytes())["DockIconSHA256"], DIGEST)
        self.icon.write_bytes(b"changed")
        self.assertEqual(self.install(TEST_PKILL_STATUS="3").returncode, 3)
        self.assertEqual(plistlib.loads(self.installer_plist.read_bytes())["DockIconSHA256"], DIGEST)
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(plistlib.loads(self.installer_plist.read_bytes())["DockIconSHA256"],
                         hashlib.sha256(self.icon.read_bytes()).hexdigest())

    def test_upgrade_refreshes_loaded_plugin_once_per_icon_digest(self):
        existing = dict(tile(APP, book=b"valid", **APP_ATTRIBUTES), GUID=12)
        original = {"persistent-apps": [existing], "unrelated": "保留"}
        self.dock_plist.write_bytes(plistlib.dumps(original))
        cases = ((b"Vast Dock", 1), (b"Vast Dock", 1), (b"changed", 2))
        for installs, (icon, refresh_count) in enumerate(cases, start=1):
            self.icon.write_bytes(icon)
            result = self.install()
            self.assertEqual(result.returncode, 0, result.stderr)
            calls = self.calls.read_text().splitlines()
            self.assertEqual(calls.count("/Applications/Vast.app"), installs)
            self.assertEqual(calls.count("Dock"), refresh_count)
            self.assertEqual(plistlib.loads(self.dock_plist.read_bytes()), original)
            self.assertEqual(plistlib.loads(self.installer_plist.read_bytes())["DockIconSHA256"],
                             hashlib.sha256(icon).hexdigest())

    def test_failed_refresh_of_changed_pin_with_same_digest_can_be_retried(self):
        self.assertEqual(self.preferences("confirm").returncode, 0)
        self.dock_plist.write_bytes(plistlib.dumps({"persistent-apps": [tile(APP, **{"dock-extra": False})]}))
        self.assertEqual(self.install(TEST_PKILL_STATUS="3").returncode, 3)
        self.assertNotIn("confirm", self.calls.read_text().splitlines())
        prepared = plistlib.loads(self.dock_plist.read_bytes())["persistent-apps"]
        self.assertEqual(prepared, [tile(APP, **{"dock-extra": True})])
        for _ in range(2):
            result = self.install()
            self.assertEqual(result.returncode, 0, result.stderr)
        actions = self.calls.read_text().splitlines()
        self.assertEqual(actions.count("Dock"), 2)
        self.assertEqual(actions.count("confirm"), 1)
        self.assertEqual(plistlib.loads(self.installer_plist.read_bytes())["DockIconSHA256"], DIGEST)

    def test_managed_dock_skips_pin_and_refresh(self):
        original = plistlib.dumps({"persistent-apps": [tile(HELPER)]})
        self.dock_plist.write_bytes(original)
        result = self.install(TEST_MANAGED_DOCK="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("设备管理".encode(), result.stderr)
        actions = self.calls.read_text().splitlines()
        self.assertNotIn("Dock", actions)
        self.assertNotIn("confirm", actions)
        self.assertEqual(self.dock_plist.read_bytes(), original)
        self.assertFalse(self.installer_plist.exists())

    def test_unreadable_icon_rejects_install_before_changing_preferences(self):
        self.icon.unlink()
        self.assertNotEqual(self.install().returncode, 0)
        self.assertEqual(self.calls.read_text().splitlines(), ["finder-icon", "/Applications/Vast.app", "console-user"])
        self.assertFalse(self.dock_plist.exists())
        self.assertFalse(self.installer_plist.exists())


if __name__ == "__main__":
    unittest.main()
