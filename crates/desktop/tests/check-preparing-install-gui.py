#!/usr/bin/env python3
"""Kill update preparation, launch the real desktop, and retry in an isolated HOME."""
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve(strict=True)
recovery = Path(sys.argv[2]).resolve(strict=True)
screenshot = Path(sys.argv[3]).resolve()
project = Path(__file__).resolve().parents[3]
build = subprocess.run(
    ["cargo", "test", "-p", "videodock-core", "--lib", "--no-run", "--message-format=json"],
    cwd=project, capture_output=True, text=True, check=True, timeout=600,
)
test_binary = next(
    record["executable"]
    for line in build.stdout.splitlines()
    if (record := json.loads(line)).get("reason") == "compiler-artifact"
    and record.get("profile", {}).get("test") and record.get("executable")
    and record.get("target", {}).get("name") == "videodock_core"
)
test_name = "updater::linux::tests::killed_update_preparation_keeps_old_program_launchable_and_retryable"
with tempfile.TemporaryDirectory(prefix="videodock-preparing-gui-") as temporary:
    root = Path(temporary)
    home = root
    lib = home / ".local/lib"
    installed = lib / "videodock/videodock"
    installed.parent.mkdir(parents=True, mode=0o700)
    lib.chmod(0o700)
    shutil.copy2(binary, installed)
    shutil.copy2(recovery, installed.parent / "videodock-recover")
    preparing = lib / ".videodock-preparing-install.unrelated"
    preparing.mkdir(mode=0o700)
    (preparing / "keep").write_bytes(b"unrelated data")
    profile = root / "profile"
    profile.mkdir(mode=0o700)
    database = profile / "state.sqlite"
    with sqlite3.connect(database) as db:
        db.execute("CREATE TABLE test_history (value TEXT)")
        db.execute("INSERT INTO test_history VALUES ('saved history')")
    stripped = []
    for source in (binary, recovery):
        target = root / source.name
        shutil.copy2(source, target)
        subprocess.run(["strip", "--strip-debug", str(target)], check=True)
        stripped.append(target)
    subprocess.run(["sh", str(project / "scripts/rust/package-linux.sh"),
                    *(str(path) for path in stripped), str(root / "update.tar.gz")], check=True)
    env = dict(os.environ, HOME=str(home), VIDEODOCK_DATA_DIR=str(profile),
               XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
               QT_QPA_PLATFORM="xcb", LIBGL_ALWAYS_SOFTWARE="1",
               QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu",
               VIDEODOCK_TEST_PREPARE_ROOT=str(root))
    killed = subprocess.run(
        ["strace", "-f", "-e", "trace=renameat2", "-e",
         "inject=renameat2:signal=SIGKILL:when=1", test_binary, "--ignored", "--exact", test_name],
        env=env, capture_output=True, text=True, timeout=120,
    )
    assert killed.returncode != 0 and "SIGKILL" in killed.stderr, killed.stderr
    leftovers = set(lib.glob(".videodock-preparing-install.*")) - {preparing}
    assert len(leftovers) == 1 and not list(lib.glob(".videodock-install.*"))
    assert installed.read_bytes() == binary.read_bytes()
    wm = subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    app = subprocess.Popen([str(installed)], env=env, stdout=subprocess.DEVNULL,
                           stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 30
        while True:
            query = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(app.pid),
                                    "--name", "VideoDock"], capture_output=True, text=True)
            if query.returncode == 0 and query.stdout.split():
                window = query.stdout.split()[0]
                break
            assert app.poll() is None, f"desktop exited: {app.stderr.read().decode(errors='replace')}"
            assert time.monotonic() < deadline, "desktop window did not appear"
            time.sleep(0.2)
        time.sleep(3)
        subprocess.run(["import", "-window", window, str(screenshot)], check=True)
        subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "Alt+F4"], check=True)
        assert app.wait(timeout=20) == 0
        assert (preparing / "keep").read_bytes() == b"unrelated data"
        with sqlite3.connect(database) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT value FROM test_history").fetchone() == ("saved history",)
        assert leftovers == set(lib.glob(".videodock-preparing-install.*")) - {preparing}
        retry = subprocess.run([test_binary, "--ignored", "--exact", test_name],
                               env=env, capture_output=True, text=True, timeout=120)
        assert retry.returncode == 0, retry.stdout + retry.stderr
        published = list(lib.glob(".videodock-install.*"))
        assert len(published) == 1
        inspected = subprocess.run([str(recovery), "--inspect-install", str(published[0]),
                                    str(installed.parent)], capture_output=True, text=True, timeout=30)
        assert inspected.returncode == 0 and "before-exchange" in inspected.stdout, inspected.stderr
        assert installed.read_bytes() == binary.read_bytes()
        assert (preparing / "keep").read_bytes() == b"unrelated data"
        with sqlite3.connect(database) as db:
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            assert db.execute("SELECT value FROM test_history").fetchone() == ("saved history",)
        print("PASS: killed preparation, real GUI, retained data, and retry")
    finally:
        if app.poll() is None:
            app.terminate()
            app.wait(timeout=10)
        wm.terminate()
        wm.wait(timeout=10)
