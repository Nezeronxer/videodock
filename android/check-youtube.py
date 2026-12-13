"""Check the public sample downloaded through the installed app's own network route."""
import array
import json
from pathlib import Path
import subprocess
import tempfile
import wave

with tempfile.TemporaryDirectory() as directory:
    video = Path(directory) / "sample.mp4"
    index = Path(directory) / "index"
    subprocess.run(["adb", "pull", "/sdcard/Download/VideoDock/Me at the zoo.mp4", video], check=True)
    subprocess.run(["frameproof", "index", video, "--ocr", "--out", index], check=True)
    info = json.loads((index / "index.json").read_text())["video"]
    with wave.open(str(index / "audio16k.wav")) as audio:
        seconds = audio.getnframes() / audio.getframerate()
        samples = array.array("h", audio.readframes(audio.getnframes()))
    if not (info["width"] > 0 and info["height"] > 0 and 18 < info["duration_sec"] < 21
            and abs(seconds - info["duration_sec"]) < 1 and any(samples)):
        raise SystemExit("Incomplete YouTube sample")
    print("YouTube MP4 verified", info["width"], info["height"], seconds)
