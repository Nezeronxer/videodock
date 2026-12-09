"""Verify packaged executable version and rejection of unattended proof requests."""
import subprocess
import sys
import re
from pathlib import Path

binary = sys.argv[1]
version = subprocess.run([binary, "--version"], capture_output=True, timeout=30, check=True)
workspace = (Path(__file__).resolve().parents[3] / "Cargo.toml").read_text()
expected = re.search(r'^version = "([0-9.]+)"$', workspace, re.M)[1]
if version.stdout.strip() != f"VideoDock {expected}".encode():
    raise SystemExit("Unexpected package version")
denied = subprocess.run([binary, "--youtube-proof"], stdin=subprocess.DEVNULL, capture_output=True, timeout=30)
if denied.returncode != 2 or denied.stdout:
    raise SystemExit("Expected interactive confirmation")
print("Version and interactive-only confirmation checks passed")
