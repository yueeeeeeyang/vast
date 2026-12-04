"""从当前源码构建可在 Intel 和 Apple Silicon 上安装的系统级组件包。"""

import argparse
import codecs
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
BUNDLE_ID = "io.github.yueeeeeeyang.vast"


def write_plist(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(value))


def run(*args, timeout=120):
    subprocess.run(args, cwd=ROOT, check=True, timeout=timeout)


def build_editors(target_dir, package_id):
    """编译两种架构并返回编辑器和它们共用的 Dock 图标；图标不一致时终止打包。"""
    editors = []
    dock_icons = []
    for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
        output = subprocess.check_output(
            ["cargo", "build", "--release", "--locked", "--bin", "vast", "--target", target,
             "--message-format=json-render-diagnostics"], cwd=ROOT, timeout=3600)
        # 增量构建也会报告当前 OUT_DIR，避免把旧缓存或依赖包生成的图标放入插件。
        output_dirs = {Path(message["out_dir"]) for message in map(json.loads, output.splitlines())
                       if message.get("reason") == "build-script-executed" and message["package_id"] == package_id}
        if len(output_dirs) != 1:
            raise ValueError(f"无法确定 {target} 的 Vast 构建脚本输出目录")
        dock_icons.append((output_dirs.pop() / "vast-dock.png").read_bytes())
        editors.append(target_dir / target / "release/vast")
    if dock_icons[0] != dock_icons[1]:
        raise ValueError("两个 macOS 架构生成的 Dock 图标不一致")
    return editors, dock_icons[0]


def make_dock_tile_plugin(contents, version, dock_icon):
    """生成与编辑器使用同一原图的通用 Dock 插件，返回待签名的插件包。"""
    plugin = contents / "PlugIns/VastDockTile.docktileplugin"
    executable = plugin / "Contents/MacOS/VastDockTile"
    resources = plugin / "Contents/Resources"
    executable.parent.mkdir(parents=True)
    resources.mkdir()
    (resources / "vast.png").write_bytes(dock_icon)
    run("xcrun", "clang", "-arch", "arm64", "-arch", "x86_64", "-mmacosx-version-min=11.0",
        "-bundle", "-fobjc-arc", "-Wall", "-Wextra", "-Werror", "-framework", "AppKit",
        ROOT / "macos/dock_tile.m", "-o", executable)
    write_plist(plugin / "Contents/Info.plist", {
        "CFBundleIdentifier": BUNDLE_ID + ".dock-tile",
        "CFBundleExecutable": executable.name,
        "CFBundlePackageType": "BNDL",
        "CFBundleVersion": version,
        "NSPrincipalClass": "VastDockTile",
    })
    return plugin


def make_bundle_icon(source, destination):
    """从 Dock 的透明画布生成 Finder 需要的标准和 Retina 图标，保留相同的留白与中心。"""
    with tempfile.TemporaryDirectory() as temporary:
        iconset = Path(temporary) / "Vast.iconset"
        iconset.mkdir()
        for points in (16, 32, 128, 256, 512):
            for scale, suffix in ((1, ""), (2, "@2x")):
                pixels = str(points * scale)
                image = iconset / f"icon_{points}x{points}{suffix}.png"
                run("/usr/bin/sips", "--resampleHeightWidth", pixels, pixels, source, "--out", image)
        run("/usr/bin/iconutil", "--convert", "icns", "--output", destination, iconset)


