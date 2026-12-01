#!/usr/bin/env python3
"""Inspect legacy application locks after an isolated launcher is killed."""
import errno
import fcntl
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

old, recovery = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
screenshot = Path(sys.argv[3]).resolve()
fixture = Path(sys.argv[4]).resolve(strict=True) if len(sys.argv) > 4 else None


def history(profile):
    with sqlite3.connect((profile / "state.sqlite").as_uri() + "?mode=ro", uri=True) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        return json.loads(db.execute("SELECT value FROM state WHERE id=1").fetchone()[0])["jobs"]


with tempfile.TemporaryDirectory(prefix="videodock-legacy-supervisor-") as temporary:
    root = Path(temporary)
    home = root / "home"
    parent = home / ".local/lib"
    installation = parent / "videodock"
    installation.mkdir(parents=True)
    executable = installation / "videodock"
    shutil.copy2(old, executable)
    profile = root / "profile"
    before = history(fixture) if fixture else None
    if fixture:
        assert before and any(job["state"] == "complete" for job in before), "fixture has no completed download"
        shutil.copytree(fixture, profile, symlinks=True)
        profile.chmod(0o700)
    else:
        profile.mkdir(mode=0o700)
    env = dict(os.environ, HOME=str(home), VIDEODOCK_DATA_DIR=str(profile),
               XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CONFIG_HOME=str(home / ".config"),
               XDG_CACHE_HOME=str(home / ".cache"),
               QT_QPA_PLATFORM="xcb", LIBGL_ALWAYS_SOFTWARE="1",
               QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    wm = subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    supervisor = subprocess.Popen([str(recovery), "--launch", str(executable), str(profile)],
                                  env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    app = None
    try:
        deadline = time.monotonic() + 45
        window = None
        while time.monotonic() < deadline:
            assert supervisor.poll() is None, "launcher exited before the window appeared"
            children = Path(f"/proc/{supervisor.pid}/task/{supervisor.pid}/children").read_text().split()
            if children:
                app = int(children[0])
                result = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(app),
                                         "--name", "VideoDock"], capture_output=True, text=True)
                if result.returncode == 0 and result.stdout.split():
                    window = result.stdout.split()[0]
                    break
            time.sleep(0.1)
        assert window and app, "legacy window did not appear"
        time.sleep(2)
        subprocess.run(["import", "-window", window, str(screenshot)], check=True)
        supervisor.kill()
        supervisor.wait(timeout=10)
        assert Path(f"/proc/{app}").exists(), "application exited with launcher"
        directory = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            def locked(file):
                try:
                    fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return True
                fcntl.flock(file, fcntl.LOCK_UN)
                return False
            directory_locked = locked(directory)
            with (profile / "state.lock").open("r+") as state:
                profile_locked = locked(state)
        finally:
            os.close(directory)
        try:
            fd = os.open(executable, os.O_WRONLY | os.O_CLOEXEC)
        except OSError as error:
            assert error.errno == errno.ETXTBSY, error
            executable_busy = True
        else:
            os.close(fd)
            executable_busy = False
        assert directory_locked and profile_locked and executable_busy, "running application was not protected"
        print(f"directory_locked={directory_locked} profile_locked={profile_locked} "
              f"executable_busy={executable_busy}", flush=True)
        subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "Alt+F4"], check=True)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if not Path(f"/proc/{app}").exists() or Path(f"/proc/{app}/stat").read_text().split()[2] == "Z":
                break
            time.sleep(0.1)
        else:
            raise AssertionError("legacy GUI did not close")
        app = None
        with sqlite3.connect(profile / "state.sqlite") as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        if fixture:
            assert history(profile) == before, "legacy application changed downloaded history"
            assert history(fixture) == before, "source fixture changed"
        print("PASS: isolated legacy GUI exited and profile integrity is ok")
    finally:
        if supervisor.poll() is None:
            supervisor.kill()
            supervisor.wait()
        if app is not None:
            try:
                os.kill(app, 15)
            except ProcessLookupError:
                pass
        wm.terminate()
        wm.wait(timeout=10)
