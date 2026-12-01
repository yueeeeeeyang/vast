"""在 macOS 上为已编译的 Vast x64 程序生成 Windows 安装包。"""

import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
ICON_SIZES = (16, 24, 32, 48, 64, 128, 256)


def check_windows_executable(path: Path) -> None:
    """随包只分发 x64 图形程序，防止把同名的宿主机程序或控制台工具打进安装包。"""
    with path.open("rb") as binary:
        header = binary.read(64)
        if len(header) == 64 and header[:2] == b"MZ":
            binary.seek(struct.unpack_from("<I", header, 60)[0])
            pe = binary.read(94)
            if (len(pe) == 94 and pe[:4] == b"PE\0\0"
                    and struct.unpack_from("<H", pe, 4)[0] == 0x8664
                    and struct.unpack_from("<H", pe, 24)[0] == 0x20B
                    and struct.unpack_from("<H", pe, 92)[0] == 2):
                return
    raise ValueError(f"需要 Windows x64 GUI 可执行文件：{path}")


def make_icon(source: Path, directory: Path) -> Path:
    """将项目原图按 Windows 桌面图标的显示尺寸重采样，ICO 的各项保留 PNG 透明通道。"""
    entries = bytearray(struct.pack("<HHH", 0, 1, len(ICON_SIZES)))
    images = bytearray()
    for size in ICON_SIZES:
        resized = directory / f"{size}.png"
        subprocess.run(["sips", "-z", str(size), str(size), str(source), "--out", str(resized)],
                       stdout=subprocess.DEVNULL, check=True, timeout=30)
        png = resized.read_bytes()
        offset = 6 + 16 * len(ICON_SIZES) + len(images)
        entries.extend(struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0,
                                   1, 32, len(png), offset))
        images.extend(png)
    icon = directory / "vast.ico"
    icon.write_bytes(entries + images)
    return icon


def build(output_dir: Path) -> Path:
    """使用 Cargo 中的版本与固定目标目录打包，成功后才替换上一次的安装包。"""
    executable = ROOT / "target/x86_64-pc-windows-msvc/release/vast.exe"
    check_windows_executable(executable)
    metadata = subprocess.run(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
                              cwd=ROOT, capture_output=True, check=True, timeout=60)
    version = next(package["version"] for package in json.loads(metadata.stdout)["packages"]
                   if Path(package["manifest_path"]) == ROOT / "Cargo.toml")
    output = output_dir.resolve() / "Vast-Setup-x64.exe"
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as staging:
        stage = Path(staging)
        icon = make_icon(ROOT / "assets/vast.png", stage)
        packaged = stage / output.name
        file_version = version.split("+")[0].split("-")[0] + ".0"
        subprocess.run(["makensis", "-V2", "-WX", "-INPUTCHARSET", "UTF8",
                        f"-DVAST_VERSION={version}", f"-DFILE_VERSION={file_version}",
                        f"-DVAST_EXE={executable}", f"-DVAST_ICON={icon}",
                        f"-DSETUP_EXE={packaged}", str(ROOT / "windows/installer.nsi")],
                       check=True, timeout=300)
        packaged.replace(output)
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, default=ROOT / "target/installer",
                        help="Windows 安装包的输出目录")
    print(build(parser.parse_args().output_dir))
