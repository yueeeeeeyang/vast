"""覆盖 Windows 安装包的目标程序检查、图标和真实归档的生成与校验。"""

from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from build_installer import ROOT, build, check_windows_executable, make_icon
from verify_installer import check_icon, check_licenses, verify


class WindowsInstallerTests(unittest.TestCase):
    def test_binary_must_be_x64_gui(self):
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / "vast.exe"
            header = bytearray(64 + 94)
            header[:2] = b"MZ"
            struct.pack_into("<I", header, 60, 64)
            header[64:68] = b"PE\0\0"
            for machine, magic, subsystem, valid in [
                (0x8664, 0x20B, 2, True),
                (0x8664, 0x20B, 3, False),
                (0xAA64, 0x20B, 2, False),
                (0x14C, 0x10B, 2, False),
            ]:
                with self.subTest(machine=machine, subsystem=subsystem):
                    struct.pack_into("<H", header, 68, machine)
                    struct.pack_into("<H", header, 88, magic)
                    struct.pack_into("<H", header, 156, subsystem)
                    executable.write_bytes(header)
                    if valid:
                        check_windows_executable(executable)
                    else:
                        with self.assertRaises(ValueError):
                            check_windows_executable(executable)
            executable.write_bytes(header[:-1])
            with self.assertRaises(ValueError):
                check_windows_executable(executable)

    def test_truncated_icon_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            icon = make_icon(ROOT / "assets/vast.png", Path(directory))
            check_icon(icon)
            icon.write_bytes(icon.read_bytes()[:-1])
            with self.assertRaises(ValueError):
                check_icon(icon)

    def test_third_party_licenses_are_required_and_must_match(self):
        with tempfile.TemporaryDirectory() as directory:
            extracted = Path(directory)
            for installed, source in [("JetBrainsMono-OFL.txt", "assets/fonts/JetBrainsMono-OFL.txt"),
                                      ("Sarasa-OFL.txt", "assets/fonts/Sarasa-OFL.txt"),
                                      ("Seti-MIT.txt", "assets/licenses/Seti-MIT.txt"),
                                      ("jcdc-MIT.txt", "assets/licenses/jcdc-MIT.txt"),
                                      ("egui_term-MIT.txt", "vendor/egui_term/LICENSE"),
                                      ("alacritty_terminal-Apache-2.0.txt",
                                       "assets/licenses/alacritty_terminal-Apache-2.0.txt")]:
                with self.subTest(license=installed):
                    with self.assertRaisesRegex(ValueError, installed):
                        check_licenses(extracted)
                    (extracted / installed).write_bytes(b"")
                    with self.assertRaisesRegex(ValueError, installed):
                        check_licenses(extracted)
                    (extracted / installed).write_bytes((ROOT / source).read_bytes())
            check_licenses(extracted)

    def test_package_round_trip_and_failed_rebuild(self):
        with tempfile.TemporaryDirectory(prefix="Vast 安装包 ") as directory:
            package = build(Path(directory))
            verify(package)
            original = package.read_bytes()
            with patch("build_installer.make_icon", side_effect=OSError("图标输出失败")):
                with self.assertRaises(OSError):
                    build(Path(directory))
            self.assertEqual(package.read_bytes(), original)
            package.write_bytes(original[:len(original) // 2])
            with self.assertRaises(subprocess.CalledProcessError):
                verify(package)


if __name__ == "__main__":
    unittest.main()
