"""One-off public-video test on Apple Silicon using a short-lived public route."""
import concurrent.futures
import ipaddress
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import time
import urllib.parse
import urllib.request

report = Path(sys.argv[1])
report.mkdir(parents=True, exist_ok=True)
source = 'https://raw.githubusercontent.com/proxifly/free-proxy-list/main/proxies/protocols/socks5/data.txt'
with urllib.request.urlopen(source, timeout=20) as response:
    lines = response.read(1_000_000).decode('utf-8').splitlines()
proxies = []
for line in lines:
    try:
        address = urllib.parse.urlsplit(line)
        if address.scheme == 'socks5' and address.port and ipaddress.ip_address(address.hostname).is_global:
            proxies.append(line.replace('socks5://', 'socks5h://', 1))
    except (TypeError, ValueError):
        pass

def probe(proxy):
    result = subprocess.run(['curl', '--silent', '--proxy', proxy, '--max-time', '8',
                             '--output', '/dev/null', '--write-out', '%{http_code}',
                             'https://www.youtube.com/generate_204'], capture_output=True, text=True)
    return result.returncode == 0 and result.stdout == '204'

with concurrent.futures.ThreadPoolExecutor(max_workers=24) as pool:
    viable = [proxy for proxy, ok in zip(proxies[:160], pool.map(probe, proxies[:160])) if ok]
print(f'{len(viable)} of {min(len(proxies), 160)} public routes passed HTTPS probe', flush=True)
results = {}

def download(proxy, test, name, language=None, video=None):
    env = {**os.environ, 'VIDEODOCK_TEST_PROXY': proxy,
           'VIDEODOCK_TEST_OUTPUT_DIR': str(report / name)}
    env.pop('VIDEODOCK_TEST_AUDIO_LANGUAGE', None)
    if language:
        env['VIDEODOCK_TEST_AUDIO_LANGUAGE'] = language
    if video:
        env['VIDEODOCK_TEST_VIDEO'] = video
    with (report / (name + '.log')).open('w') as log:
        try:
            proc = subprocess.run(['cargo', 'test', '-p', 'videodock-core', '--test',
                                   'youtube_downloads', test, '--locked', '--', '--ignored',
                                   '--exact', '--nocapture'], env=env, stdout=log,
                                  stderr=subprocess.STDOUT, timeout=230)
            return proc.returncode == 0
        except subprocess.TimeoutExpired:
            log.write('\nQA command timed out\n')
            return False

selected = None
for number, proxy in enumerate(viable[:8], 1):
    if download(proxy, 'zoo_complete_240p', f'route-{number}'):
        selected = proxy
        break
results['short_public_video'] = selected is not None
if selected:
    def queue_download(proxy, name, language, video, minimum, tag):
        root = report / name
        root.mkdir()
        output = root / 'output'
        output.mkdir()
        address = urllib.parse.urlsplit(proxy)
        executable = Path(os.environ['CARGO_TARGET_DIR']) / 'debug/examples/ui_engine'
        with (root / 'engine.log').open('w') as log:
            engine = subprocess.Popen([str(executable), str(root / 'profile')], stdin=subprocess.PIPE,
                                      stdout=subprocess.PIPE, stderr=log, text=True, bufsize=1)
            def request(data):
                engine.stdin.write(json.dumps(data) + '\n')
                engine.stdin.flush()
                if not select.select([engine.stdout], [], [], 120)[0]:
                    raise TimeoutError('Engine did not answer')
                result = json.loads(engine.stdout.readline())
                if result['result'].get('error'):
                    raise RuntimeError(result['result']['error'])
                return result['snapshot']
            try:
                request({'action': 'settings', 'values': {
                    'language': language, 'path': str(output), 'tagsEnabled': False,
                    'smartMode': True, 'quality': 360, 'container': 'mp4',
                    'proxyEnabled': True, 'proxyType': 'SOCKS5',
                    'proxyHost': address.hostname, 'proxyPort': address.port}})
                request({'action': 'parse', 'url': f'https://www.youtube.com/watch?v={video}'})
                deadline = time.monotonic() + 300
                while time.monotonic() < deadline:
                    snapshot = request({'snapshot': True})
                    jobs = [job for job in snapshot['jobs'] if video in job.get('url', '')]
                    if jobs and jobs[0]['state'] in ('complete', 'error'):
                        break
                    time.sleep(2)
                else:
                    raise TimeoutError('Download did not finish')
                if jobs[0]['state'] != 'complete':
                    raise RuntimeError(jobs[0].get('error', 'download failed'))
                media = jobs[0]['path']
                subprocess.run(['ffmpeg', '-v', 'error', '-xerror', '-i', media, '-map', '0:v:0',
                                '-map', '0:a:0', '-f', 'null', '-'], check=True, timeout=180,
                               stdout=log, stderr=log)
                data = subprocess.check_output(['ffprobe', '-v', 'error', '-show_entries',
                                                'format=duration:stream=codec_type:stream_tags=language',
                                                '-of', 'json', media], text=True, timeout=30)
                probe_data = json.loads(data)
                assert float(probe_data['format']['duration']) >= minimum, 'Video is incomplete'
                audio = next(stream for stream in probe_data['streams'] if stream['codec_type'] == 'audio')
                if tag:
                    assert audio.get('tags', {}).get('language') == tag, 'Unexpected audio language'
                (root / 'probe.json').write_text(data)
                return True
            except (AssertionError, OSError, RuntimeError, TimeoutError, subprocess.SubprocessError) as error:
                log.write(f'\nQA failed: {error}\n')
                return False
            finally:
                engine.kill()
                engine.wait()

    for name, language, video, minimum, tag in [
        ('russian', 'ru', 'w1Pr_lXdW2A', 820, 'rus'),
        ('english', 'en', 'w1Pr_lXdW2A', 820, 'eng'),
        ('reported_shorts', 'ru', 'L0c25N9sXMU', 80, None),
    ]:
        results[name] = False
        for index, proxy in enumerate([selected] + [p for p in viable if p != selected][:3]):
            if queue_download(proxy, f'{name}-{index + 1}', language, video, minimum, tag):
                results[name] = True
                break
(report / 'result.json').write_text(json.dumps(results, indent=2) + '\n')
print(json.dumps(results), flush=True)
if not results or not all(results.values()) or len(results) != 4:
    raise SystemExit(1)
