"""Publish validated Actions packages without granting a browser local-file access."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

MACOS_RELEASE_STEPS = [
    'Verify native macOS interface and real Engine in English and Russian',
    'Import Developer ID Application identity',
    'Build and verify application bundle',
    'Notarize and verify macOS release DMG',
    'Verify native macOS automatic update and rollback',
    'Upload verified macOS release DMG',
]


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def gh(*arguments):
    result = subprocess.run(['gh', *arguments], capture_output=True, text=True)
    require(result.returncode == 0, 'GitHub operation failed: ' + arguments[0])
    return result.stdout


def api(path):
    return json.loads(gh('api', path))


def nonruntime(path):
    return (path in {'README.md', 'TASK.md', 'crates/desktop/TASK.md',
                     'scripts/rust/publish-release.py', 'scripts/rust/check-macos-frameworks.py',
                     'scripts/rust/check-macos-update.py'}
            or path == '.github/workflows/native-builds.yml'
            or path.startswith(('docs/', 'crates/core/tests/',
                                'crates/media/tests/', 'crates/desktop/tests/',
                                'scripts/rust/tests/')))


def producer_sources_match(paths, kind):
    return all(nonruntime(path) or (kind != 'macos' and path in {
        'scripts/rust/repair-macos-frameworks.py', 'scripts/rust/import-macos-signing.py',
        'scripts/rust/package-macos-release.py'})
               or (kind == 'windows' and path in {
                   'crates/core/src/updater/macos.rs', 'crates/core/src/updater/macos/recovery.rs'})
               for path in paths)


def succeeded(job, names):
    return all(len(matches := [step for step in job['steps'] if step['name'] == name]) == 1
               and matches[0]['conclusion'] == 'success' for name in names)


def require_macos_release_steps(jobs, version=None):
    steps = MACOS_RELEASE_STEPS
    label = 'notarized'
    if version in ('0.2.5', '0.2.8', '0.2.9', '0.2.12', '0.2.14', '0.2.15', '0.2.16', '0.2.17', '0.2.18'):
        steps = ['Verify native macOS interface and real Engine in English and Russian',
                 'Import VideoDock signing identity', 'Build and verify application bundle',
                 'Verify project-signed macOS release ZIP', 'Verify native macOS automatic update and rollback',
                 'Upload verified macOS release ZIP']
        if version in ('0.2.14', '0.2.15', '0.2.16', '0.2.17', '0.2.18'):
            steps = [step.replace('release ZIP', 'release DMG') for step in steps]
        label = 'project-signed'
    for arch in ('x64', 'arm64'):
        matches = [job for job in jobs if job['name'].startswith(f'macos ({arch},')]
        require(len(matches) == 1 and succeeded(matches[0], steps),
                f'macOS {arch} {label} release gates did not pass')


def tag_commit(reference, loader):
    seen = set()
    while reference['type'] == 'tag':
        sha = reference['sha']
        require(re.fullmatch(r'[0-9a-f]{40}', sha) and sha not in seen and len(seen) < 8,
                'Invalid or cyclic annotated tag')
        seen.add(sha)
        reference = loader(sha)['object']
    require(reference['type'] == 'commit' and re.fullmatch(r'[0-9a-f]{40}', reference['sha']),
            'Tag does not point to a commit')
    return reference['sha']


def check_tag(repo, tag, source):
    matches = [ref for ref in api(f'repos/{repo}/git/matching-refs/tags/{tag}')
               if ref['ref'] == 'refs/tags/' + tag]
    require(len(matches) <= 1, 'Duplicate tag references')
    if matches:
        commit = tag_commit(matches[0]['object'], lambda sha: api(f'repos/{repo}/git/tags/{sha}'))
        require(commit == source, 'Existing tag points to different release source')


def section(text, header):
    lines = text.splitlines()
    starts = [index for index, line in enumerate(lines)
              if re.fullmatch(re.escape(header) + r'\s*(?:#.*)?', line)]
    require(len(starts) <= 1, 'Duplicate workflow section')
    if not starts:
        require(not any(line.startswith(header) for line in lines), 'Unsupported inline workflow section')
        return ''
    start, indent = starts[0], len(header) - len(header.lstrip())
    end = len(lines)
    for index in range(start + 1, len(lines)):
        line = lines[index]
        if line.strip() and not line.lstrip().startswith('#') and len(line) - len(line.lstrip()) <= indent:
            end = index
            break
    return '\n'.join(lines[start:end]).rstrip()


def build_inputs_match(producer, source, jobs):
    headers = ['env:', 'permissions:', 'defaults:'] + ['  ' + name + ':' for name in jobs]
    return all(section(producer, header) == section(source, header) for header in headers)


def validate_linux_verification(repo, number, producer, source):
    require(re.fullmatch(r'[1-9][0-9]*', number), 'Invalid Linux verification run ID')
    run = api(f'repos/{repo}/actions/runs/{number}')
    require(run['repository']['full_name'].lower() == repo.lower()
            and run['status'] == 'completed' and run['conclusion'] == 'success'
            and run['event'] == 'workflow_dispatch' and run['workflow_id'] == producer['workflow_id']
            and run['actor']['login'].lower() == repo.split('/')[0].lower(), 'Invalid Linux verifier')
    head = run['head_sha']
    require(re.fullmatch(r'[0-9a-f]{40}', head), 'Invalid verifier SHA')
    diff = subprocess.run(['git', 'diff', '--name-only', head, source], capture_output=True, text=True)
    require(diff.returncode == 0 and producer_sources_match(diff.stdout.splitlines(), 'linux'),
            'Runtime source differs from verifier')
    workflow = subprocess.run(['git', 'show', head + ':.github/workflows/native-builds.yml'], capture_output=True, text=True)
    require(workflow.returncode == 0 and build_inputs_match(workflow.stdout,
            Path('.github/workflows/native-builds.yml').read_text(), ['flatpak-verify']),
            'Linux verification definition differs')
    for test in ('check-client-launch.py', 'check-flatpak-proxy.py'):
        path = 'crates/desktop/tests/' + test
        proof_test = subprocess.run(['git', 'show', head + ':' + path], capture_output=True, text=True)
        require(proof_test.returncode == 0 and proof_test.stdout == Path(path).read_text(),
                'Verified client assertions differ')
    jobs = api(f'repos/{repo}/actions/runs/{number}/jobs?filter=latest&per_page=100')['jobs']
    matches = [job for job in jobs if job['name'] == 'flatpak-verify']
    require(len(matches) == 1 and matches[0]['conclusion'] == 'success'
            and succeeded(matches[0], ['Verify installed Flatpak client and visible window']), 'Linux verification did not pass')
    artifacts = api(f'repos/{repo}/actions/runs/{number}/artifacts?per_page=100')['artifacts']
    matches = [artifact for artifact in artifacts if artifact['name'] == 'flatpak-verification']
    require(len(matches) == 1 and not matches[0]['expired'] and 0 < matches[0]['size_in_bytes'] < 32 * 1024**2
            and matches[0]['workflow_run']['id'] == int(number) and matches[0]['workflow_run']['head_sha'] == head,
            'Invalid verification artifact')
    report_artifact = matches[0]
    require(isinstance(report_artifact.get('digest'), str)
            and re.fullmatch(r'sha256:[0-9a-f]{64}', report_artifact['digest']), 'Verification artifact digest missing')
    with tempfile.TemporaryDirectory(prefix='videodock-verification-') as temporary:
        directory = Path(temporary)
        gh('run', 'download', number, '--repo', repo, '--name', 'flatpak-verification', '--dir', str(directory))
        report = directory / 'verification.json'
        require(report.is_file() and not report.is_symlink() and 0 < report.stat().st_size < 8192,
                'Linux verification manifest missing')
        value = json.loads(report.read_text())
    keys = {'version', 'producer_run_id', 'source_sha', 'artifact_id', 'artifact_digest', 'package_name',
            'package_sha256', 'worker_proxy', 'worker_startup', 'gui_visible'}
    require(isinstance(value, dict) and set(value) == keys and type(value['version']) is int and value['version'] == 2,
            'Invalid verification manifest')
    require(type(value['producer_run_id']) is int and value['producer_run_id'] == producer['id']
            and value['source_sha'] == producer['head_sha'], 'Verification producer mismatch')
    artifacts = api(f'repos/{repo}/actions/runs/{producer["id"]}/artifacts?per_page=100')['artifacts']
    matches = [artifact for artifact in artifacts if artifact['name'] == 'VideoDock-linux-flatpak-x86_64']
    require(len(matches) == 1 and not matches[0]['expired'] and type(value['artifact_id']) is int
            and value['artifact_id'] == matches[0]['id'] and value['artifact_digest'] == matches[0]['digest']
            and matches[0]['workflow_run']['id'] == producer['id']
            and matches[0]['workflow_run']['head_sha'] == producer['head_sha']
            and re.fullmatch(r'sha256:[0-9a-f]{64}', value['artifact_digest']), 'Verified artifact mismatch')
    version = tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version']
    require(value['package_name'] == f'VideoDock-{version}-linux-x86_64.flatpak'
            and isinstance(value['package_sha256'], str) and re.fullmatch(r'[0-9a-f]{64}', value['package_sha256'])
            and all(value[key] is True for key in ('worker_proxy', 'worker_startup', 'gui_visible')),
            'Linux verification evidence incomplete')
    return {'run_id': int(number), 'head_sha': head, 'artifact_id': report_artifact['id'],
            'artifact_digest': report_artifact['digest'], 'producer_artifact_id': value['artifact_id'],
            'producer_artifact_digest': value['artifact_digest'],
            'package_name': value['package_name'], 'package_sha256': value['package_sha256']}


def validate_producer(repo, number, source, kind):
    require(re.fullmatch(r'[1-9][0-9]*', number), 'Invalid producer run ID')
    run = api(f'repos/{repo}/actions/runs/{number}')
    require(run['repository']['full_name'].lower() == repo.lower(), 'Producer repository mismatch')
    require(run['status'] == 'completed', 'Producer is not complete')
    head = run['head_sha']
    require(re.fullmatch(r'[0-9a-f]{40}', head), 'Invalid producer SHA')
    diff = subprocess.run(['git', 'diff', '--name-only', head, source], capture_output=True, text=True)
    require(diff.returncode == 0, 'Producer history unavailable')
    require(producer_sources_match(diff.stdout.splitlines(), kind), 'Runtime source differs from producer')
    jobs = api(f'repos/{repo}/actions/runs/{number}/jobs?filter=latest&per_page=100')['jobs']
    workflow = subprocess.run(['git', 'show', head + ':.github/workflows/native-builds.yml'],
                              capture_output=True, text=True)
    require(workflow.returncode == 0, 'Producer workflow unavailable')
    source_workflow = Path('.github/workflows/native-builds.yml').read_text()
    builders = ['linux', 'linux-flatpak'] if kind == 'linux' else [kind]
    require(build_inputs_match(workflow.stdout, source_workflow, builders), 'Producer build inputs differ')
    result = {'run_id': int(number), 'head_sha': head}
    if kind == 'linux':
        require(any(job['name'] == 'linux' and job['conclusion'] == 'success' for job in jobs), 'Native Linux gates did not pass')
        matches = [job for job in jobs if job['name'] == 'linux-flatpak']
        require(len(matches) == 1 and matches[0]['conclusion'] in ('success', 'failure')
                and succeeded(matches[0], ['Prepare offline sources and writable SDK', 'Build and package against the Flatpak SDK'])
                and all(step['conclusion'] in ('success', 'skipped', 'failure') for step in matches[0]['steps'])
                and [step['name'] for step in matches[0]['steps'] if step['conclusion'] == 'failure']
                    == (['Verify installed Flatpak runtime and client'] if matches[0]['conclusion'] == 'failure' else []),
                'Flatpak build gates did not pass')
        require('check-client-launch.py "$RUNNER_TEMP/flatpak-worker"' in workflow.stdout,
                'Installed Flatpak client coverage missing')
        result['verification'] = validate_linux_verification(repo, os.environ.get('LINUX_VERIFICATION_RUN', ''), run, source)
    elif kind == 'windows':
        needed = ['Verify Windows package staging rollback', 'Test and build Windows package',
                  'Verify installed client with clean PATH', 'Build Windows installer',
                  'Verify native Windows interface and real Engine in English and Russian',
                  'Verify Windows browser proxy routing',
                  'Verify automatic update installer handoff']
        require(any(job['name'] == 'windows' and succeeded(job, needed) for job in jobs),
                'Windows package gates did not pass')
    else:
        require(run['event'] == 'workflow_dispatch'
                and run['actor']['login'].lower() == repo.split('/')[0].lower(),
                'macOS release must be built by the repository owner')
        require_macos_release_steps(jobs, tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version'])
    return result


def collect(repo, run, artifact, directory, expected):
    destination = directory / artifact
    destination.mkdir()
    gh('run', 'download', run, '--repo', repo, '--name', artifact, '--dir', str(destination))
    files = [path for path in destination.rglob('*') if path.is_file()]
    require(not any(path.is_symlink() for path in destination.rglob('*')), 'Unexpected artifact symlink')
    require({path.name for path in files if path.name != 'SHA256SUMS'} == set(expected),
            'Unexpected package contents: ' + artifact)
    require(all(path.parent == destination and 0 < path.stat().st_size < 2 * 1024**3 for path in files),
            'Unexpected package layout or size: ' + artifact)
    if artifact.startswith('VideoDock-macos-release-'):
        verify_macos_archive(next(iter(expected)), destination)
    return {path.name: path for path in files if path.name != 'SHA256SUMS'}


def verify_macos_archive(name, directory):
    sums = directory / 'SHA256SUMS'
    require(sums.is_file() and 0 < sums.stat().st_size < 256, 'Missing macOS verification checksum')
    with (directory / name).open('rb') as file:
        digest = hashlib.file_digest(file, 'sha256').hexdigest()
    require(sums.read_text() == f'{digest}  {name}\n',
            'macOS release DMG differs from the verified archive')


def main():
    if sys.argv[1:] == ['--self-test']:
        assert nonruntime('docs/releases/0.2.0.md') and nonruntime('.github/workflows/native-builds.yml')
        assert nonruntime('crates/desktop/tests/appearance.cpp')
        for path in ['crates/desktop/qml/Main.qml', 'crates/core/src/pipeline.rs',
                     'Cargo.lock', 'scripts/rust/install.sh', 'LICENSES/GPL-3.0.txt']:
            assert not nonruntime(path), path
        assert succeeded({'steps': [{'name': 'UI', 'conclusion': 'success'}]}, ['UI'])
        assert not succeeded({'steps': [{'name': 'UI', 'conclusion': 'failure'}]}, ['UI'])
        assert not succeeded({'steps': []}, ['UI'])
        assert not succeeded({'steps': [{'name': 'UI', 'conclusion': 'success'},
                                         {'name': 'UI', 'conclusion': 'failure'}]}, ['UI'])
        source = 'a' * 40
        assert tag_commit({'type': 'commit', 'sha': source}, lambda _: None) == source
        assert tag_commit({'type': 'tag', 'sha': 'b' * 40},
                          lambda _: {'object': {'type': 'commit', 'sha': source}}) == source
        try:
            tag_commit({'type': 'tag', 'sha': 'b' * 40},
                       lambda _: {'object': {'type': 'tag', 'sha': 'b' * 40}})
        except RuntimeError:
            pass
        else:
            raise AssertionError('Cyclic tag accepted')
        before = 'env:\n  A: one\njobs:\n  windows:\n    run: build\n  macos:\n    run: build\n'
        assert build_inputs_match(before, before, ['windows'])
        assert not build_inputs_match(before, before.replace('A: one', 'A: two'), ['windows'])
        assert not build_inputs_match(before, before.replace('run: build', 'run: other'), ['windows'])
        assert not nonruntime('.github/scripts/change-package.sh')
        assert producer_sources_match(['scripts/rust/repair-macos-frameworks.py'], 'windows')
        assert producer_sources_match(['scripts/rust/repair-macos-frameworks.py'], 'linux')
        assert not producer_sources_match(['scripts/rust/repair-macos-frameworks.py'], 'macos')
        assert producer_sources_match(['crates/core/src/updater/macos.rs'], 'windows')
        assert producer_sources_match(['crates/core/src/updater/macos/recovery.rs'], 'windows')
        assert not producer_sources_match(['crates/core/src/updater/macos/other-input'], 'windows')
        assert not producer_sources_match(['crates/core/src/updater/macos/recovery.rs'], 'linux')
        assert not producer_sources_match(['crates/core/src/updater/macos.rs'], 'linux')
        assert not producer_sources_match(['crates/core/src/updater/macos.rs'], 'macos')
        print('Release gate self-check passed')
        return
    repo, source = os.environ['GITHUB_REPOSITORY'], os.environ['GITHUB_SHA']
    require(re.fullmatch(r'[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+', repo), 'Invalid repository')
    require(re.fullmatch(r'[0-9a-f]{40}', source), 'Invalid release source')
    require(os.environ['GITHUB_ACTOR'].lower() == repo.split('/')[0].lower(), 'Only the owner may publish')
    version = tomllib.loads(Path('Cargo.toml').read_text())['workspace']['package']['version']
    tag = os.environ['RELEASE_TAG']
    require(tag == 'v' + version and re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag), 'Tag/version mismatch')
    notes = Path('docs/releases') / (version + '.md')
    require(notes.is_file(), 'Release notes missing')
    check_tag(repo, tag, source)
    windows, linux, macos = (os.environ[key] for key in ['WINDOWS_RUN', 'LINUX_RUN', 'MACOS_RUN'])
    producers = {kind: validate_producer(repo, number, source, kind)
                 for kind, number in [('windows', windows), ('linux', linux), ('macos', macos)]}
    releases = api(f'repos/{repo}/releases?per_page=100')
    matching = [release for release in releases if release['tag_name'] == tag]
    require(len(matching) == 1 and matching[0]['draft'] and not matching[0]['prerelease'],
            'Expected one unpublished stable release draft')
    release = matching[0]
    with tempfile.TemporaryDirectory(prefix='videodock-release-') as temporary:
        directory = Path(temporary)
        packages = {}
        specs = [
            (windows, 'VideoDock-windows-x64', {f'VideoDock-{version}-windows-x64-Setup.exe': f'VideoDock-{version}-windows-x64-Setup.exe'}),
            (linux, 'VideoDock-linux-arch-x86_64', {'VideoDock-linux-arch-x86_64.tar.gz': f'VideoDock-{version}-linux-arch-x86_64.tar.gz'}),
            (linux, 'VideoDock-linux-flatpak-x86_64', {f'VideoDock-{version}-linux-x86_64.flatpak': f'VideoDock-{version}-linux-x86_64.flatpak'}),
            (macos, 'VideoDock-macos-release-x64', {'VideoDock-macos-x64.dmg': f'VideoDock-{version}-macos-x64.dmg'}),
            (macos, 'VideoDock-macos-release-arm64', {'VideoDock-macos-arm64.dmg': f'VideoDock-{version}-macos-arm64.dmg'}),
        ]
        output = directory / 'release'
        output.mkdir()
        for run, artifact, mapping in specs:
            for name, path in collect(repo, run, artifact, directory, mapping).items():
                destination = output / mapping[name]
                shutil.copyfile(path, destination)
                with destination.open('rb') as file:
                    digest = hashlib.file_digest(file, 'sha256').hexdigest()
                packages[destination.name] = {'sha256': digest, 'bytes': destination.stat().st_size}
        verified = producers['linux']['verification']
        require(packages[verified['package_name']]['sha256'] == verified['package_sha256'],
                'Release Flatpak differs from the verified package')
        manifest = {'version': version, 'notes': notes.read_text(encoding='utf-8'), 'source_sha': source, 'producers': producers, 'packages': packages}
        (output / 'build-manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        with (output / 'build-manifest.json').open('rb') as file:
            digest = hashlib.file_digest(file, 'sha256').hexdigest()
        sums = [info['sha256'] + '  ' + name for name, info in sorted(packages.items())]
        (output / 'SHA256SUMS').write_text('\n'.join(sums + [digest + '  build-manifest.json']) + '\n')
        existing = {asset['name']: asset.get('digest') for asset in release['assets']}
        require(set(existing) <= {path.name for path in output.iterdir()}, 'Draft contains unexpected assets')
        fresh = api(f'repos/{repo}/releases/{release["id"]}')
        require(fresh['draft'] and not fresh['prerelease'] and fresh['tag_name'] == tag,
                'Release state changed before update')
        require(fresh['updated_at'] == release['updated_at'], 'Draft changed while packages were downloaded')
        gh('release', 'edit', tag, '--repo', repo, '--target', source,
           '--title', 'VideoDock ' + version, '--notes-file', str(notes))
        for path in sorted(output.iterdir()):
            if path.name in existing:
                with path.open('rb') as file:
                    expected = 'sha256:' + hashlib.file_digest(file, 'sha256').hexdigest()
                require(existing[path.name] == expected, 'Existing draft asset differs; refusing to delete it')
            else:
                gh('release', 'upload', tag, '--repo', repo, str(path))
        for attempt in range(15):
            current = api(f'repos/{repo}/releases/{release["id"]}')
            if all(asset.get('digest') for asset in current['assets']):
                break
            time.sleep(2)
        require(current['draft'] and not current['prerelease'], 'Release state changed during upload')
        require({asset['name'] for asset in current['assets']} == {path.name for path in output.iterdir()},
                'Uploaded asset set mismatch')
        for asset in current['assets']:
            with (output / asset['name']).open('rb') as file:
                expected = 'sha256:' + hashlib.file_digest(file, 'sha256').hexdigest()
            require(asset.get('digest') == expected, 'Uploaded asset checksum mismatch')
        check_tag(repo, tag, source)
        gh('release', 'edit', tag, '--repo', repo, '--draft=false', '--prerelease=false', '--latest')
        print(f'Published {repo} {tag}: five packages, manifest and verified checksums')


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print('Release stopped: ' + str(error), file=sys.stderr)
        raise SystemExit(1)
