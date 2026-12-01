#!/usr/bin/env python3
"""Run the experimental paired updater against a real GUI in an isolated HOME."""
import fcntl
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

project = Path(__file__).resolve().parents[3]
desktop, recovery = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
screenshot = Path(sys.argv[3]).resolve()
crash_recover = sys.argv[4:] == ["--crash-recover"]
assert len(sys.argv) == 4 or crash_recover, "unexpected arguments"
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
pid = None
tracer = None
with tempfile.TemporaryDirectory(prefix="videodock-gui-pair-", dir="/tmp") as temp:
    root = Path(temp)
    home = root / "home"
    lib = home / ".local/lib"
    installed = lib / "videodock"
    profile = root / "profile"
    installed.mkdir(parents=True, mode=0o700)
    lib.chmod(0o700)
    fixture = os.environ.get("VIDEODOCK_GUI_HISTORY_FIXTURE")
    if fixture:
        shutil.copytree(Path(fixture).resolve(strict=True), profile)
        profile.chmod(0o700)
    else:
        profile.mkdir(mode=0o700)
    shutil.copy2("/usr/bin/true", installed / "videodock")
    shutil.copy2("/usr/bin/false", installed / "videodock-recover")
    database = profile / "state.sqlite"
    with sqlite3.connect(database) as connection:
        jobs_before = None
        if fixture:
            jobs_before = json.loads(connection.execute("SELECT value FROM state").fetchone()[0])["jobs"]
            assert any(job.get("title") == "sample.mp4" and job.get("state") == "complete"
                       for job in jobs_before), "fixture has no completed download"
        connection.execute("CREATE TABLE test_history (value TEXT)")
        connection.execute("INSERT INTO test_history VALUES ('saved test history')")
    stripped = []
    for source in (desktop, recovery):
        target = root / source.name
        shutil.copy2(source, target)
        subprocess.run(["strip", "--strip-debug", str(target)], check=True)
        stripped.append(target)
    bundle = root / "candidate.tar.gz"
    subprocess.run(["sh", str(project / "scripts/rust/package-linux.sh"),
                    *(str(path) for path in stripped), str(bundle)], check=True)
    original_home = Path.home()
    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / ".local/share"),
               XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
               CARGO_HOME=os.environ.get("CARGO_HOME", str(original_home / ".cargo")),
               RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(original_home / ".rustup")),
               VIDEODOCK_GUI_UPDATE_TEST_ROOT=str(root), QT_QPA_PLATFORM="xcb",
               LIBGL_ALWAYS_SOFTWARE="1", QTWEBENGINE_CHROMIUM_FLAGS="--disable-gpu")
    window_manager = subprocess.Popen(["openbox"], stdout=subprocess.DEVNULL,
                                      stderr=subprocess.DEVNULL)
    try:
        test_command = [test_binary, "--ignored", "--exact",
                        "updater::linux::tests::gui_pair_candidate_retains_lock_after_update"]
        if crash_recover:
            trace = root / "trace.log"
            with trace.open("w") as log:
                tracer = subprocess.Popen(
                    ["strace", "-f", "-e", "trace=renameat2",
                     "-e", "inject=renameat2:signal=SIGKILL:when=7", *test_command],
                    cwd=project, env=env, stdout=log, stderr=log,
                )
                deadline = time.monotonic() + 120
                while True:
                    stages = list(lib.glob(".videodock-install.*"))
                    text = trace.read_text(errors="replace")
                    if stages and (stages[0] / "committed").is_file() and ".videodock-backup." in text:
                        break
                    assert tracer.poll() is None and time.monotonic() < deadline, text
                    time.sleep(0.1)
                stage = stages[0]
                pid = int((stage / "ready").read_text())
                deadline = time.monotonic() + 20
                while True:
                    query = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(pid),
                                            "--name", "VideoDock"], capture_output=True, text=True)
                    if query.returncode == 0 and query.stdout.split():
                        break
                    assert time.monotonic() < deadline, "updated GUI window did not appear"
                    time.sleep(0.2)
                subprocess.run(["xdotool", "windowfocus", "--sync", query.stdout.split()[0],
                                "key", "Alt+F4"], check=True)
                tracer.wait(timeout=30)
                assert tracer.returncode != 0 and "SIGKILL" in trace.read_text(errors="replace")
            pid = None
            with sqlite3.connect(database) as connection:
                connection.execute("UPDATE test_history SET value = 'new test history'")
            launch_log = root / "launch.log"
            with launch_log.open("w") as log:
                result = subprocess.run(
                    test_command, cwd=project, env=dict(env, VIDEODOCK_GUI_RECOVER="1"),
                    stdout=log, stderr=log, timeout=120,
                )
            assert result.returncode == 0, launch_log.read_text(errors="replace")
            deadline = time.monotonic() + 30
            while True:
                query = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "VideoDock"],
                                       capture_output=True, text=True)
                if query.returncode == 0 and query.stdout.split():
                    break
                assert time.monotonic() < deadline, "recovered GUI window did not appear"
                time.sleep(0.2)
            pid = int(subprocess.check_output(["xdotool", "getwindowpid", query.stdout.split()[0]], text=True))
        else:
            result = subprocess.run(test_command, cwd=project, env=env,
                                    capture_output=True, text=True, timeout=180)
            assert result.returncode == 0, result.stdout + result.stderr
            pid = int((root / "ready").read_text())
        deadline = time.monotonic() + 30
        while True:
            query = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(pid),
                                    "--name", "VideoDock"], capture_output=True, text=True)
            if query.returncode == 0 and query.stdout.split():
                window = query.stdout.split()[0]
                break
            assert time.monotonic() < deadline, "GUI window did not appear"
            time.sleep(0.2)
        time.sleep(3)
        subprocess.run(["import", "-window", window, str(screenshot)], check=True)
        backup = next(lib.glob(".videodock-backup.*"))
        assert (backup / "videodock/videodock").read_bytes() == Path("/usr/bin/true").read_bytes()
        assert (backup / "videodock/videodock-recover").read_bytes() == Path("/usr/bin/false").read_bytes()
        assert (installed / "videodock").read_bytes() == stripped[0].read_bytes()
        assert (installed / "videodock-recover").read_bytes() == stripped[1].read_bytes()
        directory = os.open(lib, os.O_RDONLY | os.O_DIRECTORY)
        try:
            try:
                fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
                raise AssertionError("running GUI did not retain the installation lock")
            except BlockingIOError:
                pass
        finally:
            os.close(directory)
        subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "Alt+F4"], check=True)
        deadline = time.monotonic() + 20
        directory = os.open(lib, os.O_RDONLY | os.O_DIRECTORY)
        try:
            while True:
                try:
                    fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    assert time.monotonic() < deadline, "installation lock remained after GUI close"
                    time.sleep(0.2)
        finally:
            os.close(directory)
        pid = None
        with sqlite3.connect(database) as connection:
            assert connection.execute("PRAGMA integrity_check").fetchone() == ("ok",)
            expected = "new test history" if crash_recover else "saved test history"
            assert connection.execute("SELECT value FROM test_history").fetchone() == (expected,)
            if jobs_before is not None:
                jobs_after = json.loads(connection.execute("SELECT value FROM state").fetchone()[0])["jobs"]
                assert jobs_after == jobs_before, "download history changed during recovery"
        print("PASS: real GUI, both version pairs, profile SQLite, and installation lock")
    finally:
        if tracer is not None and tracer.poll() is None:
            tracer.terminate()
            tracer.wait(timeout=8)
        window_manager.terminate()
        window_manager.wait(timeout=8)
        if pid is not None:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
