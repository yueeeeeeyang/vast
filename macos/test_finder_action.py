"""从最终安装包验证 macOS 文件关联、快速操作及其文件参数。"""

import argparse
import os
import plistlib
import shlex
import shutil
import struct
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

    def test_bundle_icon_matches_dock_pixels_at_every_standard_size(self):
        """解开交付的 ICNS，逐像素核对每个尺寸的可见图案和透明留白。"""
        contents = self.app / "Contents"
        source = contents / "PlugIns" / self.app_info["NSDockTilePlugIn"] / "Contents/Resources/vast.png"
        icon = contents / "Resources" / self.app_info["CFBundleIconFile"]
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            iconset = work / "bundle.iconset"
            checked("/usr/bin/iconutil", "--convert", "iconset", "--output", iconset, icon)
            for points in (16, 32, 128, 256, 512):
                for scale, suffix in ((1, ""), (2, "@2x")):
                    name = f"icon_{points}x{points}{suffix}.png"
                    with self.subTest(size=name):
                        pixels = points * scale
                        expected = work / "dock.png"
                        checked("/usr/bin/sips", "--resampleHeightWidth", str(pixels), str(pixels),
                                source, "--out", expected)
                        # macOS 的 32 位 BMP 保留透明度，比较解码像素可以排除 PNG 压缩和元数据的差异。
                        buffers = []
                        for image in (expected, iconset / name):
                            self.assertTrue(image.is_file(), f"缺少图标尺寸 {image.name}")
                            bmp = work / "pixels.bmp"
                            checked("/usr/bin/sips", "-s", "format", "bmp", image, "--out", bmp)
                            bitmap = bmp.read_bytes()
                            start, = struct.unpack_from("<I", bitmap, 10)
                            width, height, planes, bits = struct.unpack_from("<iiHH", bitmap, 18)
                            self.assertEqual((width, abs(height), planes, bits), (pixels, pixels, 1, 32))
                            bgra = bitmap[start:start + pixels * pixels * 4]
                            self.assertEqual(len(bgra), pixels * pixels * 4)
                            self.assertEqual(bgra[3], 0, "图标角落应完全透明")
                            self.assertGreater(bgra[(pixels // 2 * pixels + pixels // 2) * 4 + 3], 240)
                            buffers.append(bgra)
                        reference, actual = buffers
                        self.assertTrue(reference[3::4] == actual[3::4], f"{name} 的透明轮廓与 Dock 不一致")
                        if scale == 1 and points in (16, 32):
                            # 两种旧式图标把颜色与遮罩分开保存，重组时半透明像素会有舍入差异。
                            self.assertTrue(all(reference[i:i+3] == actual[i:i+3]
                                                for i in range(0, len(actual), 4) if reference[i+3] == 255),
                                            f"{name} 的不透明图案与 Dock 不一致")
                        else:
                            self.assertTrue(reference == actual, f"{name} 的图案与 Dock 不一致")

    def test_pinned_dock_tile_draws_the_full_transparent_icon_after_quit(self):
        """从解包后的路径加载插件，防止只在源码目录或运行中的应用里读到正确图标。"""
        name = self.app_info["NSDockTilePlugIn"]
        self.assertEqual(name, "VastDockTile.docktileplugin")
        plugin = self.app / "Contents/PlugIns" / name
        contents = plugin / "Contents"
        properties = plistlib.loads((contents / "Info.plist").read_bytes())
        self.assertEqual(properties["CFBundlePackageType"], "BNDL")
        self.assertEqual(properties["NSPrincipalClass"], "VastDockTile")
        executable = contents / "MacOS" / properties["CFBundleExecutable"]
        self.assertEqual(set(checked("/usr/bin/lipo", "-archs", executable).split()), {"arm64", "x86_64"})
        checked("/usr/bin/codesign", "--verify", "--strict", plugin)
        source = contents / "Resources/vast.png"
        icon = source.read_bytes()
        self.assertEqual(icon[:8], b"\x89PNG\r\n\x1a\n")
        self.assertEqual(struct.unpack_from(">II", icon, 16), (544, 544), "Dock 图标缺少对齐相邻图标的留白")
        with tempfile.TemporaryDirectory() as temporary:
            editor = self.app / "Contents/MacOS" / self.app_info["CFBundleExecutable"]
            for architecture in ("arm64", "x86_64"):
                with self.subTest(architecture=architecture):
                    thin = Path(temporary) / architecture
                    checked("/usr/bin/lipo", editor, "-thin", architecture, "-output", thin)
                    self.assertTrue(icon in thin.read_bytes(), f"{architecture} 编辑器未嵌入插件使用的 Dock 图标")
            probe = Path(temporary) / "dock-tile-test"
            checked("xcrun", "clang", "-fobjc-arc", "-Wall", "-Wextra", "-Werror", "-framework", "AppKit",
                    ROOT / "macos/test_dock_tile.m", "-o", probe)
            checked(probe, plugin, source)
            for failure in ("缺少原图", "原图损坏"):
                with self.subTest(failure=failure):
                    damaged = Path(temporary) / failure / name
                    shutil.copytree(plugin, damaged)
                    image = damaged / "Contents/Resources/vast.png"
                    if failure == "缺少原图":
                        image.unlink()
                    else:
                        image.write_bytes(b"invalid PNG")
                    checked(probe, damaged, "--expect-default")

    def test_installer_includes_the_dock_update(self):
        header = ET.parse(self.expanded / "PackageInfo").getroot()
        scripts = self.expanded / "Scripts"
        self.assertEqual(header.find("scripts/postinstall").get("file"), "./postinstall")
        postinstall = scripts / "postinstall"
        self.assertTrue(postinstall.is_file() and os.access(postinstall, os.X_OK))
        updater = scripts / "vast-dock"
        self.assertTrue(updater.is_file() and os.access(updater, os.X_OK))
        self.assertEqual(set(checked("/usr/bin/lipo", "-archs", updater).split()), {"arm64", "x86_64"})

    def test_installer_applies_and_updates_the_finder_icon_on_the_target_volume(self):
        """从实际脚本执行新装、覆盖旧图标和重复安装，核对图标服务最终返回的像素。"""
        scripts = self.expanded / "Scripts"
        helper = scripts / "vast-finder-icon"
        self.assertTrue(helper.is_file() and os.access(helper, os.X_OK))
        self.assertEqual(set(checked("/usr/bin/lipo", "-archs", helper).split()), {"arm64", "x86_64"})
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory).resolve()
            volume = work / "测试卷"
            app = volume / "Applications/Vast.app"
            shutil.copytree(self.app, app)
            image = app / "Contents/PlugIns" / self.app_info["NSDockTilePlugIn"] / "Contents/Resources/vast.png"
            probe = work / "finder-icon-test"
            checked("xcrun", "clang", "-fobjc-arc", "-Wall", "-Wextra", "-Werror", "-framework", "AppKit",
                    ROOT / "macos/test_finder_icon.m", "-o", probe)
            checked("/usr/bin/codesign", "--verify", "--deep", "--strict", app)
            for stage in ("新装", "覆盖旧图标", "重复安装"):
                with self.subTest(stage=stage):
                    if stage == "覆盖旧图标":
                        checked(probe, app, "--set-old-icon")
                        with self.assertRaisesRegex(RuntimeError, "与 Dock 不一致"):
                            checked(probe, app, image)
                    checked(scripts / "postinstall", self.package, "/", volume)
                    checked(probe, app, image)
                    checked("/usr/bin/codesign", "--verify", "--deep", app)

    def test_installer_reports_finder_icon_failures_on_the_target_volume(self):
        """目标应用或图片不可读时，非启动卷也必须返回失败。"""
        postinstall = self.expanded / "Scripts/postinstall"
        with tempfile.TemporaryDirectory() as directory:
            volume = Path(directory).resolve()
            app = volume / "Applications/Vast.app"
            image = app / "Contents/PlugIns" / self.app_info["NSDockTilePlugIn"] / "Contents/Resources/vast.png"
            for problem in ("缺少应用", "缺少原图", "无效图片", "图片截断"):
                with self.subTest(problem=problem):
                    if problem == "缺少原图":
                        shutil.copytree(self.app, app)
                        image.unlink()
                    elif problem == "无效图片":
                        image.write_bytes(b"invalid PNG")
                    elif problem == "图片截断":
                        image.write_bytes((self.app / image.relative_to(app)).read_bytes()[:-12])
                    failed = subprocess.run([postinstall, self.package, "/", volume],
                                            capture_output=True, text=True, timeout=30)
                    self.assertNotEqual(failed.returncode, 0)
                    self.assertTrue(failed.stderr.strip(), "安装错误需要给出原因")

    def test_finder_icon_helper_rejects_a_different_bundle_and_invalid_icon_file(self):
        """安装图标前应核实应用身份以及 Finder 图标文件的类型。"""
        helper = self.expanded / "Scripts/vast-finder-icon"
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory).resolve() / "Applications/Vast.app"
            shutil.copytree(self.app, app)
            plist = app / "Contents/Info.plist"
            original = plist.read_bytes()
            properties = plistlib.loads(original)
            properties["CFBundleIdentifier"] = "com.example.another-app"
            plist.write_bytes(plistlib.dumps(properties))
            with self.assertRaisesRegex(RuntimeError, "标识"):
                checked(helper, app)
            plist.write_bytes(original)
            icon_file = app / "Icon\r"
            # 已有图标可能指向应用以外的文件，安装失败时也要保留该文件。
            outside = Path(directory) / "外部文件"
            outside.write_bytes(b"original")
            icon_file.symlink_to(outside)
            with self.assertRaisesRegex(RuntimeError, "图标"):
                checked(helper, app)
            self.assertTrue(icon_file.is_symlink())
            self.assertEqual(outside.read_bytes(), b"original")

    def test_app_includes_third_party_licenses(self):
        for installed, source in [("JetBrainsMono-OFL.txt", "assets/fonts/JetBrainsMono-OFL.txt"),
                                  ("Sarasa-OFL.txt", "assets/fonts/Sarasa-OFL.txt"),
                                  ("Seti-MIT.txt", "assets/licenses/Seti-MIT.txt"),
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
