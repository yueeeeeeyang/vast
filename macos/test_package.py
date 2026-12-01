"""验证 pkgbuild 权限提示的识别、产物属主检查及错误传播。"""

import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import package


PERMISSION_MESSAGES = b"write: Permission denied\n" * 4


class PackageDiagnosticsTests(unittest.TestCase):
    def test_unrelated_or_failed_diagnostics_are_forwarded(self):
        for code, output in ((0, b""), (0, PERMISSION_MESSAGES[:-1]),
                             (0, PERMISSION_MESSAGES + b"other warning\n"),
                             (1, PERMISSION_MESSAGES)):
            with self.subTest(code=code, output=output):
                error_log = io.BytesIO()
                result = subprocess.CompletedProcess(["pkgbuild"], code, stderr=output)
                with patch.object(package.subprocess, "run", return_value=result), \
                     patch.object(package, "verify_payload_ownership") as verify, \
                     patch.object(sys, "stderr", io.TextIOWrapper(error_log)) as stderr:
                    if code:
                        with self.assertRaises(subprocess.CalledProcessError):
                            package.build_component("root", "Vast.pkg")
                    else:
                        package.build_component("root", "Vast.pkg")
                    self.assertEqual(stderr.buffer.getvalue(), output)
                    verify.assert_not_called()

    def test_known_diagnostics_require_a_verified_payload(self):
        for succeeds in (True, False):
            with self.subTest(succeeds=succeeds):
                result = subprocess.CompletedProcess(["pkgbuild"], 0, stderr=PERMISSION_MESSAGES)
                with patch.object(package.subprocess, "run", return_value=result), \
                     patch.object(package, "verify_payload_ownership",
                                  side_effect=None if succeeds else ValueError("载荷缺失")) as verify, \
                     patch.object(sys, "stderr", io.TextIOWrapper(io.BytesIO())) as stderr, \
                     patch.object(sys, "stdout", io.StringIO()) as stdout:
                    if succeeds:
                        package.build_component("root", "Vast.pkg")
                        self.assertIn("root:wheel", stdout.getvalue())
                        self.assertEqual(stderr.buffer.getvalue(), b"")
                    else:
                        with self.assertRaisesRegex(ValueError, "载荷缺失"):
                            package.build_component("root", "Vast.pkg")
                        self.assertEqual(stderr.buffer.getvalue(), PERMISSION_MESSAGES)
                        self.assertEqual(stdout.getvalue(), "")
                    verify.assert_called_once_with("Vast.pkg", "root")


@unittest.skipUnless(sys.platform == "darwin", "需要 macOS 安装包工具")
class PackageOwnershipTests(unittest.TestCase):
    def test_installer_receipt_and_payload_must_include_the_staged_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            payload = root / "root"
            payload.mkdir()
            (payload / "使用 Vast #1").write_text("Vast", encoding="utf-8")
            for missing in (False, True):
                with self.subTest(missing=missing):
                    staging = root / str(missing)
                    staging.mkdir()
                    built = staging / "Vast.pkg"
                    subprocess.run(["/usr/bin/pkgbuild", "--root", payload, "--identifier",
                                    "test.vast", "--ownership", "recommended", built],
                                   capture_output=True, check=True, timeout=120)
                    if missing:
                        (payload / "missing").touch()
                        with self.assertRaisesRegex(ValueError, "路径不一致"):
                            package.verify_payload_ownership(built, payload)
                    else:
                        package.verify_payload_ownership(built, payload)

    def test_build_user_ownership_is_rejected(self):
        if (os.getuid(), os.getgid()) == (0, 0):
            self.skipTest("需要非 root:wheel 属主的样本")
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            payload = root / "root"
            payload.mkdir()
            (payload / "Vast").touch()
            built = root / "Vast.pkg"
            subprocess.run(["/usr/bin/pkgbuild", "--root", payload, "--identifier", "test.vast",
                            "--ownership", "preserve", built],
                           capture_output=True, check=True, timeout=120)
            with self.assertRaisesRegex(ValueError, "属主异常"):
                package.verify_payload_ownership(built, payload)


if __name__ == "__main__":
    unittest.main()
