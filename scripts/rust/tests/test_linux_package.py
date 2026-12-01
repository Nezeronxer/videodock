"""Linux package layout, checked without touching an installed application."""
import hashlib
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest


PROJECT = Path(__file__).resolve().parents[3]


class LinuxPackageTests(unittest.TestCase):
    def test_extracted_package_installs_without_build_tools(self):
        with tempfile.TemporaryDirectory(prefix="videodock-package-install-") as temporary:
            root = Path(temporary)
            helper = root / "helper"
            helper.write_text('#!/bin/sh\n[ "$1" = --check-launcher ] && echo videodock-launcher-v1\n')
            helper.chmod(0o755)
            archive = root / "package.tar.gz"
            result = subprocess.run(
                ["sh", str(PROJECT / "scripts/rust/package-linux.sh"),
                 "/usr/bin/true", str(helper), str(archive)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            with tarfile.open(archive, "r:gz") as package:
                package.extractall(root, filter="data")
            package = root / "VideoDock-linux-arch-x86_64"
            installer = package / "install.sh"
            self.assertTrue(installer.is_file(), "package has no installer")
            home = root / "home"
            home.mkdir(mode=0o700)
            tools = root / "tools"
            tools.mkdir()
            cargo = tools / "cargo"
            cargo.write_text("#!/bin/sh\nexit 99\n")
            cargo.chmod(0o755)
            environment = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / ".local/share"))
            environment["PATH"] = str(tools) + os.pathsep + environment["PATH"]
            environment.pop("VIDEODOCK_DATA_DIR", None)
            result = subprocess.run(["sh", str(installer), "--prebuilt"], env=environment,
                                    capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            installed = home / ".local/lib/videodock"
            self.assertEqual((installed / "videodock").read_bytes(), Path("/usr/bin/true").read_bytes())
            self.assertEqual((installed / "videodock-recover").read_bytes(), helper.read_bytes())
            self.assertEqual((home / ".local/bin/videodock").read_bytes(), helper.read_bytes())
            self.assertTrue((home / ".local/share/applications/videodock.desktop").is_file())

    def test_package_refuses_missing_helper_and_existing_archive(self):
        with tempfile.TemporaryDirectory(prefix="videodock-package-test-") as temporary:
            root = Path(temporary)
            archive = root / "package.tar.gz"
            script = PROJECT / "scripts/rust/package-linux.sh"
            binary = "/usr/bin/true"
            missing = subprocess.run(
                ["sh", str(script), binary, str(root / "missing"), str(archive)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(missing.returncode, 0)
            self.assertFalse(archive.exists())
            archive.write_bytes(b"existing data")
            collision = subprocess.run(
                ["sh", str(script), binary, binary, str(archive)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertNotEqual(collision.returncode, 0)
            self.assertEqual(archive.read_bytes(), b"existing data")

    def test_package_contains_independent_executable_recovery_tool(self):
        with tempfile.TemporaryDirectory(prefix="videodock-package-test-") as temporary:
            archive = Path(temporary) / "package.tar.gz"
            binary = Path("/usr/bin/true")
            result = subprocess.run(
                ["sh", str(PROJECT / "scripts/rust/package-linux.sh"),
                 str(binary), str(binary), str(archive)],
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            root = "VideoDock-linux-arch-x86_64"
            expected = hashlib.sha256(binary.read_bytes()).digest()
            with tarfile.open(archive, "r:gz") as package:
                for name in ("videodock", "videodock-recover"):
                    entry = package.getmember(f"{root}/bin/{name}")
                    self.assertTrue(entry.isfile())
                    self.assertEqual(entry.mode & 0o777, 0o755)
                    self.assertEqual(hashlib.sha256(package.extractfile(entry).read()).digest(), expected)
                self.assertTrue(package.getmember(f"{root}/licenses/GPL-3.0.txt").isfile())
                readme = package.extractfile(f"{root}/README.txt").read().decode()
                self.assertIn("videodock-recover", readme)
                self.assertIn("bin/videodock-recover --restore-install", readme)


if __name__ == "__main__":
    unittest.main()
