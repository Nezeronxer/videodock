"""Run published VideoDock with a disposable queue on a fresh VM."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess as sp
import sys
import tempfile
import time
import uuid

assets = {
    'arm64': ('macos-arm64.zip', '7ee8b6db3906f8f5d9bb8abbe50a86cc561cfd9457222e89f4fcf4fed2109a9d'),
    'intel': ('macos-x64.zip', '95c69e41bfbd2a83e6854c89dacadee229dcce75c71fc70d6329b74ca986ab7f'),
    'windows': ('windows-x64-Setup.exe', 'd462ad0d698f67d14cfe194a476b8917db042327c8395c30dd67024f908fe1f1'),
    'portable': ('windows-x64.zip', '70808a78a5a8e465cf73c7f46525ed4a9a9ca3c56da54f01545fef25c7bed46d'),
    'arch': ('linux-arch-x86_64.tar.gz', '8e0f9a13b84168128264538666754162ebd79b6a62460daf64d2e785894bac19'),
    'flatpak': ('linux-x86_64.flatpak', '79a6ff9f8e16263331e5d8f15d3b41fe620284c9425da46ce18a6f78aeb2fb74'),
}
cases = {
    'YouTube': 'https://www.youtube.com/watch?v=jNQXAC9IVRw',
    'Shorts': 'https://www.youtube.com/shorts/4wayF-jA2Os?feature=share',
    'TikTok': 'https://www.tiktok.com/@an1mu_official/video/7699773233578495250',
    'SoundCloud': 'https://soundcloud.com/forss/flickermood',
    'MP4': 'https://media.w3.org/2010/05/sintel/trailer.mp4',
    'Spotify': 'https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT',
    'Vimeo': 'https://vimeo.com/33951933',
    'Dailymotion': 'https://www.dailymotion.com/video/x84sh87',
}


def run(*args):
    sp.run(args, check=True, timeout=360)


def install(kind, root):
    name, digest = assets[kind]
    file = root / ('VideoDock-0.2.9-' + name)
    run('curl', '-fsSL', '--retry', '3', '-o', file,
        'https://github.com/Nezeronxer/videodock/releases/download/v0.2.9/' + file.name)
    with file.open('rb') as f:
        h = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
        if h.hexdigest() != digest:
            raise RuntimeError('Release hash mismatch')
    print('SHA256 verified', kind, flush=True)
    if kind in ('intel', 'arm64'):
        run('ditto', '-x', '-k', file, root)
        run('codesign', '--verify', '--deep', '--strict', root / 'VideoDock.app')
        return [root / 'VideoDock.app/Contents/MacOS/VideoDock']
    if kind == 'windows':
        run(file, '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/DIR=' + str(root / 'installed'))
        return [root / 'installed/VideoDock.exe']
    if kind == 'portable':
        run('tar', '-xf', file, '-C', root)
        return [root / 'VideoDock.exe']
    if kind == 'arch':
        run('tar', '-xzf', file, '-C', root)
        return [root / 'VideoDock-linux-arch-x86_64/bin/videodock']
    run('flatpak', 'install', '--user', '--noninteractive', '-y', file)
    return ['flatpak', 'run', '--filesystem=' + str(root),
            '--env=VIDEODOCK_DATA_DIR=' + str(root / 'profile'), 'io.github.Nezeronxer.VideoDock']


def check(kind, root):
    cmd = install(kind, root)
    profile = root / 'profile'
    profile.mkdir()
    out = root / 'downloads'
    out.mkdir()
    env = dict(os.environ, VIDEODOCK_DATA_DIR=str(profile))
    version = sp.check_output([*cmd, '--version'], env=env, timeout=45).strip()
    if version != b'VideoDock 0.2.9':
        raise RuntimeError('Unexpected version')
    jobs = []
    for key, url in cases.items():
        audio = key in ('SoundCloud', 'Spotify')
        select = dict(media_type='audio' if audio else 'video', container='mp3' if audio else 'mp4',
                      quality=240 if key == 'YouTube' else 1080)
        jobs.append(dict(id=str(uuid.uuid4()), title=key, url=url, state='queued', progress=0,
                         kind='video', media_type=select['media_type'], created_at=int(time.time()),
                         _spec=dict(selection=select, output_dir=str(out), filename=None)))
    state = dict(jobs=jobs, subscriptions=[], onboarding_completed=True, _automatic_updates_v1=True,
                 settings=dict(simultaneousDownloads=1, autoUpdate=False))
    db = sqlite3.connect(profile / 'state.sqlite')
    db.execute('CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL)')
    db.execute('INSERT INTO state VALUES(1,?)', (json.dumps(state),))
    db.commit()
    names = {j['id']: name for j, name in zip(jobs, cases)}
    result = {}
    with (root / 'client.log').open('wb') as log:
        proc = sp.Popen(cmd, env=env, stdout=log, stderr=log)
        try:
            for _ in range(420):
                time.sleep(1)
                if proc.poll() is not None:
                    print(log.name, log.tell(), 'bytes')
                    raise RuntimeError('Client exited early with code ' + str(proc.returncode))
                rows = json.loads(db.execute('SELECT value FROM state').fetchone()[0])['jobs']
                for row in rows:
                    name = names[row['id']]
                    if name in result or row['state'] not in ('complete', 'error'):
                        continue
                    size = 0
                    if row['state'] == 'complete':
                        path = Path(row['path']).resolve(strict=True)
                        if not path.is_relative_to(out.resolve()) or not path.is_file():
                            raise RuntimeError('Invalid output')
                        size = path.stat().st_size
                    error = row.get('error', '')
                    category = next((token for token in ['403', '429', 'YouTube', 'HTML5', 'HLS', 'TikTok', 'FFmpeg', 'HTTP', 'прокси'] if token in error), 'other')
                    result[name] = size if size else category
                    print('VM_RESULT', kind, name, result[name], flush=True)
                if len(result) == len(cases):
                    break
            if len(result) != len(cases):
                print('States', [(names[row['id']], row['state']) for row in rows])
                raise TimeoutError('Incomplete queue')
            if not all(isinstance(result[name], int) for name in ('YouTube', 'Shorts', 'TikTok', 'SoundCloud', 'MP4')):
                raise RuntimeError('One or more primary downloads failed')
        finally:
            db.close()
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=20)


if __name__ == '__main__':
    folder = Path(tempfile.mkdtemp(prefix='vd-test-', dir=Path.home() if sys.argv[1] == 'flatpak' else None))
    check(sys.argv[1], folder)
