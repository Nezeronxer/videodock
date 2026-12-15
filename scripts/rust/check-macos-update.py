"""Exercise the production macOS helper and signed GUI in isolated application copies.

Usage: python3 scripts/rust/check-macos-update.py /path/to/VideoDock.app [report-dir]
Use the same signing identity as the source bundle.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

PROJECT = Path(__file__).resolve().parents[2]
TEST = 'updater::macos::tests::native_handoff'
# Intel runners verify a universal Qt SDK. Allow time for both signatures,
# the bundle swap and the full GUI startup/rollback window.
INTEL = platform.machine() == 'x86_64'


def run(arguments, **kwargs):
    return subprocess.run([str(value) for value in arguments], check=True, **kwargs)


def version(app):
    return plistlib.loads((app / 'Contents/Info.plist').read_bytes())['CFBundleShortVersionString']


def processes(root):
    result = subprocess.check_output(['/bin/ps', '-axo', 'pid=,command='], text=True)
    return [int(line.split(None, 1)[0]) for line in result.splitlines()
            if str(root) in line and '/Contents/' in line]


def stop_fixture(root):
    for pid in processes(root):
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    deadline = time.monotonic() + 10
    while processes(root) and time.monotonic() < deadline:
        time.sleep(0.1)
    assert not processes(root), 'Fixture GUI/helper did not exit'


def seed(profile):
    profile.mkdir()
    browser = profile / 'browser'
    browser.mkdir(mode=0o700)
    (browser / 'fixture-site-data').write_bytes(b'existing browser site data')
    (browser / 'fixture-site-data').chmod(0o600)
    (profile / 'secrets.json').write_text('{}')
    (profile / 'secrets.json').chmod(0o600)
    downloads = profile / 'downloads'
    downloads.mkdir()
    existing = downloads / 'existing.mp4'
    existing.write_bytes(b'existing download must survive update and rollback\0')
    state = {'settings': {'autoUpdate': False, 'language': 'en', 'theme': 'dark',
                          'path': str(downloads)}, '_automatic_updates_v1': True,
             'jobs': [{'id': 'update-fixture-history', 'state': 'complete',
                       'title': 'Existing completed download', 'path': str(existing), 'kind': 'video', 'media_type': 'video', 'created_at': 1,
                       'url': 'https://example.invalid/fixture', 'progress': 100}],
             'subscriptions': [], 'onboarding_completed': True}
    with sqlite3.connect(profile / 'state.sqlite') as database:
        database.execute('CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL)')
        database.execute('INSERT INTO state VALUES(1, ?)', (json.dumps(state),))
    return existing, existing.read_bytes()


def assert_profile(profile, existing, original):
    assert existing.read_bytes() == original, 'Existing download changed'
    assert (profile / 'browser/fixture-site-data').read_bytes() == b'existing browser site data'
    assert (profile / 'secrets.json').read_text() == '{}'
    assert (profile / 'secrets.json').stat().st_mode & 0o777 == 0o600
    assert (profile / 'browser').stat().st_mode & 0o777 == 0o700
    with sqlite3.connect(profile / 'state.sqlite') as database:
        assert database.execute('PRAGMA integrity_check').fetchone()[0] == 'ok'
        state = json.loads(database.execute('SELECT value FROM state WHERE id=1').fetchone()[0])
    assert state['settings']['autoUpdate'] is False, 'User update preference changed'
    assert state['settings']['language'] == 'en' and state['settings']['theme'] == 'dark'
    assert any(job['id'] == 'update-fixture-history' and job['state'] == 'complete'
               and job['path'] == str(existing) and job['kind'] == 'video'
               and job['media_type'] == 'video' and job['progress'] == 100
               for job in state['jobs']), 'Completed history disappeared'


def archive(app, path):
    run(['/usr/bin/hdiutil', 'create', '-quiet', '-format', 'UDRO', '-fs', 'HFS+',
         '-volname', 'VideoDock', '-srcfolder', app.parent, path],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def update_for(path):
    with path.open('rb') as source:
        digest = hashlib.file_digest(source, 'sha256').hexdigest()
    return {'version': '999.0.0', 'url': 'https://example.invalid/fixture.dmg',
            'sha256': digest, 'bytes': path.stat().st_size}


def fixture(package, archive_path, destination, report, *, rollback=False, reject=False, migrated=False, interrupted=False):
    destination.mkdir()
    current = destination / 'VideoDock.app'
    run(['/usr/bin/ditto', package, current], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    old_version = version(current)
    profile = destination / 'profile'
    existing, original = seed(profile)
    if rollback:
        partial = profile / 'staging/fixture-job/partial'
        partial.parent.mkdir(parents=True)
        partial.write_bytes(b'partial download')
        lock_named_partial = partial.parent / 'LOCK'
        lock_named_partial.write_bytes(b'partial data named LOCK')
        unchanged = [profile / 'state.sqlite', profile / 'browser',
                     profile / 'browser/fixture-site-data', partial, lock_named_partial]
        inodes = [(path.stat().st_dev, path.stat().st_ino) for path in unchanged]
    before = hashlib.sha256((profile / 'state.sqlite').read_bytes()).hexdigest()
    environment = {**os.environ, 'VIDEODOCK_FIXTURE_CURRENT': str(current),
                   'VIDEODOCK_FIXTURE_ARCHIVE': str(archive_path),
                   'VIDEODOCK_FIXTURE_PROFILE': str(profile),
                   'VIDEODOCK_FIXTURE_UPDATE': json.dumps(update_for(archive_path))}
    environment.pop('VIDEODOCK_UPDATE_STAGE', None)
    if rollback:
        # The real helper runs before Qt initialization; only its new GUI child fails.
        environment['QT_QPA_PLATFORM'] = 'videodock-fixture-invalid-platform'
    else:
        environment.pop('QT_QPA_PLATFORM', None)
    if reject:
        environment['VIDEODOCK_FIXTURE_REJECT'] = '1'
    if interrupted:
        environment['VIDEODOCK_FIXTURE_HOLD_BEFORE_MIGRATION'] = '1'
    loaded_job = None
    log = report / (destination.name + '.log')
    try:
        with log.open('wb') as output:
            run(['cargo', 'test', '-p', 'videodock-core', '--lib', '--locked', TEST,
                 '--', '--ignored', '--exact', '--nocapture'], cwd=PROJECT,
                env=environment, stdout=output, stderr=subprocess.STDOUT, timeout=480 if INTEL else 240)
        deadline = time.monotonic() + (480 if INTEL else 150)
        while time.monotonic() < deadline:
            stages = list(destination.glob('.videodock-update-*'))
            if interrupted:
                if not stages or not (stages[0] / 'previous.app').is_dir():
                    time.sleep(0.2)
                    continue
                stage, = stages
                agent = Path.home() / 'Library/LaunchAgents' / (
                    'com.nezeronxer.videodock.recover.' + stage.name.removeprefix('.videodock-update-') + '.plist')
                settings = plistlib.loads(agent.read_bytes())
                assert settings['RunAtLoad'] and settings['ProgramArguments'] == [
                    str(stage / 'Recovery.app/Contents/MacOS/VideoDock'), '--recover-macos-update', str(stage)]
                stop_fixture(destination)
                domain = f'gui/{os.getuid()}'
                run(['/bin/launchctl', 'bootstrap', domain, agent])
                loaded_job = domain + '/' + settings['Label']
                while not (stage / 'outcome').is_file() or agent.exists():
                    assert time.monotonic() < deadline, 'Registered recovery job did not finish'
                    time.sleep(0.2)
                assert (stage / 'outcome').read_text().endswith(' restored') and version(current) == old_version
                assert hashlib.sha256((profile / 'state.sqlite').read_bytes()).hexdigest() == before
                break
            if reject:
                assert not stages, 'Rejected DMG left a live handoff'
                assert version(current) == old_version
                assert hashlib.sha256((profile / 'state.sqlite').read_bytes()).hexdigest() == before
                break
            if migrated:
                preserved = [stage for stage in stages
                             if (stage / 'previous.app').is_dir()
                             and (stage / 'profile/state.sqlite').is_file()
                             and (stage / 'update.log').is_file()
                             and 'Профиль изменился; автоматический откат остановлен' in
                             (stage / 'update.log').read_text(errors='replace')]
                if preserved:
                    assert version(current) == '999.0.0', 'Changed profile caused bundle replacement'
                    assert version(preserved[0] / 'previous.app') == old_version
                    assert hashlib.sha256((preserved[0] / 'profile/state.sqlite').read_bytes()).hexdigest() == before
                    with sqlite3.connect(profile / 'state.sqlite') as database:
                        assert database.execute('SELECT value FROM fixture_migration').fetchone() == ('committed migration',)
                    run(['/usr/bin/codesign', '--verify', '--deep', '--strict', preserved[0] / 'previous.app'],
                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
                    stage = preserved[0]
                    recovery = subprocess.Popen([
                        str(stage / 'Recovery.app/Contents/MacOS/VideoDock'),
                        '--recover-macos-update', str(stage)])
                    try:
                        try:
                            result = recovery.wait(timeout=240 if INTEL else 60)
                        except subprocess.TimeoutExpired:
                            with (report / (destination.name + '-recovery-sample.log')).open('w') as output:
                                subprocess.run(['/usr/bin/sample', str(recovery.pid), '3'],
                                               stdout=output, stderr=subprocess.STDOUT,
                                               timeout=90, check=False)
                            result = recovery.wait(timeout=240)
                        assert result == 0, f'Recovery exited with status {result}'
                    finally:
                        if recovery.poll() is None:
                            recovery.kill()
                            recovery.wait()
                    assert (stage / 'outcome').read_text().endswith(' review') and version(current) == '999.0.0'
                    with sqlite3.connect(profile / 'state.sqlite') as database:
                        assert database.execute('SELECT value FROM fixture_migration').fetchone() == ('committed migration',)
                    break
            elif rollback:
                recovered = [stage for stage in stages if (stage / 'profile/state.sqlite').is_file()
                             and not (stage / 'previous.app').exists()
                             and (stage / 'update.log').is_file()
                             and 'исходный пакет и профиль восстановлены' in
                             (stage / 'update.log').read_text(errors='replace')]
                if recovered:
                    assert version(current) == old_version, 'Rollback did not restore the old bundle'
                    assert hashlib.sha256((profile / 'state.sqlite').read_bytes()).hexdigest() == before
                    assert [(path.stat().st_dev, path.stat().st_ino) for path in unchanged] == inodes, \
                        'Rollback replaced unchanged profile files'
                    assert partial.read_bytes() == b'partial download'
                    assert (recovered[0] / 'profile/staging/fixture-job/LOCK').read_bytes() == \
                        b'partial data named LOCK'
                    break
            elif not stages and version(current) == '999.0.0':
                assert processes(destination), 'Updated GUI did not remain alive after acknowledgment'
                with sqlite3.connect(profile / 'state.sqlite') as db:
                    state = json.loads(db.execute('SELECT value FROM state WHERE id=1').fetchone()[0])
                    assert state['capabilities']['auto_update'] is True
                break
            time.sleep(0.2)
        else:
            diagnostics = report / (destination.name + '-processes.log')
            with diagnostics.open('w') as output:
                subprocess.run(['/bin/ps', '-axo', 'pid,ppid,state,etime,command'],
                               stdout=output, stderr=subprocess.STDOUT, check=False)
                for pid in processes(destination):
                    output.write(f'\nSample of fixture process {pid}\n')
                    output.flush()
                    subprocess.run(['/usr/bin/sample', str(pid), '3'], stdout=output,
                                   stderr=subprocess.STDOUT, timeout=90, check=False)
            raise AssertionError('Native update handoff did not reach the expected result')
        assert_profile(profile, existing, original)
        run(['/usr/bin/codesign', '--verify', '--deep', '--strict', current],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    finally:
        if loaded_job:
            subprocess.run(['/bin/launchctl', 'bootout', loaded_job], capture_output=True)
        stop_fixture(destination)
        for stage in destination.glob('.videodock-update-*'):
            source = stage / 'update.log'
            if source.exists():
                shutil.copyfile(source, report / (destination.name + '-helper.log'))
            agent = Path.home() / 'Library/LaunchAgents' / (
                'com.nezeronxer.videodock.recover.' + stage.name.removeprefix('.videodock-update-') + '.plist')
            if agent.is_file() and plistlib.loads(agent.read_bytes())['ProgramArguments'][-1] == str(stage):
                agent.unlink()
        shutil.rmtree(destination)
    print(f'macOS update {destination.name}: passed', flush=True)


def main():
    if sys.platform != 'darwin':
        raise SystemExit('Native update fixture requires macOS')
    package = Path(sys.argv[1]).resolve(strict=True)
    report = Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else Path(os.environ.get('RUNNER_TEMP', tempfile.gettempdir())) / 'macos-update-report'
    report.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='videodock-native-update-') as directory:
        root = Path(directory).resolve()
        new = root / 'candidate/VideoDock.app'
        new.parent.mkdir()
        run(['/usr/bin/ditto', package, new], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        plist_path = new / 'Contents/Info.plist'
        info = plistlib.loads(plist_path.read_bytes())
        info['CFBundleShortVersionString'] = info['CFBundleVersion'] = '999.0.0'
        plist_path.write_bytes(plistlib.dumps(info))
        identity = os.environ.get('VIDEODOCK_MACOS_DEVELOPER_IDENTITY')
        signing = ['--timestamp', '--options', 'runtime'] if identity else []
        run(['/usr/bin/codesign', '--force', '--sign', identity or 'VideoDock Self-Signed', *signing, new],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        good_dmg = root / 'signed-update.dmg'
        archive(new, good_dmg)
        fixture(package, good_dmg, root / 'successful-replacement', report)
        fixture(package, good_dmg, root / 'startup-rollback', report, rollback=True)
        migrated = root / 'migration-candidate/VideoDock.app'
        migrated.parent.mkdir()
        run(['/usr/bin/ditto', new, migrated], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        run(['/usr/bin/clang', '-Wall', '-Wextra', '-Werror',
             PROJECT / 'scripts/rust/tests/macos-failed-migration.c', '-lsqlite3',
             '-o', migrated / 'Contents/MacOS/VideoDock'], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        run(['/usr/bin/codesign', '--force', '--sign', identity or 'VideoDock Self-Signed', *signing, migrated],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        migration_dmg = root / 'migration-update.dmg'
        archive(migrated, migration_dmg)
        fixture(package, migration_dmg, root / 'changed-profile-refusal', report, migrated=True)
        fixture(package, migration_dmg, root / 'interrupted-launch-agent', report, interrupted=True)
        run(['/usr/bin/codesign', '--force', '--sign', '-', new],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        wrong_dmg = root / 'wrong-signature.dmg'
        archive(new, wrong_dmg)
        fixture(package, wrong_dmg, root / 'signature-rejection', report, reject=True)
        traversal_dmg = root / 'traversal.dmg'
        unsafe = root / 'escaping-link/VideoDock.app'
        unsafe.mkdir(parents=True)
        (unsafe / 'escape').symlink_to('../../outside-fixture')
        archive(unsafe, traversal_dmg)
        fixture(package, traversal_dmg, root / 'traversal-rejection', report, reject=True)
        assert not (root / 'outside-fixture').exists(), 'Traversal escaped staging'
    (report / 'result.json').write_text(json.dumps({'success': True, 'checks': [
        'signed replacement', 'real GUI startup acknowledgment', 'profile and history',
        'existing download', 'browser and secrets preservation', 'startup rollback and unchanged profile files',
        'changed profile refusal', 'recovery via launchd after helper termination',
        'signature rejection', 'traversal rejection']}, indent=2))


if __name__ == '__main__':
    main()
