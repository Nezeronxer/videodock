"""Download a fixture through the installed Flatpak's configured HTTP proxy."""

import http.server
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time


APP = "io.github.Nezeronxer.VideoDock"
URL = "http://videodock-test.invalid/sample.mp4"
report = Path(sys.argv[1]).resolve()
report.mkdir(parents=True, exist_ok=True)
sample = subprocess.check_output(
    ["flatpak", "run", "--command=ffmpeg", APP, "-v", "error",
     "-f", "lavfi", "-i", "color=c=blue:s=160x90:r=10",
     "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100",
     "-t", "1", "-c:v", "libx264", "-c:a", "aac",
     "-movflags", "frag_keyframe+empty_moov", "-f", "mp4", "pipe:1"],
    timeout=60,
)
requests = []


class Proxy(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.serve_sample(True)

    def do_HEAD(self):
        self.serve_sample(False)

    def serve_sample(self, body):
        if self.path != URL:
            self.send_error(404)
            return
        requests.append({"method": self.command, "url": self.path})
        first, last = 0, len(sample) - 1
        header = self.headers.get("Range")
        if header:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", header)
            if not match:
                self.send_error(416)
                return
            first = int(match[1])
            last = min(last, int(match[2])) if match[2] else last
            if first > last:
                self.send_error(416)
                return
        self.send_response(206 if header else 200)
        self.send_header("Content-Type", "video/mp4")
        self.send_header("Content-Length", str(last - first + 1))
        self.send_header("Accept-Ranges", "bytes")
        if header:
            self.send_header("Content-Range", f"bytes {first}-{last}/{len(sample)}")
        self.end_headers()
        if body:
            self.wfile.write(sample[first:last + 1])

    def log_message(self, *_):
        pass


app_data = Path.home() / ".var/app" / APP / "data"
app_data.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="proxy-qa-", dir=app_data) as temporary:
    profile = Path(temporary)
    output = profile / "output"
    output.mkdir()
    database = profile / "state.sqlite"
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
        thread = threading.Thread(target=proxy.serve_forever, daemon=True)
        thread.start()
        settings = {
            "language": "en", "path": str(output), "smartMode": True,
            "proxyEnabled": True, "proxyType": "HTTP",
            "proxyHost": "127.0.0.1", "proxyPort": proxy.server_port,
            "tagsEnabled": False, "autoUpdate": False, "askQuit": False,
        }
        with sqlite3.connect(database) as db:
            db.execute("CREATE TABLE state (id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            db.execute("INSERT INTO state VALUES(1, ?)", (json.dumps({
                "settings": settings, "jobs": [], "subscriptions": [],
                "onboarding_completed": True,
            }),))
        with (report / "proxy-gui.log").open("wb") as log:
            process = subprocess.Popen(
                ["flatpak", "run", "--env=QT_QPA_PLATFORM=xcb",
                 f"--env=VIDEODOCK_DATA_DIR={profile}", APP],
                stdout=log, stderr=subprocess.STDOUT,
            )
            result = {"passed": False}
            try:
                deadline = time.monotonic() + 30
                window = None
                while time.monotonic() < deadline:
                    assert process.poll() is None, "Installed application exited"
                    found = subprocess.run(
                        ["xdotool", "search", "--onlyvisible", "--name", "^VideoDock$"],
                        capture_output=True, text=True,
                    ).stdout.split()
                    if found:
                        window = found[-1]
                        break
                    time.sleep(.25)
                assert window, "Installed window did not appear"
                subprocess.run(["xdotool", "windowfocus", "--sync", window], check=True)
                subprocess.run(["xdotool", "key", "ctrl+v"], check=True)
                time.sleep(1)
                subprocess.run(["xdotool", "type", "--clearmodifiers", URL], check=True)
                subprocess.run(["xdotool", "key", "Return"], check=True)
                deadline = time.monotonic() + 60
                while time.monotonic() < deadline:
                    with sqlite3.connect(database) as db:
                        state = json.loads(db.execute("SELECT value FROM state WHERE id=1").fetchone()[0])
                    jobs = [job for job in state["jobs"] if job.get("url") == URL]
                    if jobs and jobs[0]["state"] in ("complete", "error"):
                        break
                    time.sleep(.25)
                assert jobs and jobs[0]["state"] == "complete", jobs
                media = Path(jobs[0]["path"])
                assert media.is_file()
                assert any(request["method"] == "GET" for request in requests), "HTTP proxy received no media"
                subprocess.run(
                    ["flatpak", "run", "--command=ffmpeg", APP, "-v", "error", "-xerror",
                     "-i", str(media), "-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"],
                    check=True, timeout=30,
                )
                result = {"passed": True, "proxy_requests": requests, "bytes": media.stat().st_size}
            finally:
                (report / "proxy-result.json").write_text(json.dumps(result, indent=2) + "\n")
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
                proxy.shutdown()
