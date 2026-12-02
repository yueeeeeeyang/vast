"""从最终安装包验证 macOS 文件关联、快速操作及其文件参数。"""

import argparse
import os
import plistlib
import shlex
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PACKAGE = ROOT / "target/installer/Vast.pkg"
BUNDLE_ID = "io.github.yueeeeeeyang.vast"


def checked(*arguments):
    """运行本机工具，错误时保留系统返回的诊断信息。"""
    result = subprocess.run(arguments, capture_output=True, text=True, timeout=30)
    if result.returncode:
        reason = result.stderr or result.stdout
        raise RuntimeError(f"{arguments[0]} 失败 ({result.returncode})：{reason}")
    return result.stdout


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS 安装包工具")
class FinderPackageTests(unittest.TestCase):
    package = DEFAULT_PACKAGE

    @classmethod
    def setUpClass(cls):
        temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temporary.cleanup)
        cls.expanded = Path(temporary.name).resolve() / "expanded"
        package = cls.package.resolve(strict=True)
        checked("/usr/sbin/pkgutil", "--expand-full", package, cls.expanded)
        cls.payload = cls.expanded / "Payload"
        cls.app = cls.payload / "Applications/Vast.app"
        cls.workflow = cls.payload / "Library/Services/Open in Vast.workflow"
        cls.app_info = plistlib.loads((cls.app / "Contents/Info.plist").read_bytes())
        document = plistlib.loads((cls.workflow / "Contents/document.wflow").read_bytes())
        cls.action = document["actions"][0]["action"]

    def test_application_and_document_types(self):
        header = ET.parse(self.expanded / "PackageInfo").getroot()
        self.assertEqual(header.get("install-location"), "/")
        self.assertEqual(header.get("relocatable"), "false")
        self.assertEqual(header.get("version"), self.app_info["CFBundleShortVersionString"])
        self.assertEqual(header.findall("./relocate/bundle"), [])
        self.assertIn(BUNDLE_ID, [bundle.get("id") for bundle in header.findall("./upgrade-bundle/bundle")])
        self.assertEqual(self.app_info["CFBundleIdentifier"], BUNDLE_ID)
        self.assertEqual(self.app_info["CFBundleExecutable"], "Vast")
        declared = set()
        for document in self.app_info["CFBundleDocumentTypes"]:
            if (document["CFBundleTypeRole"], document.get("LSHandlerRank")) == ("Editor", "Alternate"):
                declared.update(document["LSItemContentTypes"])
        self.assertTrue({"public.text", "public.data"} <= declared, declared)
        checked("/usr/bin/codesign", "--verify", "--strict", self.app)

    def test_dock_launches_the_branded_editor_bundle(self):
        contents = self.app / "Contents"
        self.assertEqual(self.app_info["CFBundlePackageType"], "APPL")
        self.assertFalse(self.app_info.get("LSUIElement"))
        self.assertFalse(self.app_info.get("LSBackgroundOnly"))
        icon = contents / "Resources" / self.app_info["CFBundleIconFile"]
        self.assertEqual(icon.read_bytes()[:4], b"icns")
        editor = contents / "MacOS" / self.app_info["CFBundleExecutable"]
        self.assertTrue(editor.is_file() and os.access(editor, os.X_OK), editor)
        self.assertEqual(set(checked("/usr/bin/lipo", "-archs", editor).split()), {"arm64", "x86_64"})
        self.assertFalse((contents / "Helpers/vast-editor").exists())

    def test_installer_includes_the_dock_update(self):
        header = ET.parse(self.expanded / "PackageInfo").getroot()
        scripts = self.expanded / "Scripts"
        self.assertEqual(header.find("scripts/postinstall").get("file"), "./postinstall")
        postinstall = scripts / "postinstall"
        self.assertTrue(postinstall.is_file() and os.access(postinstall, os.X_OK))
        updater = scripts / "vast-dock"
        self.assertTrue(updater.is_file() and os.access(updater, os.X_OK))
        self.assertEqual(set(checked("/usr/bin/lipo", "-archs", updater).split()), {"arm64", "x86_64"})

    def test_app_includes_third_party_licenses(self):
        for installed, source in [("FiraCode-OFL.txt", "assets/fonts/OFL.txt"),
                                  ("Sarasa-OFL.txt", "assets/fonts/Sarasa-OFL.txt"),
                                  ("jcdc-MIT.txt", "assets/licenses/jcdc-MIT.txt"),
                                  ("egui_term-MIT.txt", "vendor/egui_term/LICENSE"),
                                  ("alacritty_terminal-Apache-2.0.txt",
                                   "assets/licenses/alacritty_terminal-Apache-2.0.txt")]:
            with self.subTest(license=installed):
                self.assertEqual((self.app / "Contents/Resources" / installed).read_bytes(),
                                 (ROOT / source).read_bytes())

    def test_finder_registration_and_portable_payload(self):
        info = plistlib.loads((self.workflow / "Contents/Info.plist").read_bytes())
        service, = info["NSServices"]
        context = service["NSRequiredContext"]
        self.assertEqual(context["NSApplicationIdentifier"], "com.apple.finder")
        self.assertIn("public.data", service["NSSendFileTypes"])
        self.assertEqual(service["NSMessage"], "runWorkflowAsService")
        self.assertIn("Vast", service["NSMenuItem"]["default"])
        for path in self.expanded.rglob("*"):
            if path.is_symlink():
                self.assertTrue(path.resolve(strict=True).is_relative_to(self.expanded), path)
            elif path.is_file():
                # 从包内读取，确保部署时不会依赖本地仓库或开发构建目录。
                contents = path.read_bytes()
                self.assertFalse(os.fsencode(ROOT) in contents, path)
                if path.suffix in {".plist", ".wflow"} or path.parent.name == "Scripts":
                    self.assertFalse(b"/target/release/" in contents, path)

    def test_quick_action_passes_each_selected_path_to_the_packaged_application(self):
        self.assertEqual(self.action["BundleIdentifier"], "com.apple.RunShellScript")
        parameters = self.action["ActionParameters"]
        self.assertEqual(parameters["inputMethod"], 1)
        command = parameters["COMMAND_STRING"]
        self.assertIn("/usr/bin/open", command)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            names = ("a.RS", "笔记.md", "错误 '记录'\n报表.LOG", "README", ".env")
            selected = [root / name for name in names]
            for path in selected:
                path.touch()
            # 仅替换打开文件的系统调用，用空字符记录每次调用的边界和 argv。
            recorder = root / "记录 open 参数"
            recorder.write_text(
                '#!/bin/sh\nprintf "%s\\0" "$@" > "$0.$$"\n', encoding="utf-8"
            )
            recorder.chmod(0o755)
            captured = command.replace("/usr/bin/open", shlex.quote(str(recorder)))
            checked(parameters["shell"], "-c", captured, "工作流", *selected)
            forwarded = []
            for record in root.glob(recorder.name + ".*"):
                argv = record.read_bytes().split(b"\0")[:-1]
                self.assertEqual(argv[:2], [b"-a", b"/Applications/Vast.app"])
                forwarded.extend(argv[2:])
            self.assertCountEqual(forwarded, [os.fsencode(path) for path in selected])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    options, arguments = parser.parse_known_args()
    FinderPackageTests.package = options.package
    unittest.main(argv=[sys.argv[0], *arguments])
