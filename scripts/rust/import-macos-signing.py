"""Import the application's stable signing identity into an ephemeral CI keychain."""
import base64
import os
from pathlib import Path
import re
import secrets
import shlex
import subprocess
import sys
import tempfile

developer = sys.argv[1:] == ['--developer-id']
if sys.argv[1:] and not developer:
    raise SystemExit('Usage: import-macos-signing.py [--developer-id]')
prefix = 'VIDEODOCK_MACOS_DEVELOPER_' if developer else 'VIDEODOCK_MACOS_'
certificate = os.environ.get(prefix + 'CERTIFICATE')
password = os.environ.get(prefix + 'CERT_PASSWORD')
if not certificate or not password:
    raise SystemExit('Mac signing identity: missing')
if sys.platform != 'darwin':
    raise SystemExit('Mac signing identity requires macOS')

def security(stage, *arguments):
    result = subprocess.run(['security', *arguments], capture_output=True)
    if result.returncode:
        raise SystemExit(f'Mac signing identity: {stage} failed')
    return result.stdout.decode('utf-8')

name = 'videodock-developer-id' if developer else 'videodock-signing'
keychain = Path(os.environ['RUNNER_TEMP']) / (name + '.keychain-db')
if keychain.exists():
    raise SystemExit('Refusing to replace an existing signing keychain')
keychain_password = secrets.token_hex(32)
with tempfile.TemporaryDirectory(prefix='videodock-cert-') as directory:
    p12 = Path(directory) / 'identity.p12'
    p12.write_bytes(base64.b64decode(certificate, validate=True))
    p12.chmod(0o600)
    previous = shlex.split(security('search list', 'list-keychains', '-d', 'user'))
    security('create', 'create-keychain', '-p', keychain_password, str(keychain))
    security('timeout', 'set-keychain-settings', '-lut', '3600', str(keychain))
    security('unlock', 'unlock-keychain', '-p', keychain_password, str(keychain))
    security('import', 'import', str(p12), '-k', str(keychain), '-P', password, '-T', '/usr/bin/codesign')
    security('access', 'set-key-partition-list', '-S', 'apple-tool:,apple:,codesign:', '-s', '-k', keychain_password, str(keychain))
    if developer:
        team = os.environ.get('VIDEODOCK_MACOS_TEAM_ID', '')
        if not re.fullmatch(r'[A-Z0-9]{10}', team):
            raise SystemExit('Mac signing identity: invalid Developer Team ID')
        identities = security('find identity', 'find-identity', '-v', '-p', 'codesigning', str(keychain))
        hashes = re.findall(r'^\s*\d+\)\s+([0-9A-F]{40}) "Developer ID Application: [^"\n]+ \('
                            + team + r'\)"\s*$', identities, re.M)
        if len(hashes) != 1:
            raise SystemExit('Mac signing identity: expected one valid Developer ID Application identity for the configured team')
        with Path(os.environ['GITHUB_ENV']).open('a') as environment:
            environment.write(f'VIDEODOCK_MACOS_DEVELOPER_IDENTITY={hashes[0]}\n')
    else:
        security('certificate', 'find-certificate', '-c', 'VideoDock Self-Signed', str(keychain))
    security('search list', 'list-keychains', '-d', 'user', '-s', str(keychain), *previous)
print('Mac signing identity: ready')
