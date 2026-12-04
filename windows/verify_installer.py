"""校验 Windows 安装包的归档、程序架构、图标、第三方许可证及卸载器。"""

import argparse
import filecmp
from pathlib import Path
import struct
import subprocess
import tempfile

from build_installer import ICON_SIZES, ROOT, check_windows_executable


LICENSES = {
    "JetBrainsMono-OFL.txt": "assets/fonts/JetBrainsMono-OFL.txt",
    "Sarasa-OFL.txt": "assets/fonts/Sarasa-OFL.txt",
    "Seti-MIT.txt": "assets/licenses/Seti-MIT.txt",
    "jcdc-MIT.txt": "assets/licenses/jcdc-MIT.txt",
    "egui_term-MIT.txt": "vendor/egui_term/LICENSE",
    "alacritty_terminal-Apache-2.0.txt": "assets/licenses/alacritty_terminal-Apache-2.0.txt",
}


def check_licenses(extracted: Path) -> None:
    """逐字节核对随包分发的第三方许可证，缺失或内容变化时指出文件名。"""
    for installed, source in LICENSES.items():
        path = extracted / installed
        if not path.is_file() or not filecmp.cmp(path, ROOT / source, shallow=False):
            raise ValueError(f"安装包中的许可证缺失或与原文不一致：{installed}")


def check_icon(path: Path) -> None:
    """检查 ICO 声明的尺寸与内部 PNG 像素尺寸，拒绝截断的图标资源。"""
    icon = path.read_bytes()
    if len(icon) < 6 + len(ICON_SIZES) * 16 or struct.unpack_from("<HHH", icon) != (0, 1, len(ICON_SIZES)):
        raise ValueError(f"安装图标的目录不完整：{path}")
    for index, size in enumerate(ICON_SIZES):
        width, height, _, _, _, depth, length, offset = struct.unpack_from("<BBBBHHII", icon, 6 + 16 * index)
        png = icon[offset:offset + length]
        if ((width or 256, height or 256, depth) != (size, size, 32) or len(png) != length
                or len(png) < 24 or png[:8] != b"\x89PNG\r\n\x1a\n"
                or struct.unpack_from(">II", png, 16) != (size, size)):
            raise ValueError(f"安装图标缺少有效的 {size} 像素图像：{path}")


def verify(package: Path) -> None:
    """独立解压 NSIS 产物并逐字节核对本次构建的程序，归档损坏或载荷错误时失败。"""
    package = package.resolve()
    subprocess.run(["7zz", "t", "-tNsis", "-bso0", "--", str(package)], check=True, timeout=120)
    with tempfile.TemporaryDirectory() as directory:
        extracted = Path(directory)
        subprocess.run(["7zz", "x", "-tNsis", "-y", "-bso0", f"-o{extracted}", "--",
                        str(package), "vast.exe", "vast.ico", *LICENSES, "uninstall.exe"],
                       check=True, timeout=120)
        binary = extracted / "vast.exe"
        check_windows_executable(binary)
        if not filecmp.cmp(binary, ROOT / "target/x86_64-pc-windows-msvc/release/vast.exe", shallow=False):
            raise ValueError(f"安装包中的程序与本次 Windows 构建不一致：{package}")
        check_icon(extracted / "vast.ico")
        check_licenses(extracted)
        with (extracted / "uninstall.exe").open("rb") as uninstaller:
            if uninstaller.read(2) != b"MZ":
                raise ValueError(f"安装包中的卸载程序无效：{package}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", type=Path, required=True, help="已生成的 Windows 安装包")
    verify(parser.parse_args().package)
