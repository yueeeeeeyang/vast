"""在独立的项目副本中验证打包入口，不使用真实工具链或下载依赖。"""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ("Vast.pkg", "Vast-Setup-x64.exe")


@unittest.skipUnless(sys.platform == "darwin", "打包入口使用 macOS 系统锁")
class PackageScriptTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        self.project = root / "Vast 工作区"
        self.project.mkdir()
        self.script = self.project / "package.sh"
        shutil.copy2(ROOT / "package.sh", self.script)
        self.caller = root / "其他目录"
        self.caller.mkdir()
        self.commands = root / "commands"
        self.commands.mkdir()
        self.output = self.project / "target/installer"
        self.output.mkdir(parents=True)
        self.env = dict(os.environ, PATH=f"{self.commands}:/usr/bin:/bin", TEST_PROJECT=str(self.project))
        self.env.pop("TEST_WINDOWS_FAIL", None)
        (self.commands / "python3").symlink_to(sys.executable)
        for name in ("7zz", "cargo-xwin", "clang-cl", "makensis"):
            self.command(name, "exit 90")
        self.command("xcrun", 'test "$1" = --find && test "$2" = clang')
        self.command("rustup", 'test "$*" = "target list --installed" || exit 90\n'
                     "printf '%s\\n' aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc")
        self.command("cargo", 'test "$PWD" = "$TEST_PROJECT" && test "$1 $2" = "xwin rustc" || exit 90\n'
                     'printf "%s\\n" "$@" > "$TEST_PROJECT/windows-cargo-args"\n'
                     'if [ "${TEST_WINDOWS_FAIL:-0}" != 0 ]; then\n'
                     '    echo "lld-link: error: undefined symbol" >&2; exit 52\n'
                     'fi\n'
                     'touch "$PWD/windows-built"')
        for platform, package, builder, verifier in (
            ("macos", PACKAGES[0], "package.py", "test_finder_action.py"),
            ("windows", PACKAGES[1], "build_installer.py", "verify_installer.py"),
        ):
            folder = self.project / platform
            folder.mkdir()
            (folder / builder).write_text(
                "import sys\nfrom pathlib import Path\n"
                "assert Path.cwd() == Path(__file__).resolve().parents[1]\n"
                "assert sys.argv[1] == '--output-dir'\n"
                + ("assert Path('windows-built').is_file()\n" if platform == "windows" else "")
                + f"output = Path(sys.argv[2]) / {package!r}\n"
                + f"output.write_text('新' + {platform!r})\n"
                + "print(output)\n",
                encoding="utf-8",
            )
            (folder / verifier).write_text(
                "import sys\nfrom pathlib import Path\n"
                "assert sys.argv[1] == '--package'\n"
                f"assert Path(sys.argv[2]).read_text() == '新' + {platform!r}\n"
                f"Path('已验证-{platform}').touch()\n",
                encoding="utf-8",
            )
        for name in PACKAGES:
            (self.output / name).write_text("旧" + name, encoding="utf-8")

    def command(self, name, script):
        command = self.commands / name
        command.write_text("#!/bin/sh\n" + script + "\n", encoding="utf-8")
        command.chmod(0o755)

    def invoke(self, *args):
        return subprocess.run([self.script, *args], cwd=self.caller, env=self.env,
                              capture_output=True, text=True, timeout=15)

    def assert_packages(self, mac, windows):
        self.assertCountEqual((p.name for p in self.output.iterdir()), PACKAGES)
        self.assertEqual([(self.output / name).read_text() for name in PACKAGES], [mac, windows])
        self.assertEqual(list(self.caller.iterdir()), [])

    def test_build_from_another_directory_publishes_both_verified_installers(self):
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_packages("新macos", "新windows")
        arguments = (self.project / "windows-cargo-args").read_text().splitlines()
        self.assertEqual(arguments[arguments.index("--"):], ["--", "-C", "link-arg=/DEBUG:NONE"])
        self.assertIn('target.x86_64-pc-windows-msvc.rustflags=["-C","target-feature=+crt-static"]',
                      arguments)
        for platform in ("macos", "windows"):
            self.assertTrue((self.project / f"已验证-{platform}").is_file())
        self.assertFalse((self.project / "target/.vast-package.lock").exists())

    def test_windows_build_failure_keeps_previous_packages_and_cleans_staging(self):
        self.env["TEST_WINDOWS_FAIL"] = "1"
        result = self.invoke()
        self.assertEqual(result.returncode, 52)
        self.assertIn("lld-link: error: undefined symbol", result.stderr)
        self.assertTrue((self.project / "已验证-macos").is_file())
        self.assert_packages(*["旧" + name for name in PACKAGES])
        self.assertFalse((self.project / "target/.vast-package.lock").exists())

    def test_chinese_output_is_utf8_in_a_non_utf8_build_environment(self):
        self.env.update(LC_ALL="C", PYTHONUTF8="0", PYTHONIOENCODING="gbk")
        result = self.invoke()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("正在构建 Windows x64 安装包", result.stdout)
        self.assertIn(str(self.output / PACKAGES[0]), result.stdout)
        self.assert_packages("新macos", "新windows")

    def test_an_unknown_argument_is_rejected_before_any_build(self):
        for arguments in [("--unsupported",), ("--help", "--unsupported")]:
            with self.subTest(arguments=arguments):
                result = self.invoke(*arguments)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.project / "已验证-macos").exists())
                self.assert_packages(*["旧" + name for name in PACKAGES])

    def test_running_build_owns_its_lock_and_retains_the_previous_packages(self):
        lock = self.project / "target/.vast-package.lock"
        subprocess.run(["/usr/bin/shlock", "-p", str(os.getpid()), "-f", lock], check=True, timeout=5)
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(lock.is_file())
        self.assertFalse((self.project / "已验证-macos").exists())
        self.assert_packages(*["旧" + name for name in PACKAGES])


if __name__ == "__main__":
    unittest.main()
