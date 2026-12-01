#!/usr/bin/env python3
"""Export a verified old installation after damaging a candidate in a test HOME."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

old, candidate, recovery, fixture = (Path(arg).resolve(strict=True) for arg in sys.argv[1:5])
screenshot = Path(sys.argv[5]).resolve()

def history(database):
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        return json.loads(db.execute("SELECT value FROM state WHERE id=1").fetchone()[0])["jobs"]

with tempfile.TemporaryDirectory(prefix="videodock-pair-export-gui-") as temporary:
    root = Path(temporary)
    home = root / "home"
    parent = home / ".local/lib"
    installed = parent / "videodock"
    stage = parent / ".videodock-install.fixture"
    staged = stage / "videodock"
    installed.mkdir(parents=True)
    staged.mkdir(parents=True)
    stage.chmod(0o700)
    recovery_root = parent / "videodock-recovery"
    version = recovery_root / hashlib.sha256(recovery.read_bytes()).hexdigest()
    version.mkdir(parents=True)
    recovery_root.chmod(0o700)
    version.chmod(0o700)
    shutil.copy2(recovery, version / "videodock-recover")
    (version / "videodock-recover").chmod(0o755)
    shutil.copy2(old, installed / "videodock")
    shutil.copy2(candidate, staged / "videodock")
    (installed / "resource").write_bytes(b"old resource")
    (staged / "resource").write_bytes(b"candidate resource")
    profile = root / "profile"
    shutil.copytree(fixture, profile, symlinks=True)
    profile.chmod(0o700)
    database = profile / "state.sqlite"
    before = history(database)
    assert before and before[0]["state"] == "complete"
    prepared = subprocess.run(
        ["sh", "-c",
         'exec 9< "$1"; flock -n 9 || exit; exec 6<> "$2/state.lock"; flock -n 6 || exit; '
         '"$3" --prepare-install "$4" "$5" "$2" || exit; mv --exchange -T "$4/videodock" "$5"',
         "prepare", str(parent), str(profile), str(recovery), str(stage), str(installed)],
        capture_output=True, timeout=120,
    )
    assert prepared.returncode == 0, prepared.stderr.decode(errors="replace")
    with sqlite3.connect(database) as db:
        db.execute("CREATE TABLE new_test_history (value TEXT)")
        db.execute("INSERT INTO new_test_history VALUES ('newer history')")
    (installed / "videodock").unlink()
    destination = root / "export"
    result = subprocess.run([str(recovery), "--export-install-previous", str(stage), str(installed),
                             str(profile), str(destination)], capture_output=True, timeout=120)
    assert result.returncode == 0, result.stderr.decode(errors="replace")
    exported = destination / "application/videodock"
    exported_profile = destination / "profile"
    assert exported.read_bytes() == old.read_bytes()
    assert (destination / "application/resource").read_bytes() == b"old resource"
    assert history(exported_profile / "state.sqlite") == before
    assert not (installed / "videodock").exists()
    assert (installed / "resource").read_bytes() == b"candidate resource"
    assert (stage / "videodock/videodock").read_bytes() == old.read_bytes()
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT value FROM new_test_history").fetchone() == ("newer history",)
    env = dict(os.environ, HOME=str(home), VIDEODOCK_DATA_DIR=str(exported_profile),
               XDG_DATA_HOME=str(home / ".local/share"), XDG_CONFIG_HOME=str(home / ".config"),
               XDG_CACHE_HOME=str(home / ".cache"), QT_QPA_PLATFORM="xcb", LIBGL_ALWAYS_SOFTWARE="1",
               QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    app = subprocess.Popen([str(exported)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 30
        while True:
            windows = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(app.pid),
                                      "--name", "VideoDock"], capture_output=True, text=True)
            if windows.returncode == 0 and windows.stdout.split():
                window = windows.stdout.split()[0]
                break
            assert app.poll() is None, "exported application exited before opening"
            assert time.monotonic() < deadline, "exported application did not open"
            time.sleep(0.1)
        time.sleep(2)
        subprocess.run(["import", "-window", window, str(screenshot)], check=True)
        subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "Alt+F4"], check=True)
        assert app.wait(timeout=20) == 0
    finally:
        if app.poll() is None:
            app.terminate()
            app.wait(timeout=10)
    assert history(exported_profile / "state.sqlite") == before
    assert history(database) == before
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT value FROM new_test_history").fetchone() == ("newer history",)
    print("PASS: damaged candidate, verified old export, GUI and newer live history")
