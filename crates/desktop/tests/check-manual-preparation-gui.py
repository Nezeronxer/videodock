#!/usr/bin/env python3
"""Interrupt manual installation during a real snapshot in an isolated HOME."""
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

old, binary, recovery = (Path(arg).resolve(strict=True) for arg in sys.argv[1:4])
screenshot = Path(sys.argv[4]).resolve()
updated_screenshot = Path(sys.argv[5]).resolve()
project = Path(__file__).resolve().parents[3]

with tempfile.TemporaryDirectory(prefix="videodock-manual-preparing-") as temporary:
    root = Path(temporary)
    home = root / "home"
    installed = home / ".local/lib/videodock/videodock"
    installed.parent.mkdir(parents=True)
    shutil.copy2(old, installed)
    profile = root / "profile"
    profile.mkdir(mode=0o700)
    database = profile / "state.sqlite"
    with sqlite3.connect(database) as db:
        db.execute("CREATE TABLE test_history (value TEXT)")
        db.execute("INSERT INTO test_history VALUES ('preserved history')")
    large = profile / "test-data"
    with large.open("wb") as data:
        data.truncate(256 * 1024 * 1024)
        data.write(b"start")
        data.seek(-3, os.SEEK_END)
        data.write(b"end")
    def check_large():
        assert large.stat().st_size == 256 * 1024 * 1024
        with large.open("rb") as data:
            assert data.read(5) == b"start"
            data.seek(-3, os.SEEK_END)
            assert data.read() == b"end"
    tools = root / "tools"
    tools.mkdir()
    cargo = tools / "cargo"
    cargo.write_text('''#!/bin/sh
case " $* " in
    *" videodock-recover "*) cp "$TEST_RECOVERY" "$CARGO_TARGET_DIR/release/videodock-recover";;
    *) cp "$TEST_BINARY" "$CARGO_TARGET_DIR/release/videodock-desktop";;
esac
''')
    cargo.chmod(0o755)
    target = root / "build"
    (target / "release").mkdir(parents=True)
    env = dict(os.environ, HOME=str(home), VIDEODOCK_DATA_DIR=str(profile),
               XDG_DATA_HOME=str(home / ".local/share"), XDG_CONFIG_HOME=str(home / ".config"),
               XDG_CACHE_HOME=str(home / ".cache"), PATH=str(tools) + os.pathsep + os.environ["PATH"],
               CARGO_TARGET_DIR=str(target), TEST_BINARY=str(binary), TEST_RECOVERY=str(recovery),
               QT_QPA_PLATFORM="xcb", LIBGL_ALWAYS_SOFTWARE="1",
               QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    log = root / "installer.log"
    with log.open("wb") as output:
        installer = subprocess.Popen(["sh", str(project / "scripts/rust/install.sh")],
                                     env=env, stdout=output, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        try:
            deadline = time.monotonic() + 120
            while True:
                stages = list(installed.parent.parent.glob(".videodock-preparing-install.*"))
                if stages and (stages[0] / "profile").is_dir():
                    stage = stages[0]
                    assert not (stage / "installation.json").exists()
                    os.killpg(installer.pid, signal.SIGKILL)
                    break
                assert installer.poll() is None, log.read_text(errors="replace")
                assert time.monotonic() < deadline, "preparation did not start"
                time.sleep(0.002)
            assert installer.wait(timeout=20) == -signal.SIGKILL
        finally:
            if installer.poll() is None:
                os.killpg(installer.pid, signal.SIGKILL)
                installer.wait(timeout=20)
    assert stage.is_dir() and not (stage / "installation.json").exists()
    assert not list(installed.parent.parent.glob(".videodock-install.*"))
    assert installed.read_bytes() == old.read_bytes()
    def open_and_close(image):
        app = subprocess.Popen([str(installed)], env=env, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 30
            while True:
                result = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(app.pid),
                                         "--name", "VideoDock"], capture_output=True, text=True)
                if result.returncode == 0 and result.stdout.split():
                    window = result.stdout.split()[0]
                    break
                assert app.poll() is None, "application exited before opening"
                assert time.monotonic() < deadline, "application did not open"
                time.sleep(0.1)
            time.sleep(1)
            subprocess.run(["import", "-window", window, str(image)], check=True)
            subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "Alt+F4"], check=True)
            assert app.wait(timeout=20) == 0
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=10)
    open_and_close(screenshot)
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
    check_large()
    retry = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                           env=env, capture_output=True, timeout=180)
    assert retry.returncode == 0, retry.stderr.decode(errors="replace")
    assert stage.is_dir() and not (stage / "installation.json").exists()
    assert installed.read_bytes() == binary.read_bytes()
    backups = list(installed.parent.parent.glob(".videodock-backup.*"))
    assert len(backups) == 1
    assert (backups[0] / "videodock/videodock").read_bytes() == old.read_bytes()
    open_and_close(updated_screenshot)
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
    check_large()
    print("PASS: interrupted snapshot, old GUI, retained preparation and retry")
