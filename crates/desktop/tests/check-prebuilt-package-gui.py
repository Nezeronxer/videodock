#!/usr/bin/env python3
"""Exercise the extracted Arch package in an isolated user home."""
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time

package = Path(sys.argv[1]).resolve(strict=True)
screenshot = Path(sys.argv[2]).resolve()
with tempfile.TemporaryDirectory(prefix="videodock-prebuilt-gui-") as temporary:
    root = Path(temporary)
    home = root / "home"
    home.mkdir(mode=0o700)
    tools = root / "tools"
    tools.mkdir(mode=0o700)
    cargo = tools / "cargo"
    cargo.write_text("#!/bin/sh\nexit 99\n")
    cargo.chmod(0o755)
    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
               PATH=str(tools) + os.pathsep + os.environ["PATH"], QT_QPA_PLATFORM="xcb",
               LIBGL_ALWAYS_SOFTWARE="1", QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    env.pop("VIDEODOCK_DATA_DIR", None)
    installation = subprocess.run(["sh", str(package / "install.sh"), "--prebuilt"], env=env,
                                  capture_output=True, text=True, timeout=120)
    assert installation.returncode == 0, installation.stdout + installation.stderr
    entry = home / ".local/bin/videodock"
    assert entry.is_file() and not entry.is_symlink()
    wm = subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    launcher = None
    window = None
    try:
        launcher = subprocess.Popen([str(entry)], env=env, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.DEVNULL)
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            result = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "VideoDock"],
                                    capture_output=True, text=True)
            if result.stdout.split():
                window = result.stdout.split()[0]
                break
            assert launcher.poll() in (None, 0), "launcher exited with error"
            time.sleep(0.2)
        assert window, "application window did not appear"
        time.sleep(3)
        subprocess.run(["import", "-window", window, str(screenshot)], check=True)
        assert launcher.wait(timeout=20) == 0
        subprocess.run(["xdotool", "windowactivate", "--sync", window, "key", "alt+F4"], check=True)
        deadline = time.monotonic() + 20
        while subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "VideoDock"],
                             capture_output=True).returncode == 0:
            assert time.monotonic() < deadline, "window did not close"
            time.sleep(0.2)
        database = home / ".local/share/videodock/state.sqlite"
        assert database.is_file(), "new profile was not created"
        with sqlite3.connect(database) as db:
            assert db.execute("pragma integrity_check").fetchone() == ("ok",)
        print("PASS: extracted package installation, standard GUI launch and new profile")
    finally:
        if window:
            subprocess.run(["xdotool", "windowclose", window], stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL)
        if launcher is not None and launcher.poll() is None:
            launcher.terminate()
            launcher.wait(timeout=10)
        wm.terminate()
        wm.wait(timeout=10)
