"""Build verified macOS disk images from signed application bundles."""
import base64
import binascii
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

CODESIGN = '/usr/bin/codesign'
XCRUN = '/usr/bin/xcrun'
MACH_O = {
    bytes.fromhex(value) for value in (
        'feedface', 'cefaedfe', 'feedfacf', 'cffaedfe',
        'cafebabe', 'bebafeca', 'cafebabf', 'bfbafeca',
    )
}


def run(*args):
    subprocess.run(args, check=True)


def signing_targets(app):
    targets = []
    for path in app.rglob('*'):
        if path.is_symlink():
            continue
        if path.is_dir() and path.suffix in {'.app', '.framework', '.xpc', '.appex'}:
            targets.append(path)
        elif path.is_file():
            with path.open('rb') as source:
                if source.read(4) in MACH_O:
                    targets.append(path)
    # Sign the helpers and dylibs before the bundles that seal them.
    return sorted(targets, key=lambda p: (-len(p.parts), p)) + [app]


def verify_signature(app, team):
    if not re.fullmatch(r'[A-Z0-9]{10}', team):
        raise ValueError('Expected a valid VIDEODOCK_MACOS_TEAM_ID')
    requirement = (
        '=identifier "com.nezeronxer.videodock" and anchor apple generic'
        ' and certificate 1[field.1.2.840.113635.100.6.2.6]'
        ' and certificate leaf[field.1.2.840.113635.100.6.1.13]'
        f' and certificate leaf[subject.OU] = "{team}"'
    )
    run(CODESIGN, '--verify', '--deep', '--strict', '-R', requirement, app)


def sign(app, team, identity):
    if not re.fullmatch(r'[0-9A-F]{40}', identity):
        raise ValueError('Developer ID Application identity was not imported')
    for target in signing_targets(app):
        # Keep Qt WebEngine entitlements but do not keep the old signing requirements.
        run(CODESIGN, '--force', '--sign', identity, '--options', 'runtime', '--timestamp',
            '--preserve-metadata=identifier,entitlements', target)
    verify_signature(app, team)


def zip_app(app, archive):
    run('/usr/bin/ditto', '-c', '-k', '--sequesterRsrc', '--keepParent', app, archive)


def notarize(archive, directory):
    key_data, key_id, issuer = (os.environ.get(name, '') for name in (
        'VIDEODOCK_NOTARY_KEY', 'VIDEODOCK_NOTARY_KEY_ID', 'VIDEODOCK_NOTARY_ISSUER'))
    if not key_data or not key_id or not issuer:
        raise ValueError('App Store Connect team API key, key ID and issuer are required')
    key = directory / 'notary.p8'
    try:
        with os.fdopen(os.open(key, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'wb') as file:
            file.write(base64.b64decode(key_data, validate=True))
        result = subprocess.run([
            XCRUN, 'notarytool', 'submit', archive, '--key', key, '--key-id', key_id,
            '--issuer', issuer, '--wait', '--timeout', '25m', '--output-format', 'json',
        ], capture_output=True, text=True, timeout=1800)
    except (binascii.Error, subprocess.TimeoutExpired):
        raise RuntimeError('Notarization key could not be decoded or the submission timed out') from None
    finally:
        key.unlink(missing_ok=True)
    try:
        response = json.loads(result.stdout)
        status, submission = response['status'], response['id']
    except (ValueError, KeyError, TypeError):
        raise RuntimeError('Apple returned no notarization result; check credentials or service availability') from None
    if not isinstance(submission, str) or not re.fullmatch(r'[0-9a-fA-F-]{36}', submission):
        raise RuntimeError('Apple did not return a valid notarization submission ID')
    if result.returncode or status != 'Accepted':
        raise RuntimeError(f'Apple did not accept notarization; inspect notarytool log for {submission}')
    print(f'Apple accepted submission {submission}', flush=True)


def verify_distribution(app, team):
    verify_signature(app, team)
    run(XCRUN, 'stapler', 'validate', app)
    run('/usr/bin/syspolicy_check', 'distribution', app)
    run('/usr/sbin/spctl', '--assess', '--type', 'execute', '--verbose=2', app)


def disk_image(app, image, team):
    with tempfile.TemporaryDirectory(prefix='videodock-image-') as work:
        root = Path(work)
        stage = root / 'source'
        stage.mkdir()
        run('/usr/bin/ditto', app, stage / 'VideoDock.app')
        (stage / 'Applications').symlink_to('/Applications')
        run('/usr/bin/hdiutil', 'create', '-quiet', '-format', 'UDZO', '-fs', 'HFS+',
            '-volname', 'VideoDock', '-srcfolder', stage, image)
        run('/usr/bin/hdiutil', 'verify', image)
        mount = root / 'mount'
        mount.mkdir()
        run('/usr/bin/hdiutil', 'attach', '-readonly', '-nobrowse', '-mountpoint', mount, image)
        installed = root / 'installed' / 'VideoDock.app'
        try:
            if (mount / 'Applications').readlink() != Path('/Applications'):
                raise ValueError('Missing Applications shortcut')
            installed.parent.mkdir()
            run('/usr/bin/ditto', mount / 'VideoDock.app', installed)
        finally:
            run('/usr/bin/hdiutil', 'detach', mount)
        if team:
            verify_distribution(installed, team)
        else:
            run(CODESIGN, '--verify', '--deep', '--strict', '-R',
                '=identifier "com.nezeronxer.videodock" and certificate leaf = H"3ffd8c9fcb44cd392aa2e22f98db38e1b4256a3c"', installed)
        run('/usr/bin/cmp', app / 'Contents/MacOS/VideoDock', installed / 'Contents/MacOS/VideoDock')
        check = Path(__file__).resolve().parents[2] / 'crates/desktop/tests/check-client-launch.py'
        run('/usr/bin/env', 'PATH=/usr/bin:/bin:/usr/sbin:/sbin', '/usr/bin/python3',
            check, installed / 'Contents/MacOS/VideoDock')


def package(app, output, team):
    if output.suffix != '.dmg' or output.exists():
        raise ValueError('Expected a new DMG destination')
    with tempfile.TemporaryDirectory(prefix='videodock-release-') as temporary:
        directory = Path(temporary)
        if team:
            verify_signature(app, team)
            # Apple's app submission is transient and never distributed.
            submission = directory / 'submission.zip'
            zip_app(app, submission)
            notarize(submission, directory)
            run(XCRUN, 'stapler', 'staple', app)
            verify_distribution(app, team)
        image = directory / output.name
        disk_image(app, image, team)
        with image.open('rb') as file:
            digest = hashlib.file_digest(file, 'sha256').hexdigest()
        output.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(image, output)
        (output.parent / 'SHA256SUMS').write_text(f'{digest}  {output.name}\n')


def main():
    args = sys.argv[1:]
    if (sys.platform != 'darwin' or not args
            or len(args) != {'sign': 2, 'package': 3, 'project-dmg': 3}.get(args[0])):
        raise SystemExit('Usage on macOS: package-macos-release.py sign APP | package APP DMG | project-dmg APP DMG')
    app = Path(args[1]).resolve(strict=True)
    team = os.environ.get('VIDEODOCK_MACOS_TEAM_ID', '')
    if args[0] == 'sign':
        sign(app, team, os.environ.get('VIDEODOCK_MACOS_DEVELOPER_IDENTITY', ''))
    else:
        if args[0] == 'package' and not team:
            raise ValueError('Developer ID release requires an Apple team')
        package(app, Path(args[2]).resolve(), team if args[0] == 'package' else '')


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f'macOS release stopped: {error}') from None
