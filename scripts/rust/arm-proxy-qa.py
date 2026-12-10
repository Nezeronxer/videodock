"""One-off public-video test on Apple Silicon using a short-lived public route."""
import concurrent.futures
import ipaddress
import json
import os
from pathlib import Path
import subprocess
import sys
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
    results['russian'] = download(selected, 'viewing_language_complete_360p', 'russian', 'ru')
    results['english'] = download(selected, 'viewing_language_complete_360p', 'english', 'en')
    results['reported_shorts'] = download(selected, 'viewing_language_complete_360p', 'shorts',
                                          video='L0c25N9sXMU')
(report / 'result.json').write_text(json.dumps(results, indent=2) + '\n')
print(json.dumps(results), flush=True)
if not results or not all(results.values()) or len(results) != 4:
    raise SystemExit(1)