def make_app(payload, version, editors, dock_icon):
    contents = payload / "Applications/Vast.app/Contents"
    editor = contents / "MacOS/Vast"
    icon = contents / "Resources/Vast.icns"
    for path in (editor, icon):
        path.parent.mkdir(parents=True)
    shutil.copyfile(ROOT / "assets/fonts/JetBrainsMono-OFL.txt", contents / "Resources/JetBrainsMono-OFL.txt")
    shutil.copyfile(ROOT / "assets/fonts/Sarasa-OFL.txt", contents / "Resources/Sarasa-OFL.txt")
    shutil.copyfile(ROOT / "assets/licenses/Seti-MIT.txt", contents / "Resources/Seti-MIT.txt")
    shutil.copyfile(ROOT / "assets/licenses/jcdc-MIT.txt", contents / "Resources/jcdc-MIT.txt")
    shutil.copyfile(ROOT / "vendor/egui_term/LICENSE", contents / "Resources/egui_term-MIT.txt")
    shutil.copyfile(ROOT / "assets/licenses/alacritty_terminal-Apache-2.0.txt",
                    contents / "Resources/alacritty_terminal-Apache-2.0.txt")
    run("/usr/bin/lipo", "-create", *editors, "-output", editor)
    plugin = make_dock_tile_plugin(contents, version, dock_icon)
    make_bundle_icon(plugin / "Contents/Resources/vast.png", icon)
    write_plist(contents / "Info.plist", {
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleName": "Vast",
        "CFBundleExecutable": "Vast",
        "CFBundleIconFile": "Vast.icns",
        "NSDockTilePlugIn": plugin.name,
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": version,
        "CFBundleShortVersionString": version,
        "LSMinimumSystemVersion": "11.0",
        "CFBundleDocumentTypes": [{
            "CFBundleTypeName": "Text documents",
            "CFBundleTypeRole": "Editor",
            "LSHandlerRank": "Alternate",
            "LSItemContentTypes": ["public.text", "public.data"],
        }],
    })
    identity = os.environ.get("VAST_MAC_APP_IDENTITY", "-")
    timestamp = ["--timestamp"] if identity != "-" else []
    # 先签名嵌套插件，再由外层签名封存它，确保安装包交付的应用通过严格校验。
    for bundle in (plugin, contents.parent):
        run("/usr/bin/codesign", "--force", "--options", "runtime", "--sign", identity,
            *timestamp, bundle)
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", contents.parent)


def make_installer_scripts(scripts):
    """随安装脚本交付两种架构的 Finder 和 Dock 图标工具。"""
    scripts.mkdir()
    shutil.copy2(ROOT / "macos/postinstall", scripts / "postinstall")
    for source, executable, framework in (("dock.m", "vast-dock", "Foundation"),
                                          ("finder_icon.m", "vast-finder-icon", "AppKit")):
        run("xcrun", "clang", "-arch", "arm64", "-arch", "x86_64", "-mmacosx-version-min=11.0",
            "-fobjc-arc", "-Wall", "-Wextra", "-Werror", "-framework", framework,
            ROOT / "macos" / source, "-o", scripts / executable)


def make_finder_action(payload):
    """系统 Services 目录由 Finder 发现，无须逐用户写入偏好设置。"""
    contents = payload / "Library/Services/Open in Vast.workflow/Contents"
    write_plist(contents / "Info.plist", {
        "CFBundleIdentifier": BUNDLE_ID + ".open-in-finder",
        "CFBundleName": "使用 Vast 打开",
        "NSServices": [{
            "NSMenuItem": {"default": "使用 Vast 打开"},
            "NSMessage": "runWorkflowAsService",
            "NSRequiredContext": {"NSApplicationIdentifier": "com.apple.finder"},
            "NSSendFileTypes": ["public.data"],
        }],
    })
    action_bundle = Path("/System/Library/Automator/Run Shell Script.action")
    action = plistlib.loads((action_bundle / "Contents/Info.plist").read_bytes())
    write_plist(contents / "document.wflow", {
        "AMDocumentVersion": "2",
        "actions": [{"action": {
            "ActionBundlePath": str(action_bundle),
            "ActionName": action["AMName"],
            "BundleIdentifier": action["CFBundleIdentifier"],
            "Class Name": action["NSPrincipalClass"],
            "AMAccepts": action["AMAccepts"],
            "AMProvides": action["AMProvides"],
            "AMActionVersion": action["CFBundleVersion"],
            "ActionParameters": {
                "shell": "/bin/sh", "inputMethod": 1,
                "COMMAND_STRING": 'exec /usr/bin/open -a /Applications/Vast.app "$@"',
            },
            "UUID": "09E89916-6B6C-400B-AC9B-292503845338",
        }}],
        "connectors": {},
        "workflowMetaData": {
            "workflowTypeIdentifier": "com.apple.Automator.servicesMenu",
            "serviceInputTypeIdentifier": "com.apple.Automator.fileSystemObject",
            "serviceOutputTypeIdentifier": "com.apple.Automator.nothing",
            "serviceProcessesInput": False,
            "serviceApplicationBundleID": "com.apple.finder",
            "serviceApplicationPath": "/System/Library/CoreServices/Finder.app",
        },
    })


