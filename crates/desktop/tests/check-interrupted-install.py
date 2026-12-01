#!/usr/bin/env python3
"""Check that a directly launched Linux desktop refuses an unresolved install."""
import os
import filecmp
import fcntl
import hashlib
import json
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve(strict=True)
project = Path(__file__).resolve().parents[3]
with tempfile.TemporaryDirectory(prefix="videodock-interrupted-install-") as temporary:
    home = Path(temporary) / "home"
    installed = home / ".local/lib/videodock/videodock"
    installed.parent.mkdir(parents=True)
    old_binary = Path("/usr/bin/true")
    shutil.copy2(old_binary, installed)
    tools = Path(temporary) / "tools"
    tools.mkdir()
    cargo = tools / "cargo"
    cargo.write_text('''#!/bin/sh
case " $* " in
    *" videodock-recover "*) cp "$TEST_RECOVERY" "$CARGO_TARGET_DIR/release/videodock-recover";;
    *) cp "$TEST_BINARY" "$CARGO_TARGET_DIR/release/videodock-desktop";;
esac
''')
    cargo.chmod(0o755)
    mv = tools / "mv"
    mv.write_text('''#!/bin/sh
if [ "$1" = --exchange ] && [ "${TEST_COMPLETE:-0}" != 1 ]; then
    if [ "${TEST_BEFORE_EXCHANGE:-0}" = 1 ]; then
        kill -TERM "$PPID"
        exit 1
    fi
    /usr/bin/mv "$@" || exit $?
    kill -"${TEST_INSTALL_SIGNAL:-KILL}" "$PPID"
    exit 0
fi
exec /usr/bin/mv "$@"
''')
    mv.chmod(0o755)
    target = Path(temporary) / "build"
    (target / "release").mkdir(parents=True)
    profile = Path(temporary) / "profile"
    profile.mkdir(mode=0o700)
    sentinel = profile / "user-data"
    sentinel.write_bytes(b"keep this data")
    database = profile / "state.sqlite"
    with sqlite3.connect(database) as db:
        db.execute("CREATE TABLE test_history (value TEXT)")
        db.execute("INSERT INTO test_history VALUES ('preserved history')")
    env = dict(os.environ, HOME=str(home), VIDEODOCK_DATA_DIR=str(profile),
               XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
               PATH=str(tools) + os.pathsep + os.environ.get("PATH", ""),
               CARGO_TARGET_DIR=str(target), TEST_BINARY=str(binary),
               TEST_RECOVERY=str(Path(sys.argv[2]).resolve(strict=True)) if len(sys.argv) > 2 else "",
               QT_QPA_PLATFORM="xcb", LIBGL_ALWAYS_SOFTWARE="1",
               QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    with (profile / "state.lock").open("w+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        rejected = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                                  env=env, capture_output=True, timeout=120)
        assert rejected.returncode not in (0, -signal.SIGKILL), (rejected.returncode, rejected.stderr)
        assert b"profile is in use" in rejected.stderr, rejected.stderr
        assert filecmp.cmp(installed, old_binary, shallow=False)
        assert list(installed.parent.parent.glob(".videodock-install.*")) == []
        assert sentinel.read_bytes() == b"keep this data"
    outside = Path(temporary) / "outside-profile"
    outside.write_bytes(b"outside data")
    unsafe_link = profile / "outside-link"
    unsafe_link.symlink_to(outside)
    rejected = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                              env=env, capture_output=True, timeout=120)
    assert rejected.returncode not in (0, -signal.SIGKILL), (rejected.returncode, rejected.stderr)
    assert "Ссылка выходит за пределы".encode() in rejected.stderr, rejected.stderr
    assert filecmp.cmp(installed, old_binary, shallow=False)
    assert list(installed.parent.parent.glob(".videodock-install.*")) == []
    assert unsafe_link.is_symlink() and outside.read_bytes() == b"outside data"
    assert sentinel.read_bytes() == b"keep this data"
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
    unsafe_link.unlink()
    installer = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                               env=env, capture_output=True, timeout=120)
    before_exchange = os.environ.get("TEST_BEFORE_EXCHANGE") == "1"
    expected_exit = 1 if before_exchange or os.environ.get("TEST_INSTALL_SIGNAL") == "TERM" else -signal.SIGKILL
    assert installer.returncode == expected_exit, (installer.returncode, installer.stderr)
    stages = list(installed.parent.parent.glob(".videodock-install.*"))
    assert len(stages) == 1, stages
    stage = stages[0]
    backup = stage / "videodock/videodock"
    if before_exchange:
        assert len(sys.argv) > 2, "before-exchange test requires recovery"
        recovery = Path(sys.argv[2]).resolve(strict=True)
        assert filecmp.cmp(installed, old_binary, shallow=False)
        assert filecmp.cmp(backup, binary, shallow=False)
        with sqlite3.connect(database) as db:
            db.execute("INSERT INTO test_history VALUES ('new history after snapshot')")
        restored = subprocess.run(
            [str(recovery), "--restore-install", str(stage), str(installed.parent), str(profile)],
            env=env, capture_output=True, timeout=120,
        )
        assert restored.returncode == 0, restored.stderr
        retained = installed.parent.parent / stage.name.replace(".videodock-install.", ".videodock-restored.", 1)
        assert filecmp.cmp(installed, old_binary, shallow=False)
        assert filecmp.cmp(retained / "videodock/videodock", binary, shallow=False)
        assert sentinel.read_bytes() == b"keep this data"
        with sqlite3.connect(database) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT value FROM test_history ORDER BY rowid").fetchall() == [
                ("preserved history",), ("new history after snapshot",)]
        print("PASS: before-exchange recovery preserves changed SQLite and both versions")
        sys.exit(0)
    assert filecmp.cmp(installed, binary, shallow=False), "new desktop was not installed"
    assert filecmp.cmp(backup, old_binary, shallow=False), "old executable was not preserved"
    if len(sys.argv) > 2:
        recovery = Path(sys.argv[2]).resolve(strict=True)
        installed_recovery = installed.parent / "videodock-recover"
        assert filecmp.cmp(installed_recovery, recovery, shallow=False)
        digest = hashlib.sha256(recovery.read_bytes()).hexdigest()
        external_recovery = installed.parent.parent / "videodock-recovery" / digest / "videodock-recover"
        assert filecmp.cmp(external_recovery, recovery, shallow=False)
        assert external_recovery.stat().st_ino != installed_recovery.stat().st_ino
        inspection = subprocess.run(
            [str(external_recovery), "--inspect-install", str(stage), str(installed.parent)],
            env=env, capture_output=True, timeout=8,
        )
        assert inspection.returncode == 0, inspection.stderr
        assert json.loads(inspection.stdout)["phase"] == "after-exchange"
        identity = json.loads((stage / "installation.json").read_text())
        assert identity["profile"] == str(profile)
        assert len(identity["previous_tree_sha256"]) == 64
        assert len(identity["candidate_tree_sha256"]) == 64
        assert (stage / "profile/user-data").read_bytes() == b"keep this data"
    if os.environ.get("TEST_UPDATE_HANDOFF") == "1":
        directory_fd = os.open(installed.parent.parent, os.O_RDONLY | os.O_DIRECTORY)
        fcntl.flock(directory_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        handoff_env = dict(env, VIDEODOCK_UPDATE_STAGE=str(stage),
                           VIDEODOCK_UPDATE_DIRECTORY_FD=str(directory_fd))
        for invalid in ("missing-lock", "wrong-profile"):
            rejected_env = dict(handoff_env)
            rejected_env.pop("DISPLAY", None)
            rejected_env.pop("WAYLAND_DISPLAY", None)
            if invalid == "missing-lock":
                rejected_env.pop("VIDEODOCK_UPDATE_DIRECTORY_FD")
            else:
                rejected_env["VIDEODOCK_DATA_DIR"] = str(home)
            rejected = subprocess.run([str(installed)], env=rejected_env, pass_fds=(directory_fd,),
                                      capture_output=True, timeout=15)
            assert rejected.returncode != 0 and not (stage / "ready").exists(), invalid
        process = subprocess.Popen([str(installed)], env=handoff_env,
                                   pass_fds=(directory_fd,), stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + 15
            while not (stage / "ready").exists():
                assert process.poll() is None, process.stderr.read().decode(errors="replace")
                assert time.monotonic() < deadline, "updated desktop did not acknowledge startup"
                time.sleep(0.1)
            assert (stage / "ready").read_text() == str(process.pid)
            assert sentinel.read_bytes() == b"keep this data"
            screenshot = os.environ.get("VIDEODOCK_HANDOFF_SCREENSHOT")
            if screenshot:
                windows = subprocess.check_output(
                    ["xdotool", "search", "--onlyvisible", "--pid", str(process.pid),
                     "--name", "VideoDock"], text=True).split()
                time.sleep(3)
                subprocess.run(["import", "-window", windows[0], screenshot], check=True)
            print("PASS: exchanged desktop acknowledges with inherited installation lock")
        finally:
            if process.poll() is None:
                process.kill()
            process.communicate(timeout=8)
            os.close(directory_fd)
        sys.exit(0)
    process = subprocess.Popen([str(installed)], env=env, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 8
        while True:
            windows = subprocess.run(
                ["xdotool", "search", "--onlyvisible", "--pid", str(process.pid),
                 "--name", "VideoDock"], capture_output=True, text=True,
            ).stdout.split()
            if windows:
                break
            assert process.poll() is None, "desktop exited without displaying the installation error"
            assert time.monotonic() < deadline, "installation error dialog did not appear"
            time.sleep(0.1)
        screenshot = os.environ.get("VIDEODOCK_INSTALL_ERROR_SCREENSHOT")
        if screenshot:
            subprocess.run(["import", "-window", windows[0], screenshot], check=True)
        subprocess.run(["xdotool", "windowfocus", "--sync", windows[0], "key", "Return"],
                       check=True)
        stdout, stderr = process.communicate(timeout=8)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate()
    assert process.returncode != 0, (process.returncode, stdout, stderr)
    assert os.fsencode(stage) in stderr, stderr
    assert sentinel.read_bytes() == b"keep this data"
    assert filecmp.cmp(backup, old_binary, shallow=False)
    with sqlite3.connect(database) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
    with (profile / "state.lock").open("r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    headless = dict(env)
    headless.pop("DISPLAY", None)
    headless.pop("WAYLAND_DISPLAY", None)
    result = subprocess.run([str(installed)], env=headless, capture_output=True, timeout=8)
    assert result.returncode != 0 and os.fsencode(stage) in result.stderr
    assert sentinel.read_bytes() == b"keep this data"
    retry = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                           env=env, capture_output=True, timeout=120)
    assert retry.returncode not in (0, -signal.SIGKILL) and os.fsencode(stage) in retry.stderr
    assert filecmp.cmp(installed, binary, shallow=False)
    assert filecmp.cmp(backup, old_binary, shallow=False)
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
    if len(sys.argv) > 2:
        restored = subprocess.run(
            [str(external_recovery), "--restore-install", str(stage), str(installed.parent), str(profile)],
            env=env, capture_output=True, timeout=120,
        )
        assert restored.returncode == 0, restored.stderr
        retained = installed.parent.parent / stage.name.replace(".videodock-install.", ".videodock-restored.", 1)
        assert filecmp.cmp(installed, old_binary, shallow=False)
        assert filecmp.cmp(retained / "videodock/videodock", binary, shallow=False)
        assert sentinel.read_bytes() == b"keep this data"
        with sqlite3.connect(database) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
        complete_env = dict(env, TEST_COMPLETE="1")
        complete = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                                  env=complete_env, capture_output=True, timeout=120)
        assert complete.returncode == 0, complete.stderr
        backups = list(installed.parent.parent.glob(".videodock-backup.*"))
        assert len(backups) == 1, backups
        backup = backups[0]
        assert backup.stat().st_mode & 0o777 == 0o700
        assert filecmp.cmp(backup / "videodock/videodock", old_binary, shallow=False)
        assert (backup / "profile/user-data").read_bytes() == b"keep this data"
        assert filecmp.cmp(installed, binary, shallow=False)
        assert not list(installed.parent.parent.glob(".videodock-install.*"))
        sentinel.write_bytes(b"new data after installation")
        refused = subprocess.run(
            [str(recovery), "--restore-install", str(backup), str(installed.parent), str(profile)],
            env=env, capture_output=True, timeout=120,
        )
        assert refused.returncode != 0, "rollback accepted a changed profile"
        assert sentinel.read_bytes() == b"new data after installation"
        assert filecmp.cmp(installed, binary, shallow=False)
        assert filecmp.cmp(backup / "videodock/videodock", old_binary, shallow=False)
        sentinel.write_bytes(b"keep this data")
        restored_backup = subprocess.run(
            [str(recovery), "--restore-install", str(backup), str(installed.parent), str(profile)],
            env=env, capture_output=True, timeout=120,
        )
        assert restored_backup.returncode == 0, restored_backup.stderr
        assert filecmp.cmp(installed, old_binary, shallow=False)
        assert sentinel.read_bytes() == b"keep this data"
        complete = subprocess.run(["sh", str(project / "scripts/rust/install.sh")],
                                  env=complete_env, capture_output=True, timeout=120)
        assert complete.returncode == 0, complete.stderr
        assert filecmp.cmp(installed, binary, shallow=False)
        process = subprocess.Popen([str(installed)], env=complete_env,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 20
            while True:
                windows = subprocess.run(
                    ["xdotool", "search", "--onlyvisible", "--pid", str(process.pid),
                     "--name", "VideoDock"], capture_output=True, text=True,
                ).stdout.split()
                if windows:
                    break
                assert process.poll() is None, "updated desktop exited before opening a window"
                assert time.monotonic() < deadline, "updated desktop did not open a window"
                time.sleep(0.1)
            screenshot = os.environ.get("VIDEODOCK_INSTALLED_SCREENSHOT")
            if screenshot:
                time.sleep(1)
                subprocess.run(["import", "-window", windows[0], screenshot], check=True)
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=10)
        with sqlite3.connect(database) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT value FROM test_history").fetchone() == ("preserved history",)
print(f"PASS: installer {os.environ.get('TEST_INSTALL_SIGNAL', 'KILL')} after exchange, visible error, profile and versions preserved")
