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


def build_editors(target_dir):
    """为通用包显式选择两个编译目标，保证结果与宿主架构及 Cargo 的默认目标无关。"""
    editors = []
    for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
        run("cargo", "build", "--release", "--locked", "--bin", "vast",
            "--target", target, timeout=3600)
        editors.append(target_dir / target / "release/vast")
    return editors


def make_app(payload, version, editors):
    contents = payload / "Applications/Vast.app/Contents"
    editor = contents / "MacOS/Vast"
    icon = contents / "Resources/Vast.icns"
    for path in (editor, icon):
        path.parent.mkdir(parents=True)
    shutil.copyfile(ROOT / "assets/fonts/OFL.txt", contents / "Resources/FiraCode-OFL.txt")
    shutil.copyfile(ROOT / "assets/fonts/Sarasa-OFL.txt", contents / "Resources/Sarasa-OFL.txt")
    shutil.copyfile(ROOT / "assets/licenses/jcdc-MIT.txt", contents / "Resources/jcdc-MIT.txt")
    shutil.copyfile(ROOT / "vendor/egui_term/LICENSE", contents / "Resources/egui_term-MIT.txt")
    shutil.copyfile(ROOT / "assets/licenses/alacritty_terminal-Apache-2.0.txt",
                    contents / "Resources/alacritty_terminal-Apache-2.0.txt")
    run("/usr/bin/lipo", "-create", *editors, "-output", editor)
    run("/usr/bin/sips", "-s", "format", "icns", ROOT / "assets/vast.png", "--out", icon)
    write_plist(contents / "Info.plist", {
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleName": "Vast",
        "CFBundleExecutable": "Vast",
        "CFBundleIconFile": "Vast.icns",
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
    run("/usr/bin/codesign", "--force", "--options", "runtime", "--sign", identity,
        *timestamp, contents.parent)
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", contents.parent)


def make_installer_scripts(scripts):
    """将 Dock 更新工具随安装脚本交付，使安装时无需额外的运行环境。"""
    scripts.mkdir()
    shutil.copy2(ROOT / "macos/postinstall", scripts / "postinstall")
    run("xcrun", "clang", "-arch", "arm64", "-arch", "x86_64", "-mmacosx-version-min=11.0",
        "-fobjc-arc", "-Wall", "-Wextra", "-Werror", "-framework", "Foundation",
        ROOT / "macos/dock.m", "-o", scripts / "vast-dock")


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
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "vast")
    editors = build_editors(Path(metadata["target_directory"]))
    output = output_dir.resolve() / "Vast.pkg"
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        staging = Path(temporary)
        payload = staging / "root"
        make_app(payload, version, editors)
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