def verify_payload_ownership(built, payload):
    """核对安装收据和实际归档中的文件路径及系统属主，任一不符即中止发布。"""
    expanded = built.parent / "ownership-check"
    run("/usr/sbin/pkgutil", "--expand", built, expanded)
    receipt = subprocess.check_output(
        ["/usr/bin/lsbom", "-p", "fug", expanded / "Bom"], timeout=120)
    # 读取载荷自身的 mtree 清单，避免解析本地化的日期、用户名和带空格的文件名。
    archive = subprocess.check_output(
        ["/usr/bin/tar", "-cf", "-", "--format", "mtree", "--options", "!all,uid,gid,!use-set",
         "@" + str(expanded / "Payload")], timeout=120)
    receipt_paths, archive_paths = set(), set()
    for line in receipt.splitlines():
        path, uid, gid = line.rsplit(b"\t", 2)
        if (uid, gid) != (b"0", b"0"):
            raise ValueError(f"安装收据中的属主异常：{os.fsdecode(path)}")
        receipt_paths.add(path)
    header, *entries = archive.splitlines()
    if header != b"#mtree":
        raise ValueError("无法识别安装载荷的 mtree 清单")
    for line in entries:
        escaped_path, *owners = line.split()
        path, _ = codecs.escape_decode(escaped_path)
        if set(owners) != {b"uid=0", b"gid=0"}:
            raise ValueError(f"安装载荷中的属主异常：{os.fsdecode(path)}")
        archive_paths.add(path)
    expected = {b"."} | {b"./" + os.fsencode(p.relative_to(payload)) for p in payload.rglob("*")}
    if receipt_paths != archive_paths or not expected <= archive_paths:
        raise ValueError("安装收据、安装载荷与待打包文件的路径不一致")


def build_component(payload, built, *options):
    """运行 pkgbuild，仅在产物验证通过后汇总已知的重复权限提示。"""
    command = ["/usr/bin/pkgbuild", "--root", payload, *options, built]
    try:
        result = subprocess.run(command, cwd=ROOT, stderr=subprocess.PIPE, timeout=120)
    except subprocess.TimeoutExpired as error:
        if error.stderr:
            sys.stderr.buffer.write(error.stderr)
        raise
    if result.returncode or result.stderr != b"write: Permission denied\n" * 4:
        sys.stderr.buffer.write(result.stderr)
        result.check_returncode()
        return
    # 部分 macOS 版本在 recommended 属主模式下会输出这四行，其他诊断均原样输出。
    try:
        verify_payload_ownership(built, payload)
    except (OSError, ValueError, subprocess.SubprocessError):
        sys.stderr.buffer.write(result.stderr)
        raise
    print("pkgbuild 报告了 4 条权限提示，已核实安装收据和载荷中的文件均归 root:wheel 所有。")


def package(output_dir):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
        cwd=ROOT, timeout=30))
    editor_package = next(p for p in metadata["packages"] if p["name"] == "vast")
    version = editor_package["version"]
    editors, dock_icon = build_editors(Path(metadata["target_directory"]), editor_package["id"])
    output = output_dir.resolve() / "Vast.pkg"
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staging = Path(temporary)
        payload = staging / "root"
        make_app(payload, version, editors, dock_icon)
        make_finder_action(payload)
        scripts = staging / "scripts"
        make_installer_scripts(scripts)
        # 安装器必须写入约定的系统目录，避免升级时把新版本投放到别处的同名应用。
        components = staging / "components.plist"
        run("/usr/bin/pkgbuild", "--analyze", "--root", payload, components)
        bundles = plistlib.loads(components.read_bytes())
        for bundle in bundles:
            bundle["BundleIsRelocatable"] = False
        write_plist(components, bundles)
        identity = os.environ.get("VAST_MAC_INSTALLER_IDENTITY")
        signing = ["--sign", identity] if identity else []
        built = staging / output.name
        build_component(payload, built, "--component-plist", components, "--scripts", scripts,
            "--identifier", BUNDLE_ID + ".installer", "--version", version,
            "--install-location", "/", "--ownership", "recommended", *signing)
        built.replace(output)
    print(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, default=ROOT / "target/installer")
    try:
        package(parser.parse_args().output_dir)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"macOS 安装包构建失败：{error}")
