"""Installer failure contracts using temporary profiles and command stubs only."""
import os
import errno
import configparser
import hashlib
import json
from pathlib import Path
import shutil
import shlex
import subprocess
import sys
import tempfile
import time
import unittest


PROJECT = Path(__file__).resolve().parents[3]


class InstallStagingTests(unittest.TestCase):
    def install(self, platform, failure=None, existing=True, recovery=False, retry=False,
                concurrent=False, running=None, profile_case=None, external_case=None,
                command_case=None, desktop_case=None):
        if platform == 'Linux' and sys.platform != 'linux':
            self.skipTest('Linux installer exercises flock, /proc and renameat2 on the Linux CI runner')
        temporary = tempfile.TemporaryDirectory(prefix='videodock-install-test-')
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        home, tools, target = (root / name for name in ('home', 'tools', 'build'))
        for path in (home, tools, target / 'release'):
            path.mkdir(parents=True)
        profile = home / '.local/share/videodock'
        profile.mkdir(parents=True)
        (profile / 'state.sqlite').write_bytes(b'test profile')
        destination = (home / 'Applications/VideoDock.app' if platform == 'Darwin'
                       else home / '.local/lib/videodock')
        executable = (destination / 'Contents/MacOS/VideoDock' if platform == 'Darwin'
                      else destination / 'videodock')
        if existing:
            executable.parent.mkdir(parents=True)
            executable.write_text('previous working executable')
            if running:
                shutil.copy2('/usr/bin/sleep', executable)
            (destination / 'previous-resource').write_text('previous resource')
            if recovery:
                snapshot = destination / recovery / 'profile'
                snapshot.mkdir(parents=True)
                (snapshot / 'state.sqlite').write_bytes(b'recovery history')
        scripts = {
            'uname': f'echo {platform}',
            'cargo': '''case " $* " in
    *" videodock-recover "*)
        if [ "$INSTALL_TEST_FAILURE" = bad_launcher ]; then
            printf 'broken executable' > "$CARGO_TARGET_DIR/release/videodock-recover"
        else
            cp "$INSTALL_TEST_TOOLS/recovery-stub" "$CARGO_TARGET_DIR/release/videodock-recover"
        fi
        exit 0;;
esac
if [ "$INSTALL_TEST_FAILURE" = hold ]; then
    touch "$HOME/build-started"
    while [ ! -e "$HOME/build-release" ]; do sleep 0.05; done
fi
if [ "$INSTALL_TEST_FAILURE" = hold_after_swap ]; then
    cp /usr/bin/sleep "$CARGO_TARGET_DIR/release/videodock-desktop"
    exit 0
fi
case "$INSTALL_TEST_FAILURE" in
    same_before_swap|same_after_swap)
        cp "$INSTALL_TEST_DESTINATION/videodock" "$CARGO_TARGET_DIR/release/videodock-desktop"
        exit 0;;
esac
printf "new executable" > "$CARGO_TARGET_DIR/release/videodock-desktop"''',
            'ffmpeg': '[ "$INSTALL_TEST_FAILURE" != notices ] || exit 93',
            'ffprobe': 'exit 0',
            'yt-dlp': 'exit 0',
            'deno': 'exit 0',
            'sync': '''if [ "$INSTALL_TEST_FAILURE" = sync_stage ]; then
    case "$2" in */.videodock-preparing-install.*)
        exec strace -e trace=syncfs -e inject=syncfs:error=EIO:when=1 /usr/bin/sync "$@";; esac
fi
if [ "$INSTALL_TEST_FAILURE" = sync_recovery_helper ]; then
    case "$2" in */.preparing-helper.*)
        exec strace -e trace=syncfs -e inject=syncfs:error=EIO:when=1 /usr/bin/sync "$@";; esac
fi
if [ "$INSTALL_TEST_FAILURE" = sync_launch_entry ]; then
    case "$2" in */.videodock-entry.*/videodock)
        exec strace -e trace=syncfs -e inject=syncfs:error=EIO:when=1 /usr/bin/sync "$@";; esac
fi
if [ "$INSTALL_TEST_FAILURE" = sync_launch_parent ] && [ "$2" = "$HOME/.local/bin" ]; then
    exec strace -e trace=syncfs -e inject=syncfs:error=EIO:when=1 /usr/bin/sync "$@"
fi
if [ "$INSTALL_TEST_FAILURE" = sync_publication ] && [ -n "$2" ] &&
   [ -n "$(find "$2" -maxdepth 1 -name '.videodock-install.*' -print -quit 2>/dev/null)" ]; then
    exec strace -e trace=syncfs -e inject=syncfs:error=EIO:when=1 /usr/bin/sync "$@"
fi
exec /usr/bin/sync "$@"''',
            'git': 'exit 0',
            'brew': 'exit 0',
            'qmake': 'echo 6.8.3',
            'qmake6': 'echo 6.8.3',
            'macdeployqt': '[ "$INSTALL_TEST_FAILURE" != deploy ] || exit 94\nmkdir -p "$1/Contents/Frameworks"',
            'otool': 'printf "%s:\\n\\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\\n" "$2"',
            'plutil': 'exit 0',
            'install_name_tool': 'exit 0',
            'codesign': '[ "$INSTALL_TEST_FAILURE" != signing ] || exit 95',
            'python3': 'exit 0',
            'mv': '''if { [ "$INSTALL_TEST_FAILURE" = kill_before_swap ] || [ "$INSTALL_TEST_FAILURE" = same_before_swap ]; } && [ "$1" = --exchange ]; then
    kill -KILL "$PPID"
    exit 0
fi
if [ "$INSTALL_TEST_FAILURE" = kill_launch_publish ] && [ "$1" = -Tf ]; then
    case "$4" in "$HOME/.local/bin/videodock")
        /bin/mv "$@" || exit $?
        kill -KILL "$PPID"
        exit 0;; esac
fi
if [ "$INSTALL_TEST_FAILURE" = concurrent_recovery_helper ] && [ "$1" = -T ] && [ "$2" = --no-clobber ]; then
    case "$3" in */.preparing-helper.*) printf 'concurrent data' > "$4";; esac
fi
if [ "$INSTALL_TEST_FAILURE" = backup_collision ] && [ "$1" = -T ] && [ "$2" = --no-clobber ]; then
    case "$3" in
        */.videodock-install.*) mkdir "$4"; printf 'existing backup' > "$4/keep";;
    esac
fi
if [ "$INSTALL_TEST_FAILURE" = hold_after_swap ] && [ "$1" = --exchange ]; then
    /bin/mv "$@" || exit $?
    touch "$HOME/swap-complete"
    while [ ! -e "$HOME/swap-release" ]; do sleep 0.05; done
    exit 0
fi
if [ "$INSTALL_TEST_FAILURE" = term_during_swap ] && [ "$1" = --exchange ]; then
    /bin/mv "$@" || exit $?
    kill -TERM "$PPID"
    exit 0
fi
if { [ "$INSTALL_TEST_FAILURE" = kill_during_swap ] || [ "$INSTALL_TEST_FAILURE" = same_after_swap ]; } && { [ "$1" = "$INSTALL_TEST_DESTINATION" ] || [ "$1" = --exchange ]; }; then
    /bin/mv "$@" || exit $?
    kill -KILL "$PPID"
    exit 0
fi
if [ "$INSTALL_TEST_FAILURE" = recovery_during_move ] && { [ "$1" = "$INSTALL_TEST_DESTINATION" ] || [ "$1" = --exchange ]; }; then
    mkdir -p "$INSTALL_TEST_DESTINATION/.videodock-update-late/profile"
    printf 'late history' > "$INSTALL_TEST_DESTINATION/.videodock-update-late/profile/state.sqlite"
fi
if [ "$INSTALL_TEST_FAILURE" = publish ] && [ "$1" = --exchange ]; then exit 96; fi
if [ "$INSTALL_TEST_FAILURE" = publish ] && [ "$2" = "$INSTALL_TEST_DESTINATION" ]; then
    case "$1" in */previous) ;; *) exit 96;; esac
fi
exec /bin/mv "$@"''',
            'install': '''case "$*" in *icons/hicolor*) [ "$INSTALL_TEST_FAILURE" != desktop ] || exit 97;; esac
if [ "$INSTALL_TEST_FAILURE" = changed_recovery_source ] && [ "$1" = -m755 ]; then
    case "$3" in */.preparing-helper.*) printf '\\n# changed during copy\\n' >> "$2";; esac
fi
if [ "$1" = -Dm755 ] || [ "$1" = -Dm644 ]; then
    mode=${1#-Dm}; shift
    mkdir -p "$(dirname "$2")"
    cp "$1" "$2"
    chmod "$mode" "$2"
else
    exec /usr/bin/install "$@"
fi''',
        }
        for name, body in scripts.items():
            path = tools / name
            path.write_text('#!/bin/sh\n' + body + '\n')
            path.chmod(0o755)
        recovery_stub = tools / 'recovery-stub'
        recovery_stub.write_text(f'''#!{sys.executable}
import hashlib, json, os, pathlib, sys
if sys.argv[1:] == ["--check-launcher"]:
    print("videodock-launcher-v1")
    sys.exit(0)
if len(sys.argv) == 1:
    (pathlib.Path(os.environ["HOME"]) / "launcher-started").touch()
    sys.exit(0)
stage, installed, profile = map(pathlib.Path, sys.argv[2:])
if os.environ.get("INSTALL_TEST_FAILURE") == "kill_before_journal":
    (stage / "keep").write_bytes(b"unfinished preparation")
    os.kill(os.getppid(), 9)
    sys.exit(1)
candidate = stage / "videodock"
digest = lambda path: hashlib.sha256((path / "videodock").read_bytes()).hexdigest()
journal = {{"previous_sha256": digest(installed), "candidate_sha256": digest(candidate),
           "previous_dir_inode": str(installed.stat().st_ino),
           "candidate_dir_inode": str(candidate.stat().st_ino),
           "profile": str(profile), "previous_tree_sha256": "0" * 64,
           "candidate_tree_sha256": "0" * 64}}
path = stage / "installation.json"
path.write_text(json.dumps(journal))
path.chmod(0o600)
''')
        recovery_stub.chmod(0o755)
        if external_case:
            external = home / '.local/lib/videodock-recovery'
            external.parent.mkdir(parents=True, exist_ok=True)
            if external_case == 'symlink':
                outside = root / 'outside'
                outside.mkdir()
                (outside / 'keep').write_text('outside data')
                external.symlink_to(outside, target_is_directory=True)
            else:
                external.mkdir(mode=0o700)
                digest = hashlib.sha256(recovery_stub.read_bytes()).hexdigest()
                version = external / digest
                version.mkdir(mode=0o700)
                if external_case == 'missing':
                    (version / 'keep').write_text('retained data')
                else:
                    (version / 'videodock-recover').write_text('conflicting data')
        if command_case:
            entry = home / '.local/bin/videodock'
            entry.parent.mkdir(parents=True)
            if command_case == 'file':
                entry.write_text('unrelated command')
            elif command_case == 'legacy':
                entry.symlink_to(executable)
            elif command_case in ('previous-helper', 'previous-bundled', 'previous-bundled-symlink',
                                  'previous-bundled-hardlink', 'previous-bundled-mismatch',
                                  'previous-bundled-unsafe-dir', 'previous-conflicting-reference'):
                previous = recovery_stub.read_bytes() + b'\n# previous release\n'
                entry.write_bytes(previous)
                entry.chmod(0o755)
                if command_case == 'previous-helper':
                    version = home / '.local/lib/videodock-recovery' / hashlib.sha256(previous).hexdigest()
                    version.mkdir(mode=0o700, parents=True)
                    version.parent.chmod(0o700)
                    reference = version / 'videodock-recover'
                else:
                    reference = destination / 'videodock-recover'
                if command_case == 'previous-bundled-symlink':
                    outside = root / 'outside-helper'
                    outside.write_bytes(previous)
                    outside.chmod(0o755)
                    reference.symlink_to(outside)
                else:
                    reference.write_bytes(previous if command_case != 'previous-bundled-mismatch'
                                          else b'different executable')
                    reference.chmod(0o755)
                if command_case == 'previous-bundled-hardlink':
                    os.link(reference, root / 'extra-helper-link')
                if command_case == 'previous-bundled-unsafe-dir':
                    destination.chmod(0o777)
                if command_case == 'previous-conflicting-reference':
                    version = home / '.local/lib/videodock-recovery' / hashlib.sha256(previous).hexdigest()
                    version.mkdir(mode=0o700, parents=True)
                    version.parent.chmod(0o700)
                    (version / 'videodock-recover').write_bytes(b'conflicting executable')
                    (version / 'videodock-recover').chmod(0o755)
            else:
                (root / 'unrelated-command').write_text('unrelated command')
                entry.symlink_to(root / 'unrelated-command')
        if desktop_case:
            desktop = home / '.local/share/applications/videodock.desktop'
            desktop.parent.mkdir(parents=True)
            if desktop_case == 'symlink':
                (root / 'unrelated-desktop').write_text('unrelated desktop')
                desktop.symlink_to(root / 'unrelated-desktop')
            else:
                desktop_target = executable if desktop_case == 'customized' else root / 'unrelated'
                desktop.write_text(f'[Desktop Entry]\nName=VideoDock\nExec="{desktop_target}"\n'
                                   'Comment=Personal custom comment\n')
                desktop.chmod(0o600)
        environment = dict(os.environ, HOME=str(home), CARGO_TARGET_DIR=str(target),
                           VIDEODOCK_DATA_DIR=str(profile), XDG_DATA_HOME=str(home / '.local/share'),
                           VIDEODOCK_MAC_APP=str(destination),
                           INSTALL_TEST_FAILURE=failure or '',
                           INSTALL_TEST_DESTINATION=str(destination),
                           INSTALL_TEST_TOOLS=str(tools),
                           PATH=str(tools) + os.pathsep + os.environ.get('PATH', ''))
        if profile_case == 'missing':
            (profile / 'state.sqlite').unlink()
            profile.rmdir()
        elif profile_case == 'relative':
            environment['VIDEODOCK_DATA_DIR'] = 'relative-profile'
        elif profile_case == 'default':
            environment.pop('VIDEODOCK_DATA_DIR')
        elif profile_case == 'busy':
            import fcntl
            lock = (profile / 'state.lock').open('w')
            self.addCleanup(lock.close)
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        # Shell functions keep real Qt binaries from overriding stubs after PATH setup.
        override_names = set(scripts) - {'uname', 'cargo', 'ffmpeg', 'ffprobe', 'yt-dlp', 'deno', 'git'}
        overrides = '\n'.join(f'{name}() {{ "$INSTALL_TEST_TOOLS/{name}" "$@"; }}'
                              for name in sorted(override_names))
        command = ['sh', '-c', overrides + '\n. "$0"',
                   str(PROJECT / 'scripts/rust/install.sh')]
        if running == 'before':
            legacy = subprocess.Popen([str(executable), '60'])
            self.addCleanup(lambda: (legacy.terminate(), legacy.wait()) if legacy.poll() is None else None)
        if running == 'after-swap':
            environment['INSTALL_TEST_FAILURE'] = 'hold_after_swap'
            first = subprocess.Popen(command, env=environment, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL, start_new_session=True)
            try:
                deadline = time.monotonic() + 10
                while not (home / 'swap-complete').exists():
                    if first.poll() is not None or time.monotonic() >= deadline:
                        self.fail('installer did not complete exchange')
                    time.sleep(0.05)
                try:
                    candidate = subprocess.Popen([str(executable), '60'])
                except OSError as error:
                    launch_error = error.errno
                else:
                    launch_error = None
                    candidate.terminate()
                    candidate.wait()
            finally:
                (home / 'swap-release').touch()
                try:
                    first.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    os.killpg(first.pid, 9)
                    first.wait()
            return launch_error, first.returncode, executable
        if concurrent or running == 'during-build':
            environment['INSTALL_TEST_FAILURE'] = 'hold'
            first = subprocess.Popen(command, env=environment, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL, start_new_session=True)
            try:
                deadline = time.monotonic() + 10
                while not (home / 'build-started').exists():
                    if first.poll() is not None or time.monotonic() >= deadline:
                        self.fail('first installer did not reach the build')
                    time.sleep(0.05)
                if running == 'during-build':
                    launch_error = None
                    try:
                        legacy = subprocess.Popen([str(executable), '60'])
                    except OSError as error:
                        launch_error = error.errno
                    else:
                        legacy.terminate()
                        legacy.wait()
                else:
                    environment['INSTALL_TEST_FAILURE'] = ''
                    result = subprocess.run(command, env=environment, capture_output=True,
                                            text=True, timeout=20)
                    old_content = executable.read_text()
            finally:
                (home / 'build-release').touch()
                try:
                    first.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    os.killpg(first.pid, 9)
                    first.wait()
            if running == 'during-build':
                return launch_error, first.returncode, executable
            return result, first.returncode, old_content, executable
        result = subprocess.run(command, env=environment, capture_output=True, text=True)
        if retry:
            if failure in ('sync_launch_parent', 'kill_launch_publish'):
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertEqual((profile / 'state.sqlite').read_bytes(), b'test profile')
                entry = home / '.local/bin/videodock'
                subprocess.run([str(entry)], env=environment, check=True)
                self.assertTrue((home / 'launcher-started').is_file())
            environment['INSTALL_TEST_FAILURE'] = ''
            second = subprocess.run(['sh', '-c', overrides + '\n. "$0"',
                                     str(PROJECT / 'scripts/rust/install.sh')],
                                    env=environment, capture_output=True, text=True)
            return result, second, executable, destination
        return result, executable, destination

    def test_notices_failure_preserves_previous_install(self):
        for platform in ('Darwin', 'Linux'):
            with self.subTest(platform=platform):
                result, executable, destination = self.install(platform, 'notices')
                self.assertEqual(result.returncode, 93, result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertTrue((destination / 'previous-resource').is_file())

    def test_linux_install_refuses_unavailable_profile_before_exchange(self):
        for case in ('missing', 'relative', 'busy'):
            with self.subTest(profile=case):
                result, executable, destination = self.install('Linux', profile_case=case)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertEqual((destination / 'previous-resource').read_text(), 'previous resource')
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_linux_signal_during_exchange_preserves_both_installations(self):
        result, executable, destination = self.install('Linux', 'term_during_swap')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(executable.read_text(), 'new executable')
        stages = list(destination.parent.glob('.videodock-install.*'))
        self.assertEqual(len(stages), 1)
        self.assertEqual((stages[0] / 'videodock/videodock').read_text(), 'previous working executable')
        self.assertEqual((stages[0] / 'videodock/previous-resource').read_text(), 'previous resource')
        self.assertTrue((stages[0] / 'installation.json').is_file())

    def test_linux_install_resolves_default_profile(self):
        result, executable, _ = self.install('Linux', profile_case='default')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(executable.read_text(), 'new executable')

    def test_linux_install_includes_recovery_for_new_and_existing_installations(self):
        for existing in (False, True):
            with self.subTest(existing=existing):
                result, _, destination = self.install('Linux', existing=existing)
                self.assertEqual(result.returncode, 0, result.stderr)
                helper = destination / 'videodock-recover'
                self.assertTrue(helper.is_file())
                self.assertTrue(os.access(helper, os.X_OK))
                self.assertEqual(helper.read_bytes(),
                                 (destination.parents[3] / 'tools/recovery-stub').read_bytes())

    def test_linux_install_preserves_external_recovery(self):
        result, _, destination = self.install('Linux')
        self.assertEqual(result.returncode, 0, result.stderr)
        helper = destination / 'videodock-recover'
        digest = hashlib.sha256(helper.read_bytes()).hexdigest()
        independent = destination.parent / 'videodock-recovery' / digest / 'videodock-recover'
        self.assertTrue(independent.is_file(), "external recovery is missing")
        self.assertEqual(independent.read_bytes(), helper.read_bytes())
        self.assertTrue(os.access(independent, os.X_OK))
        self.assertNotEqual(independent.stat().st_ino, helper.stat().st_ino)

    def test_linux_install_repairs_missing_recovery_without_removing_existing_data(self):
        result, executable, destination = self.install('Linux', external_case='missing')
        self.assertEqual(result.returncode, 0, result.stderr)
        helper = destination / 'videodock-recover'
        digest = hashlib.sha256(helper.read_bytes()).hexdigest()
        version = destination.parent / 'videodock-recovery' / digest
        self.assertEqual((version / 'videodock-recover').read_bytes(), helper.read_bytes())
        self.assertEqual((version / 'keep').read_text(), 'retained data')
        self.assertEqual(executable.read_text(), 'new executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')

    def test_linux_missing_recovery_rejects_sync_error_and_concurrent_target(self):
        for failure in ('sync_recovery_helper', 'concurrent_recovery_helper'):
            with self.subTest(failure=failure):
                result, executable, destination = self.install(
                    'Linux', failure=failure, external_case='missing')
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertEqual((destination / 'previous-resource').read_text(), 'previous resource')
                self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                                 b'test profile')
                versions = list((destination.parent / 'videodock-recovery').iterdir())
                self.assertEqual(len(versions), 1)
                version = versions[0]
                self.assertEqual((version / 'keep').read_text(), 'retained data')
                staged = list(version.glob('.preparing-helper.*'))
                self.assertEqual(len(staged), 1)
                self.assertEqual(staged[0].read_bytes(),
                                 (destination.parents[3] / 'tools/recovery-stub').read_bytes())
                target = version / 'videodock-recover'
                if failure == 'sync_recovery_helper':
                    self.assertFalse(target.exists())
                    self.assertIn('EIO', result.stderr)
                else:
                    self.assertEqual(target.read_text(), 'concurrent data')

    def test_linux_missing_recovery_rejects_candidate_changed_after_digest(self):
        result, executable, destination = self.install(
            'Linux', failure='changed_recovery_source', external_case='missing')
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(executable.read_text(), 'previous working executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')
        version, = (destination.parent / 'videodock-recovery').iterdir()
        self.assertEqual((version / 'keep').read_text(), 'retained data')
        self.assertFalse((version / 'videodock-recover').exists())

    def test_linux_install_preserves_unrelated_command(self):
        for case in ('file', 'symlink'):
            with self.subTest(case=case):
                result, executable, destination = self.install('Linux', command_case=case)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(executable.read_text(), 'previous working executable')
                entry = destination.parents[1] / 'bin/videodock'
                self.assertEqual(entry.read_text(), 'unrelated command')
                self.assertEqual(entry.is_symlink(), case == 'symlink')
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_linux_install_replaces_recognized_previous_helper_version(self):
        result, executable, destination = self.install('Linux', command_case='previous-helper')
        self.assertEqual(result.returncode, 0, result.stderr)
        entry = destination.parents[1] / 'bin/videodock'
        self.assertEqual(entry.read_bytes(), (destination / 'videodock-recover').read_bytes())
        self.assertEqual(executable.read_text(), 'new executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')
        self.assertEqual(len(list((destination.parent / 'videodock-recovery').iterdir())), 2)

    @unittest.skipUnless(sys.platform == 'linux' and shutil.which('strace'), 'requires Linux strace')
    def test_linux_launch_entry_sync_failure_keeps_previous_command(self):
        result, executable, destination = self.install(
            'Linux', failure='sync_launch_entry', command_case='previous-helper')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('EIO', result.stderr)
        entry = destination.parents[1] / 'bin/videodock'
        self.assertTrue(entry.read_bytes().endswith(b'\n# previous release\n'))
        self.assertEqual(executable.read_text(), 'previous working executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')
        subprocess.run([str(entry)], env=dict(os.environ, HOME=str(destination.parents[2])), check=True)
        self.assertTrue((destination.parents[2] / 'launcher-started').is_file())

    def test_linux_upgrade_when_previous_independent_helper_missing(self):
        result, executable, destination = self.install('Linux', command_case='previous-bundled')
        self.assertEqual(result.returncode, 0, result.stderr)
        entry = destination.parents[1] / 'bin/videodock'
        self.assertEqual(entry.read_bytes(), (destination / 'videodock-recover').read_bytes())
        self.assertEqual(executable.read_text(), 'new executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')

    def test_linux_upgrade_refuses_bundled_helper_symlink(self):
        result, executable, destination = self.install('Linux', command_case='previous-bundled-symlink')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(executable.read_text(), 'previous working executable')
        self.assertTrue((destination / 'videodock-recover').is_symlink())
        self.assertTrue((destination.parents[1] / 'bin/videodock').read_bytes().endswith(
            b'\n# previous release\n'))

    def test_linux_upgrade_refuses_unsafe_or_conflicting_previous_helper(self):
        for case in ('previous-bundled-hardlink', 'previous-bundled-mismatch',
                     'previous-bundled-unsafe-dir', 'previous-conflicting-reference'):
            with self.subTest(case=case):
                result, executable, destination = self.install('Linux', command_case=case)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertTrue((destination.parents[1] / 'bin/videodock').read_bytes().endswith(
                    b'\n# previous release\n'))
                self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                                 b'test profile')
                if case == 'previous-conflicting-reference':
                    entry = destination.parents[1] / 'bin/videodock'
                    digest = hashlib.sha256(entry.read_bytes()).hexdigest()
                    self.assertEqual((destination.parent / 'videodock-recovery' / digest /
                                      'videodock-recover').read_bytes(), b'conflicting executable')

    @unittest.skipUnless(sys.platform == 'linux' and shutil.which('strace'), 'requires Linux strace')
    def test_linux_launch_publication_interruption_allows_retry(self):
        for failure in ('sync_launch_parent', 'kill_launch_publish'):
            with self.subTest(failure=failure):
                first, retry, executable, destination = self.install(
                    'Linux', failure=failure, retry=True, command_case='previous-helper')
                self.assertNotEqual(first.returncode, 0)
                if failure == 'sync_launch_parent':
                    self.assertIn('EIO', first.stderr)
                else:
                    self.assertEqual(first.returncode, -9)
                self.assertEqual(retry.returncode, 0, retry.stderr)
                entry = destination.parents[1] / 'bin/videodock'
                self.assertEqual(entry.read_bytes(), (destination / 'videodock-recover').read_bytes())
                self.assertEqual(executable.read_text(), 'new executable')
                self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                                 b'test profile')

    def test_linux_install_keeps_legacy_entries_when_recovery_cannot_execute(self):
        result, executable, destination = self.install(
            'Linux', failure='bad_launcher', command_case='legacy', desktop_case='customized')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(executable.read_text(), 'previous working executable')
        entry = destination.parents[1] / 'bin/videodock'
        self.assertTrue(entry.is_symlink())
        self.assertEqual(os.readlink(entry), str(executable))
        desktop = destination.parents[1] / 'share/applications/videodock.desktop'
        self.assertEqual(desktop.read_text(), f'[Desktop Entry]\nName=VideoDock\nExec="{executable}"\n'
                                              'Comment=Personal custom comment\n')
        self.assertEqual(desktop.stat().st_mode & 0o777, 0o600)
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')

    def test_linux_install_preserves_custom_desktop_options(self):
        result, _, destination = self.install('Linux', desktop_case='customized')
        self.assertEqual(result.returncode, 0, result.stderr)
        desktop = destination.parents[1] / 'share/applications/videodock.desktop'
        self.assertIn('Comment=Personal custom comment\n', desktop.read_text())
        self.assertEqual(desktop.stat().st_mode & 0o777, 0o600)
        config = configparser.ConfigParser(interpolation=None)
        config.read(desktop)
        self.assertEqual(shlex.split(config['Desktop Entry']['Exec']),
                         [str(destination.parents[1] / 'bin/videodock')])

    def test_linux_install_preserves_unrelated_desktop(self):
        for case in ('file', 'symlink'):
            with self.subTest(case=case):
                result, executable, destination = self.install('Linux', desktop_case=case)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(executable.read_text(), 'previous working executable')
                desktop = destination.parents[1] / 'share/applications/videodock.desktop'
                if case == 'symlink':
                    self.assertTrue(desktop.is_symlink())
                    self.assertEqual(desktop.read_text(), 'unrelated desktop')
                else:
                    self.assertIn('Comment=Personal custom comment\n', desktop.read_text())
                    self.assertIn('unrelated', desktop.read_text())
                self.assertFalse((destination.parents[1] / 'bin/videodock').exists())
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_linux_install_refuses_unsafe_external_recovery(self):
        for case in ('symlink', 'collision'):
            with self.subTest(case=case):
                result, executable, destination = self.install('Linux', external_case=case)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(executable.read_text(), 'previous working executable')
                if case == 'symlink':
                    self.assertEqual((destination.parents[3] / 'outside/keep').read_text(),
                                     'outside data')
                    self.assertEqual(list((destination.parents[3] / 'outside').iterdir()),
                                     [destination.parents[3] / 'outside/keep'])
                else:
                    versions = list((destination.parent / 'videodock-recovery').iterdir())
                    self.assertEqual(len(versions), 1)
                    self.assertEqual((versions[0] / 'videodock-recover').read_text(),
                                     'conflicting data')

    def test_linux_install_preserves_retained_recovery_transaction(self):
        for name in ('.videodock-update-fixture', '.videodock-preparing-fixture'):
            with self.subTest(name=name):
                result, executable, destination = self.install('Linux', recovery=name)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertEqual(
                    (destination / name / 'profile/state.sqlite').read_bytes(),
                    b'recovery history',
                )
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_linux_install_preserves_recovery_created_during_move(self):
        result, executable, destination = self.install('Linux', 'recovery_during_move')
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(executable.read_text(), 'previous working executable')
        self.assertEqual(
            (destination / '.videodock-update-late/profile/state.sqlite').read_bytes(),
            b'late history',
        )

    def test_linux_interrupted_swap_keeps_installed_path_and_previous_copy(self):
        result, executable, destination = self.install('Linux', 'kill_during_swap')
        self.assertEqual(result.returncode, -9, result.stderr)
        self.assertTrue(executable.is_file(), 'installed executable disappeared')
        self.assertIn(executable.read_text(), ('previous working executable', 'new executable'))
        staging = list(destination.parent.glob('.videodock-install.*'))
        self.assertEqual(len(staging), 1)
        backups = [path for path in staging[0].rglob('videodock')
                   if path.is_file() and path.read_text() == 'previous working executable']
        self.assertTrue(backups, 'old executable was not retained')

    def test_linux_interrupted_swap_leaves_both_standard_entries_on_recovery(self):
        result, executable, destination = self.install('Linux', 'kill_during_swap')
        self.assertEqual(result.returncode, -9, result.stderr)
        home = destination.parents[2]
        entry = home / '.local/bin/videodock'
        desktop = home / '.local/share/applications/videodock.desktop'
        environment = dict(os.environ, HOME=str(home))
        marker = home / 'launcher-started'
        self.assertFalse(entry.is_symlink(), 'command must survive loss of external recovery')
        self.assertNotEqual(entry.stat().st_ino, (destination / 'videodock-recover').stat().st_ino)
        subprocess.run([str(entry)], env=environment, check=True)
        self.assertTrue(marker.is_file(), 'command did not execute recovery')
        marker.unlink()
        config = configparser.ConfigParser(interpolation=None)
        config.read(desktop)
        command = shlex.split(config['Desktop Entry']['Exec'])
        subprocess.run(command, env=environment, check=True)
        self.assertTrue(marker.is_file(), 'desktop entry did not execute recovery')
        self.assertEqual((home / '.local/share/videodock/state.sqlite').read_bytes(), b'test profile')
        self.assertEqual(len(list(destination.parent.glob('.videodock-install.*'))), 1)

    def test_linux_command_survives_missing_independent_helper_after_interruption(self):
        result, _, destination = self.install('Linux', 'kill_during_swap')
        self.assertEqual(result.returncode, -9, result.stderr)
        home = destination.parents[2]
        entry = home / '.local/bin/videodock'
        helper = destination / 'videodock-recover'
        digest = hashlib.sha256(helper.read_bytes()).hexdigest()
        independent = destination.parent / 'videodock-recovery' / digest / 'videodock-recover'
        independent.unlink()
        subprocess.run([str(entry)], env=dict(os.environ, HOME=str(home)), check=True)
        self.assertTrue((home / 'launcher-started').is_file())
        self.assertEqual((home / '.local/share/videodock/state.sqlite').read_bytes(), b'test profile')
        self.assertEqual(len(list(destination.parent.glob('.videodock-install.*'))), 1)

    def test_linux_retry_refuses_unresolved_interrupted_install(self):
        first, retry, executable, destination = self.install('Linux', 'kill_during_swap', retry=True)
        self.assertEqual(first.returncode, -9, first.stderr)
        self.assertNotEqual(retry.returncode, 0, retry.stderr)
        self.assertEqual(executable.read_text(), 'new executable')
        staging = list(destination.parent.glob('.videodock-install.*'))
        self.assertEqual(len(staging), 1)
        self.assertEqual((staging[0] / 'videodock/videodock').read_text(),
                         'previous working executable')
        self.assertIn(str(staging[0]), retry.stderr)

    def test_linux_interrupted_preparation_does_not_block_retry(self):
        first, retry, executable, destination = self.install('Linux', 'kill_before_journal', retry=True)
        self.assertEqual(first.returncode, -9, first.stderr)
        self.assertEqual(retry.returncode, 0, retry.stderr)
        self.assertEqual(executable.read_text(), 'new executable')
        preparations = list(destination.parent.glob('.videodock-preparing-install.*'))
        self.assertEqual(len(preparations), 1)
        self.assertEqual((preparations[0] / 'keep').read_bytes(), b'unfinished preparation')
        self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    @unittest.skipUnless(sys.platform == 'linux' and shutil.which('strace'), 'requires Linux strace')
    def test_linux_sync_failure_before_exchange_preserves_install_and_profile(self):
        for failure in ('sync_stage', 'sync_publication'):
            with self.subTest(failure=failure):
                result, executable, destination = self.install('Linux', failure)
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertIn('EIO', result.stderr)
                self.assertIn('(INJECTED)', result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')
                self.assertEqual((destination / 'previous-resource').read_text(), 'previous resource')
                profile = destination.parents[1] / 'share/videodock/state.sqlite'
                self.assertEqual(profile.read_bytes(), b'test profile')
                stages = list(destination.parent.glob('.videodock-install.*'))
                if failure == 'sync_publication':
                    self.assertEqual(len(stages), 1)
                    self.assertTrue((stages[0] / 'installation.json').is_file())
                    self.assertEqual((stages[0] / 'videodock/videodock').read_text(), 'new executable')
                else:
                    self.assertEqual(stages, [])

    def test_linux_interrupted_install_identifies_binaries_before_and_after_exchange(self):
        for failure in ('kill_before_swap', 'kill_during_swap'):
            with self.subTest(failure=failure):
                result, executable, destination = self.install('Linux', failure)
                self.assertEqual(result.returncode, -9, result.stderr)
                stages = list(destination.parent.glob('.videodock-install.*'))
                self.assertEqual(len(stages), 1)
                journal = stages[0] / 'installation.json'
                self.assertTrue(journal.is_file(), 'missing installation identity journal')
                data = json.loads(journal.read_text())
                self.assertEqual(data['previous_sha256'],
                                 hashlib.sha256(b'previous working executable').hexdigest())
                self.assertEqual(data['candidate_sha256'],
                                 hashlib.sha256(b'new executable').hexdigest())
                self.assertEqual(journal.stat().st_mode & 0o777, 0o600)
                current = hashlib.sha256(executable.read_bytes()).hexdigest()
                staged = hashlib.sha256((stages[0] / 'videodock/videodock').read_bytes()).hexdigest()
                self.assertEqual((current, staged),
                                 (data['previous_sha256'], data['candidate_sha256'])
                                 if failure == 'kill_before_swap'
                                 else (data['candidate_sha256'], data['previous_sha256']))

    def test_linux_install_identifies_exchange_when_binary_bytes_are_identical(self):
        for failure in ('same_before_swap', 'same_after_swap'):
            with self.subTest(failure=failure):
                result, executable, destination = self.install('Linux', failure)
                self.assertEqual(result.returncode, -9, result.stderr)
                stage, = destination.parent.glob('.videodock-install.*')
                data = json.loads((stage / 'installation.json').read_text())
                self.assertEqual(data['previous_sha256'], data['candidate_sha256'])
                current = str(destination.stat().st_ino)
                staged = str((stage / 'videodock').stat().st_ino)
                self.assertNotEqual(current, staged)
                self.assertEqual((current, staged),
                                 (data['previous_dir_inode'], data['candidate_dir_inode'])
                                 if failure == 'same_before_swap'
                                 else (data['candidate_dir_inode'], data['previous_dir_inode']))

    def test_linux_concurrent_installer_refuses_before_replacement(self):
        second, first_code, old_content, executable = self.install('Linux', concurrent=True)
        self.assertNotEqual(second.returncode, 0, second.stderr)
        self.assertEqual(old_content, 'previous working executable')
        self.assertEqual(first_code, 0)
        self.assertEqual(executable.read_text(), 'new executable')

    def test_linux_install_refuses_running_legacy_elf(self):
        result, executable, destination = self.install('Linux', running='before')
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(executable.read_bytes(), Path('/usr/bin/sleep').read_bytes())
        self.assertTrue((destination / 'previous-resource').is_file())
        self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_linux_install_prevents_legacy_elf_start_during_build(self):
        launch_error, code, executable = self.install('Linux', running='during-build')
        self.assertEqual(launch_error, errno.ETXTBSY)
        self.assertEqual(code, 0)
        self.assertEqual(executable.read_text(), 'new executable')

    def test_linux_install_prevents_candidate_start_until_install_completes(self):
        launch_error, code, executable = self.install('Linux', running='after-swap')
        self.assertEqual(launch_error, errno.ETXTBSY)
        self.assertEqual(code, 0)
        self.assertEqual(subprocess.run([str(executable), '0'], timeout=5).returncode, 0)

    def test_deployment_failure_preserves_previous_mac_app(self):
        result, executable, _ = self.install('Darwin', 'deploy')
        self.assertEqual(result.returncode, 94, result.stderr)
        self.assertEqual(executable.read_text(), 'previous working executable')

    def test_publish_failure_restores_previous_install(self):
        for platform in ('Darwin', 'Linux'):
            with self.subTest(platform=platform):
                result, executable, _ = self.install(platform, 'publish')
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(executable.read_text(), 'previous working executable')

    def test_signing_failure_preserves_previous_mac_app(self):
        result, executable, _ = self.install('Darwin', 'signing')
        self.assertEqual(result.returncode, 95, result.stderr)
        self.assertEqual(executable.read_text(), 'previous working executable')

    def test_desktop_failure_restores_previous_linux_install(self):
        result, executable, destination = self.install('Linux', 'desktop')
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertEqual(executable.read_text(), 'previous working executable')
        stages = list(destination.parent.glob('.videodock-install.*'))
        self.assertEqual(len(stages), 1, 'rollback must retain the recoverable transaction')
        stage = stages[0]
        journal = json.loads((stage / 'installation.json').read_text())
        self.assertEqual(journal['previous_dir_inode'], str(destination.stat().st_ino))
        self.assertEqual(journal['candidate_dir_inode'], str((stage / 'videodock').stat().st_ino))
        self.assertEqual((stage / 'videodock/videodock').read_text(), 'new executable')
        self.assertEqual((destination.parents[1] / 'share/videodock/state.sqlite').read_bytes(),
                         b'test profile')

    def test_publish_failure_without_previous_install_leaves_no_partial_install(self):
        for platform in ('Darwin', 'Linux'):
            with self.subTest(platform=platform):
                result, _, destination = self.install(platform, 'publish', existing=False)
                self.assertEqual(result.returncode, 96, result.stderr)
                self.assertFalse(destination.exists())
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])

    def test_success_replaces_complete_install_and_cleans_staging(self):
        for platform in ('Darwin', 'Linux'):
            with self.subTest(platform=platform):
                result, executable, destination = self.install(platform)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(executable.read_text(), 'new executable')
                licenses = (destination / 'Contents/Resources/licenses' if platform == 'Darwin'
                            else destination / 'licenses')
                self.assertTrue((licenses / 'GPL-3.0.txt').is_file())
                self.assertFalse((destination / 'previous-resource').exists())
                self.assertEqual(list(destination.parent.glob('.videodock-install.*')), [])
                if platform == 'Linux':
                    helper = destination / 'videodock-recover'
                    digest = hashlib.sha256(helper.read_bytes()).hexdigest()
                    independent = destination.parent / 'videodock-recovery' / digest / 'videodock-recover'
                    self.assertEqual((destination.parents[1] / 'bin/videodock').read_bytes(),
                                     independent.read_bytes())

    def test_linux_success_retains_previous_installation_privately(self):
        result, _, destination = self.install('Linux')
        self.assertEqual(result.returncode, 0, result.stderr)
        backups = list(destination.parent.glob('.videodock-backup.*'))
        self.assertEqual(len(backups), 1)
        backup = backups[0]
        self.assertEqual(backup.stat().st_mode & 0o777, 0o700)
        self.assertEqual((backup / 'videodock/videodock').read_text(), 'previous working executable')
        self.assertEqual((backup / 'videodock/previous-resource').read_text(), 'previous resource')
        self.assertTrue((backup / 'installation.json').is_file())

    def test_linux_backup_collision_preserves_both_installations(self):
        result, executable, destination = self.install('Linux', failure='backup_collision')
        self.assertNotEqual(result.returncode, 0, result.stderr)
        backup, = destination.parent.glob('.videodock-backup.*')
        stage, = destination.parent.glob('.videodock-install.*')
        self.assertEqual((backup / 'keep').read_text(), 'existing backup')
        self.assertEqual(executable.read_text(), 'new executable')
        self.assertEqual((stage / 'videodock/videodock').read_text(), 'previous working executable')
        self.assertEqual((stage / 'videodock/previous-resource').read_text(), 'previous resource')


if __name__ == '__main__':
    unittest.main()
